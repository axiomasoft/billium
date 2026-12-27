use std::{
    collections::{BTreeMap, HashMap},
    error::Error,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use billium_api::{
    HostOperations, HostSpi, HttpProfile, LedgerHost, SellerBindings, router_with_host_spi,
};
use billium_core::{
    CurrencyCode, DecimalId, Money, MoneyWire, PrefixedUlid, ProblemCode, UtcTimestamp,
    scan_json_strict,
};
use billium_execution::{
    ArchivedCallback, CallbackVerifier, MerchantRevision, PaymentAttempt, PaymentDriver,
    PaymentIntent, ProviderOutcome, VerifiedCharge, WriterAdmission, WriterLease,
};
use billium_ledger::{
    CreateInvoice, InvoiceLineInput, IssueInvoice, RecordObligation, prepare_command,
};
use billium_platform::{ExecutionRoute, JsonObject, ObservationGrant, ReceiptResult};
use billium_ports::{CommandBus, PortFuture};
use billium_store_pg::{
    ExecutionContext, FinancialContext, ObservationContext, PgExecution, PgFinancialRunner,
    PgStore, ReceivableHandler, TenantScope,
};
use billium_wire::{Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, verify_json};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::signed_request;

pub(super) type Res<T = ()> = Result<T, Box<dyn Error>>;
pub(super) const INST: &str = "inst";
pub(super) const SELLER_P: &str = "seller-p";
pub(super) const SELLER_F: &str = "seller-f";
pub(super) const NS: &str = "checkout";

pub(super) fn id(prefix: &str, n: u64) -> Res<PrefixedUlid> {
    Ok(PrefixedUlid::from_parts(prefix, 0, 0, n)?)
}

pub(super) fn kp(seed: u8, kid: &str) -> (Ed25519Signer, Ed25519Verifier) {
    let key = SigningKey::from_bytes(&[seed; 32]);
    (
        Ed25519Signer::new(kid.into(), key.clone()),
        Ed25519Verifier::new(HashMap::from([(kid.into(), key.verifying_key())])),
    )
}

pub(super) fn rub(minor: i64) -> Res<Money> {
    Ok(Money::new(minor, CurrencyCode::parse("RUB")?))
}

pub(super) fn merchant() -> Res<MerchantRevision> {
    Ok(MerchantRevision {
        account_ref: "account-p".into(),
        revision_ref: "merchant-p".into(),
        route: ExecutionRoute {
            executor_ref: "remote-billium".into(),
            routing_epoch: DecimalId::new(1)?,
        },
        credential_revision_ref: "credential-1".into(),
        credential_ref: "secret://vault/merchant-p".into(),
        driver_ref: "card".into(),
        qualification_evidence_ref: "qualification-p".into(),
    })
}

pub(super) fn lease(expires_at: &str) -> Res<WriterLease> {
    Ok(WriterLease {
        lease_ref: "lease-p-1".into(),
        owner_session_ref: "owner-1".into(),
        authority_epoch: DecimalId::new(1)?,
        expires_at: expires_at.parse()?,
        merchant: merchant()?,
    })
}

pub(super) struct QualifiedHost(pub(super) WriterLease);
impl WriterAdmission<FinancialContext> for QualifiedHost {
    fn verify<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        namespace: &'a str,
        intent: &'a PaymentIntent,
    ) -> PortFuture<'a, WriterLease> {
        Box::pin(async move {
            if ctx.scope.parts().2 != SELLER_P
                || namespace != NS
                || intent.merchant_revision_ref != self.0.merchant.revision_ref
            {
                return Err(ProblemCode::AuthDenied.into());
            }
            Ok(self.0.clone())
        })
    }
}

#[derive(Default)]
pub(super) struct StubProvider {
    pub perform_calls: AtomicUsize,
    pub find_calls: AtomicUsize,
    pub lose_response: AtomicBool,
    pub perform_outcome: Mutex<Option<ProviderOutcome>>,
    pub find_outcome: Mutex<Option<ProviderOutcome>>,
    pub archived: Mutex<BTreeMap<String, VerifiedCharge>>,
}

impl StubProvider {
    pub(super) fn archive(&self, key: String, charge: VerifiedCharge) {
        if let Ok(mut guard) = self.archived.lock() {
            guard.insert(key, charge);
        }
    }
}

