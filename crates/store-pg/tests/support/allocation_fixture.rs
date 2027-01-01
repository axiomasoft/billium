use std::error::Error;
use std::sync::Arc;

use billium_core::{
    CurrencyCode, DecimalId, Money, PrefixedUlid, ProblemCode, UtcTimestamp, scan_json_strict,
};
use billium_execution::{
    ExecutionCommand, InvoicePaymentRequest, LateConfirmationPolicy, MerchantRevision,
    PaymentIntent, RegisterMerchant, WriterAdmission, WriterLease,
};
use billium_ledger::*;
use billium_platform::{ExecutionRoute, JsonObject, ObservationGrant};
use billium_ports::{CommandBus, PortFuture, SemanticQuery};
use billium_store_pg::{
    ExecutionContext, FinancialContext, ObservationContext, PaymentObservationContext, PgExecution,
    PgPaymentObservations, PgStore, TenantScope,
};
use serde_json::{Value, json};

use super::ledger::Ledger;
use super::ledger_fixture::{accepted, context, id};

pub(super) const ACCOUNT: &str = "acct-p";
pub(super) const AUTHORITY: &str = "embedded-commerz";

pub(super) async fn observe_payment(
    ledger: &Ledger,
    seq: i64,
    intent_ref: &str,
    op_ref: &str,
    captured_amount: &str,
) -> Result<(), Box<dyn Error>> {
    observe_totals(
        ledger,
        seq,
        intent_ref,
        op_ref,
        1,
        (captured_amount, "0.00"),
    )
    .await
}

/// Deliver one revision of a charge with its cumulative captured and refunded totals.
pub(super) async fn observe_totals(
    ledger: &Ledger,
    seq: i64,
    intent_ref: &str,
    op_ref: &str,
    revision: i64,
    (captured_amount, refunded_amount): (&str, &str),
) -> Result<(), Box<dyn Error>> {
    let tpl = include_str!("../fixtures/apply-gap-parked-then-drained.jsonl")
        .lines()
        .next()
        .ok_or("missing observation fixture")?;
    let mut obs: Value = serde_json::from_str(tpl)?;
    let (_, _, seller_ref, _) = ledger.ctx.scope.parts();
    obs["sellerRef"] = json!(seller_ref);
    obs["businessIntentRef"] = json!(intent_ref);
    obs["operationRef"] = json!(op_ref);
    obs["operationRevision"] = json!(revision);
    obs["sourceSequence"] = json!(seq);
    obs["authorizedTotal"]["amount"] = json!(captured_amount);
    obs["capturedTotal"]["amount"] = json!(captured_amount);
    obs["refundedTotal"]["amount"] = json!(refunded_amount);
    obs["eventId"] = json!(format!("01JBX5Q0Z8M3N4P7R9S3{seq:06}"));
    obs["contentDigest"] =
        json!(scan_json_strict(obs.to_string().as_bytes())?.envelope_digest("contentDigest")?);

    let ctx = PaymentObservationContext {
        proof: None,
        stream: ObservationContext {
            financial: context(&ledger.ctx.scope)?,
            grant: ObservationGrant {
                channel: "payment.observation".into(),
                source: AUTHORITY.into(),
                lineage: "L1".into(),
                partition: "part-1".into(),
                origin: None,
            },
        },
    };
    let id = PrefixedUlid::from_parts("ibx", 1, 0, seq.try_into()?)?;
    let res = PgPaymentObservations::new(ledger.store.clone(), ledger.at, vec![])?
        .dispatch(
            &ctx,
            id.as_str(),
            PaymentObservationCommand::Receive {
                bytes: JsonObject::encode(&obs)?.canonical()?,
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert!(matches!(res, PaymentObservationResult::Applied(_)));
    Ok(())
}

pub(super) async fn seed_two_line_invoice(
    ledger: &Ledger,
    currency: CurrencyCode,
    seq: u64,
    inv_ref: &str,
    intent_ref: &str,
    terms_digest: &str,
    lines: [(&str, &str, &str, i64); 2],
) -> Result<(), Box<dyn Error>> {
    for (i, (obl_ref, basis_ref, component_ref, minor)) in lines.iter().enumerate() {
        let obl = RecordObligation {
            billing_account_ref: ACCOUNT.into(),
            obligation_ref: (*obl_ref).into(),
            basis_ref: (*basis_ref).into(),
            customer_ref: "payer-p".into(),
            component_ref: (*component_ref).into(),
            money: Money::new(*minor, currency),
            terms_digest: terms_digest.into(),
            price_version_ref: Some("price-v1".into()),
            tax_snapshot_ref: None,
            due_policy: None,
        };
        accepted(
            &ledger
                .dispatch(seq + i as u64, &format!("obl-{inv_ref}-{i}"), &obl)
                .await?,
        )?;
    }
    let obl_refs: Vec<String> = lines.iter().map(|(r, _, _, _)| (*r).to_owned()).collect();
    accepted(
        &ledger
            .dispatch(
                seq + 2,
                &format!("intent-{inv_ref}"),
                &DeclareSettlementIntent {
                    billing_account_ref: ACCOUNT.into(),
                    business_intent_ref: intent_ref.into(),
                    currency,
                    obligation_refs: obl_refs.clone(),
                    policy_version: "pro_rata_open/1".into(),
                },
            )
            .await?,
    )?;
    accepted(
        &ledger
            .dispatch(
                seq + 3,
                &format!("create-{inv_ref}"),
                &CreateInvoice {
                    billing_account_ref: ACCOUNT.into(),
                    invoice_ref: inv_ref.into(),
                    customer_ref: "payer-p".into(),
                    lines: obl_refs
                        .iter()
                        .map(|r| InvoiceLineInput {
                            obligation_ref: r.clone(),
                            tax_minor: 0,
                            snapshot: None,
                        })
                        .collect(),
                    snapshot: Some(JsonObject::encode(&json!({"invoice": inv_ref}))?),
                },
            )
            .await?,
    )?;
    accepted(
        &ledger
            .dispatch(
                seq + 4,
                &format!("issue-{inv_ref}"),
                &IssueInvoice {
                    billing_account_ref: ACCOUNT.into(),
                    invoice_ref: inv_ref.into(),
                    expected_revision: Some(1),
                },
            )
            .await?,
    )?;
    Ok(())
}

struct PolicyHost(WriterLease);

impl WriterAdmission<FinancialContext> for PolicyHost {
    fn verify<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        namespace: &'a str,
        intent: &'a PaymentIntent,
    ) -> PortFuture<'a, WriterLease> {
        Box::pin(async move {
            if ctx.scope.parts().2 != "seller-p"
                || namespace != "checkout"
                || intent.merchant_revision_ref != self.0.merchant.revision_ref
            {
                return Err(ProblemCode::AuthDenied.into());
            }
            Ok(self.0.clone())
        })
    }
}

fn policy_merchant() -> Result<MerchantRevision, Box<dyn Error>> {
    Ok(MerchantRevision {
        account_ref: "acct-merchant-p".into(),
        revision_ref: "merchant-p-v1".into(),
        route: ExecutionRoute {
            executor_ref: AUTHORITY.into(),
            routing_epoch: DecimalId::new(1)?,
        },
        credential_revision_ref: "cred-p-1".into(),
        credential_ref: "secret://vault/merchant-p".into(),
        driver_ref: "driver-p".into(),
        qualification_evidence_ref: "qual-p".into(),
    })
}