impl PaymentDriver<FinancialContext> for StubProvider {
    fn perform<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        Box::pin(async move {
            self.perform_calls.fetch_add(1, Ordering::SeqCst);
            if self.lose_response.load(Ordering::SeqCst) {
                return Err(ProblemCode::LookupUnavailable.into());
            }
            let guard = self
                .perform_outcome
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?;
            Ok(guard.unwrap_or(ProviderOutcome::Confirmed))
        })
    }

    fn find<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        Box::pin(async move {
            self.find_calls.fetch_add(1, Ordering::SeqCst);
            let guard = self
                .find_outcome
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?;
            Ok(guard.unwrap_or(ProviderOutcome::Confirmed))
        })
    }
}

impl CallbackVerifier<FinancialContext> for StubProvider {
    fn verify_charge<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a MerchantRevision,
        evidence: &'a ArchivedCallback,
    ) -> PortFuture<'a, VerifiedCharge> {
        Box::pin(async move {
            let guard = self
                .archived
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?;
            guard
                .get(&evidence.secure_payload_ref)
                .cloned()
                .ok_or_else(|| ProblemCode::ReferenceUnknown.into())
        })
    }
}

pub(super) fn make_router(
    store: PgStore,
    scope: TenantScope,
    exec: PgExecution,
    exec_ctx: ExecutionContext,
    client_seed: u8,
    srv_seed: u8,
) -> Res<Router> {
    let (_, verifier) = kp(client_seed, "client");
    let (signer, _) = kp(srv_seed, "server");
    let host = LedgerHost {
        store,
        context: ObservationContext {
            financial: FinancialContext {
                scope,
                session: None,
            },
            grant: ObservationGrant {
                channel: "payment.observation".into(),
                source: "remote-billium".into(),
                lineage: "L1".into(),
                partition: "p1".into(),
                origin: None,
            },
        },
        verifier,
        signer,
    };
    Ok(router_with_host_spi(
        host,
        HttpProfile::RemoteBillium,
        SellerBindings::default(),
        HostOperations::default(),
        HostSpi {
            execution: Some((exec, exec_ctx)),
            ..HostSpi::default()
        },
    )?)
}

#[expect(clippy::too_many_arguments, reason = "test HTTP request helper")]
pub(super) async fn post_exec(
    app: &Router,
    signer: &Ed25519Signer,
    server: &Ed25519Verifier,
    tenant: &str,
    seller: &str,
    path_suffix: &str,
    schema: &str,
    key: Option<&str>,
    payload: Value,
) -> Res<(u16, Value)> {
    let path = format!("/billium/v1/sellers/{seller}/{path_suffix}");
    let mut body = payload;
    body["schema"] = json!(schema);
    body["installationRef"] = json!(INST);
    body["environment"] = json!("test");
    body["sellerRef"] = json!(seller);
    let raw = scan_json_strict(body.to_string().as_bytes())?.canonical_bytes()?;
    let headers = signed_request::headers(
        signer,
        (tenant, INST, seller, "test"),
        "POST",
        &path,
        &raw,
        key,
    )?;
    let mut req = Request::post(&path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(raw))?;
    req.headers_mut().extend(headers);
    let resp = app.clone().oneshot(req).await?;
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    let status = resp.status().as_u16();
    let sig = resp.headers()[WIRE_SIGNATURE_HEADER].to_str()?.to_owned();
    let bytes = to_bytes(resp.into_body(), 131_072).await?;
    Ok((status, verify_json(server, &sig, &bytes)?.1.decode()?))
}

#[expect(clippy::too_many_arguments, reason = "test invoice seeder helper")]
pub(super) async fn seed_invoice(
    store: &PgStore,
    ctx: &FinancialContext,
    at: UtcTimestamp,
    seq_base: u64,
    invoice_ref: &str,
    lines: &[(&str, i64)],
    issue: bool,
    due_at: Option<UtcTimestamp>,
) -> Res<()> {
    let rec = PgFinancialRunner::new(
        store.clone(),
        ReceivableHandler::<RecordObligation>::new(at),
    );
    let digest = format!("sha256:{}", "a".repeat(64));
    let due_policy = due_at.map(|d| billium_ledger::DuePolicy {
        due_policy_version: "due-v1".into(),
        source_policy_ref: "policy-p".into(),
        source_policy_snapshot_digest: digest.clone(),
        due_at: Some(d),
        collection_eligible_at: None,
    });
    for (idx, (obl_ref, minor)) in lines.iter().enumerate() {
        let item = RecordObligation {
            billing_account_ref: "acct-p".into(),
            obligation_ref: (*obl_ref).into(),
            basis_ref: format!("basis-{obl_ref}"),
            customer_ref: "payer-p".into(),
            component_ref: (*obl_ref).into(),
            money: rub(*minor)?,
            terms_digest: digest.clone(),
            price_version_ref: Some("price-v1".into()),
            tax_snapshot_ref: Some("tax-v1".into()),
            due_policy: due_policy.clone(),
        };
        let r = rec
            .dispatch(
                ctx,
                obl_ref,
                prepare_command(id("cmd", seq_base + idx as u64)?, &item)?,
            )
            .await
            .map_err(|p| p.title)?;
        accepted(&r)?;
    }
    let draft = CreateInvoice {
        billing_account_ref: "acct-p".into(),
        invoice_ref: invoice_ref.into(),
        customer_ref: "payer-p".into(),
        snapshot: Some(JsonObject::encode(&json!({"buyer":"P"}))?),
        lines: lines
            .iter()
            .map(|(obl_ref, _)| InvoiceLineInput {
                obligation_ref: (*obl_ref).into(),
                tax_minor: 0,
                snapshot: None,
            })
            .collect(),
    };
    let r = PgFinancialRunner::new(store.clone(), ReceivableHandler::<CreateInvoice>::new(at))
        .dispatch(
            ctx,
            invoice_ref,
            prepare_command(id("cmd", seq_base + 10)?, &draft)?,
        )
        .await
        .map_err(|p| p.title)?;
    accepted(&r)?;
    if issue {
        let iss = IssueInvoice {
            billing_account_ref: "acct-p".into(),
            invoice_ref: invoice_ref.into(),
            expected_revision: Some(1),
        };
        let r = PgFinancialRunner::new(store.clone(), ReceivableHandler::<IssueInvoice>::new(at))
            .dispatch(
                ctx,
                &format!("issue-{invoice_ref}"),
                prepare_command(id("cmd", seq_base + 11)?, &iss)?,
            )
            .await
            .map_err(|p| p.title)?;
        accepted(&r)?;
    }
    Ok(())
}

pub(super) fn accepted(r: &billium_platform::CommandReceipt) -> Res<&JsonObject> {
    match &r.result {
        ReceiptResult::Accepted { body, .. } => Ok(body),
        ReceiptResult::Refused(e) => Err(format!("refused: {:?}", e.problem).into()),
    }
}

pub(super) fn signed_observation(
    scope: &TenantScope,
    evt_n: u64,
    seq: i64,
    op_ref: &str,
    intent_ref: &str,
    minor: i64,
    at: UtcTimestamp,
) -> Res<(String, String)> {
    let (_, inst, seller, env) = scope.parts();
    let money = MoneyWire(rub(minor)?);
    let mut body = json!({
        "schema": "payment.observation.v1",
        "eventId": &id("evt", evt_n)?.as_str()[4..],
        "sourceAuthority": "remote-billium",
        "sourceLineage": "L1",
        "partitionRef": "p1",
        "sourceSequence": seq,
        "installationRef": inst,
        "environment": env,
        "sellerRef": seller,
        "operationRef": op_ref,
        "businessIntentRef": intent_ref,
        "operationRevision": 1,
        "requested": money,
        "providerAccountRef": "account-p",
        "operationKind": "charge",
        "state": "succeeded",
        "currency": "RUB",
        "authorizedTotal": money,
        "capturedTotal": money,
        "refundedTotal": MoneyWire(rub(0)?),
        "evidenceRef": format!("evd-{evt_n}"),
        "observedAt": at,
        "recordedAt": at,
    });
    let digest = scan_json_strict(body.to_string().as_bytes())?.envelope_digest("contentDigest")?;
    body["contentDigest"] = json!(digest);
    let canonical =
        String::from_utf8(scan_json_strict(body.to_string().as_bytes())?.canonical_bytes()?)?;
    Ok((canonical, digest))
}