pub(super) async fn make_execution_binder(
    store: &PgStore,
    fin: &FinancialContext,
    at: UtcTimestamp,
    currency: CurrencyCode,
) -> Result<(PgExecution, ExecutionContext), Box<dyn Error>> {
    let merchant = policy_merchant()?;
    let lease = WriterLease {
        lease_ref: "lease-p-1".into(),
        owner_session_ref: "owner-1".into(),
        authority_epoch: DecimalId::new(1)?,
        expires_at: "2099-12-01T00:00:00Z".parse()?,
        merchant: merchant.clone(),
    };
    let exec = PgExecution::new(store.clone(), Some(Arc::new(PolicyHost(lease))))
        .with_allowed_methods(vec!["card".into()]);
    let operator = ExecutionContext::new(fin.clone(), "checkout", true)?;
    accepted(
        &exec
            .dispatch(
                &operator,
                "reg-merchant-p",
                ExecutionCommand {
                    id: id(900)?,
                    at,
                    input: RegisterMerchant {
                        previous_revision_ref: None,
                        merchant,
                        capacity: Money::new(500_000, currency),
                    },
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    let writer = ExecutionContext::new(fin.clone(), "checkout", false)?;
    Ok((exec, writer))
}

pub(super) async fn read_dist(
    store: &PgStore,
    scope: &TenantScope,
    inv_ref: &str,
    split_policy: Option<DistributionSplitPolicy>,
) -> Result<AllocationDistributionV1, Box<dyn Error>> {
    store
        .execute(
            scope,
            ReadAllocationDistribution {
                contract_version: ALLOCATION_DISTRIBUTION_VERSION_V1.into(),
                billing_account_ref: ACCOUNT.into(),
                invoice_ref: inv_ref.into(),
                source_authority: None,
                operation_ref: None,
                split_policy,
            },
        )
        .await
        .map_err(|p| p.title.into())
}

pub(super) async fn read_alloc(
    store: &PgStore,
    scope: &TenantScope,
    allocation_ref: &str,
) -> Result<Option<AllocationRecord>, Box<dyn Error>> {
    store
        .execute(
            scope,
            ReadAllocationByRef {
                billing_account_ref: ACCOUNT.into(),
                allocation_ref: allocation_ref.into(),
            },
        )
        .await
        .map_err(|p| p.title.into())
}

pub(super) async fn seed_and_bind_invoice(
    ledger: &Ledger,
    exec: &PgExecution,
    writer: &ExecutionContext,
    currency: CurrencyCode,
    spec: InvoiceBindingSpec<'_>,
    digest: &str,
    lines: [(&str, &str, &str, i64); 2],
) -> Result<(), Box<dyn Error>> {
    seed_two_line_invoice(
        ledger,
        currency,
        spec.seq,
        spec.inv_ref,
        spec.intent_ref,
        digest,
        lines,
    )
    .await?;
    bind_invoice_policy(exec, writer, ledger.at, spec).await
}

pub(super) struct InvoiceBindingSpec<'a> {
    pub(super) seq: u64,
    pub(super) inv_ref: &'a str,
    pub(super) intent_ref: &'a str,
    pub(super) op_ref: &'a str,
    pub(super) money: Money,
    pub(super) allow_partial_settlement: bool,
}

pub(super) async fn bind_invoice_policy(
    exec: &PgExecution,
    writer: &ExecutionContext,
    at: UtcTimestamp,
    spec: InvoiceBindingSpec<'_>,
) -> Result<(), Box<dyn Error>> {
    accepted(
        &exec
            .dispatch(
                writer,
                &format!("bind-{}", spec.inv_ref),
                ExecutionCommand {
                    id: id(spec.seq + 800)?,
                    at,
                    input: InvoicePaymentRequest {
                        source_context: "checkout".into(),
                        intent_ref: spec.intent_ref.into(),
                        operation_ref: spec.op_ref.into(),
                        merchant_revision_ref: "merchant-p-v1".into(),
                        billing_account_ref: ACCOUNT.into(),
                        invoice_ref: spec.inv_ref.into(),
                        payment_method: "card".into(),
                        money: spec.money,
                        deadline: "2099-12-28T12:00:00Z".parse()?,
                        late_policy: LateConfirmationPolicy::SettlementReview,
                        allow_partial_settlement: spec.allow_partial_settlement,
                    },
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    Ok(())
}
