use std::{
    collections::HashMap,
    error::Error,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use billium_api::LedgerHost;
use billium_core::{
    CurrencyCode, DecimalId, Money, PrefixedUlid, ProblemCode, RoundingMode, UtcTimestamp,
    scan_json_strict,
};
use billium_documents::{
    DocumentCommand, DocumentDelivery, DocumentFinalization, DocumentLine, DocumentProfile,
    DocumentRenderer, DocumentScope, DocumentSeries, DocumentStorage, DocumentType,
    IssueInvoiceDocument, IssueLegalDocument, LegalDocument, RenderDocumentInput, RenderVersion,
    RenderedArtifact, SeriesPeriodPolicy, StoredBlob, TaxSnapshotPort,
};
use billium_ledger::{
    CreateInvoice, InvoiceLineInput, IssueInvoice, RecordObligation, prepare_command,
};
use billium_platform::{JsonObject, ObservationGrant, ReceiptResult};
use billium_ports::{CommandBus, PortFuture};
use billium_store_pg::{
    FinancialContext, ObservationContext, PgDocuments, PgFinancialRunner, PgStore,
    ReceivableHandler, TenantScope,
};
use billium_wire::{Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, verify_json};
use ed25519_dalek::SigningKey;
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Approval {
    approved_snapshot_digest: String,
}

pub(super) async fn seed_issued_invoice(
    store: &PgStore,
    ctx_p: &FinancialContext,
    at: UtcTimestamp,
) -> Res<LegalDocument> {
    let rub = CurrencyCode::parse("RUB")?;
    let rec = PgFinancialRunner::new(
        store.clone(),
        ReceivableHandler::<RecordObligation>::new(at),
    );
    let create = PgFinancialRunner::new(store.clone(), ReceivableHandler::<CreateInvoice>::new(at));
    let digest = format!("sha256:{}", "a".repeat(64));
    for (n, r, minor) in [(1, "obl-a", 12_000), (2, "obl-b", 19_500)] {
        let item = RecordObligation {
            billing_account_ref: "acct-p".into(),
            obligation_ref: r.into(),
            basis_ref: format!("basis-{r}"),
            customer_ref: "payer-p".into(),
            component_ref: r.into(),
            money: Money::new(minor, rub),
            terms_digest: digest.clone(),
            price_version_ref: Some("price-v1".into()),
            tax_snapshot_ref: Some("tax-v1".into()),
            due_policy: None,
        };
        let res = rec
            .dispatch(ctx_p, r, prepare_command(id("cmd", n)?, &item)?)
            .await
            .map_err(|p| p.title)?;
        accepted_body(&res)?;
    }
    let draft = CreateInvoice {
        billing_account_ref: "acct-p".into(),
        invoice_ref: "inv-z51".into(),
        customer_ref: "payer-p".into(),
        snapshot: Some(JsonObject::encode(&json!({"buyer":"P"}))?),
        lines: vec![
            InvoiceLineInput {
                obligation_ref: "obl-a".into(),
                tax_minor: 2_000,
                snapshot: None,
            },
            InvoiceLineInput {
                obligation_ref: "obl-b".into(),
                tax_minor: 3_250,
                snapshot: None,
            },
        ],
    };
    let cr = create
        .dispatch(ctx_p, "inv-z51", prepare_command(id("cmd", 3)?, &draft)?)
        .await
        .map_err(|p| p.title)?;
    accepted_body(&cr)?;
    let docs = PgDocuments::new(store.clone());
    let rev1 = DecimalId::new(1)?;
    let profile = DocumentProfile {
        profile_ref: id("dpr", 1)?,
        version: rev1,
        legal_entity_revision: rev1,
        supported_types: vec![DocumentType::Invoice],
        seller_snapshot: JsonObject::encode(&json!({"legalName":"Seller P"}))?,
    };
    let series = DocumentSeries {
        series_ref: id("ser", 1)?,
        document_type: DocumentType::Invoice,
        period_key: "2026".into(),
        period_policy: SeriesPeriodPolicy::Yearly,
        timezone: "Europe/Moscow".into(),
        prefix: "INV".into(),
        padding: 6,
        legal_entity_revision: rev1,
    };
    accepted_body(
        &docs
            .dispatch(
                ctx_p,
                "dpr",
                DocumentCommand {
                    id: id("cmd", 4)?,
                    at,
                    input: profile,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    accepted_body(
        &docs
            .dispatch(
                ctx_p,
                "ser",
                DocumentCommand {
                    id: id("cmd", 5)?,
                    at,
                    input: series,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    let snap = DocumentFinalization {
        finalization_ref: id("fin", 1)?,
        document_type: DocumentType::Invoice,
        economic_ref: "inv-z51".into(),
        basis_revision: rev1,
        basis_digest: digest,
        profile_ref: id("dpr", 1)?,
        profile_version: rev1,
        buyer_snapshot: JsonObject::encode(&json!({"legalName":"Buyer P"}))?,
        terms_snapshot: JsonObject::encode(&json!({"payment":"immediate"}))?,
        tax_snapshot: JsonObject::encode(&json!({"evidenceRef":"tax-v1"}))?,
        rounding_mode: RoundingMode::HalfEven,
        lines: vec![
            DocumentLine {
                rounding_mode: None,
                obligation_ref: "obl-a".into(),
                net: Money::new(10_000, rub),
                tax: Money::new(2_000, rub),
            },
            DocumentLine {
                rounding_mode: None,
                obligation_ref: "obl-b".into(),
                net: Money::new(16_250, rub),
                tax: Money::new(3_250, rub),
            },
        ],
    };
    let app_rcpt = docs
        .dispatch(
            ctx_p,
            "fin",
            DocumentCommand {
                id: id("cmd", 6)?,
                at,
                input: snap,
            },
        )
        .await
        .map_err(|p| p.title)?;
    let approval: Approval = accepted_body(&app_rcpt)?.decode()?;
    let issue = IssueInvoiceDocument {
        document: IssueLegalDocument {
            legal_document_ref: id("doc", 1)?,
            document_revision: rev1,
            finalization_ref: id("fin", 1)?,
            approved_snapshot_digest: approval.approved_snapshot_digest,
            series_ref: id("ser", 1)?,
            period_key: "2026".into(),
        },
        ledger: IssueInvoice {
            billing_account_ref: "acct-p".into(),
            invoice_ref: "inv-z51".into(),
            expected_revision: Some(1),
        },
    };
    let iss_rcpt = docs
        .dispatch(
            ctx_p,
            "iss",
            DocumentCommand {
                id: id("cmd", 7)?,
                at,
                input: issue,
            },
        )
        .await
        .map_err(|p| p.title)?;
    Ok(accepted_body(&iss_rcpt)?.decode()?)
}

use super::signed_request;

pub(super) type Res<T = ()> = Result<T, Box<dyn Error>>;
pub(super) const BYTES: &[u8] = b"%PDF-1.4 fixture";
pub(super) const DIGEST: &str =
    "sha256:c5c2e8be6ad0825a56ded1f1a153ceaf11dc060ab44b120a94406a08207babc2";
pub(super) const SELLER_P: &str = "seller-1";
pub(super) const SELLER_F: &str = "seller-f";
pub(super) const INST: &str = "inst-e44c";

pub(super) struct GrantStore {
    pub(super) version: RenderVersion,
    pub(super) legal_number: String,
    fail_first_store: AtomicBool,
    pub(super) renders: AtomicUsize,
    pub(super) next_grant: AtomicU64,
    grants: Mutex<HashMap<String, (Vec<u8>, UtcTimestamp)>>,
    stored: Mutex<HashMap<String, Vec<u8>>>,
}

impl GrantStore {
    pub(super) fn new(version: RenderVersion, legal_number: String) -> Self {
        Self {
            version,
            legal_number,
            fail_first_store: AtomicBool::new(true),
            renders: AtomicUsize::new(0),
            next_grant: AtomicU64::new(1),
            grants: Mutex::default(),
            stored: Mutex::default(),
        }
    }

    pub(super) fn download(&self, url: &str, now: UtcTimestamp) -> Result<Vec<u8>, &'static str> {
        let map = self.grants.lock().map_err(|_| "lock")?;
        let (bytes, expires_at) = map.get(url).ok_or("unknown_grant")?;
        if now.inner() >= expires_at.inner() {
            return Err("expired_grant");
        }
        Ok(bytes.clone())
    }
}

impl DocumentRenderer for GrantStore {
    fn version(&self) -> &RenderVersion {
        &self.version
    }

    fn render<'a>(
        &'a self,
        scope: DocumentScope<'a>,
        input: &'a RenderDocumentInput,
    ) -> PortFuture<'a, RenderedArtifact> {
        Box::pin(async move {
            assert_eq!(scope.seller, SELLER_P);
            assert_eq!(input.document.number.legal_number, self.legal_number);
            self.renders.fetch_add(1, Ordering::Relaxed);
            Ok(RenderedArtifact {
                diagnostics: JsonObject::parse(b"{}")?,
                asset_refs: vec![],
                content_type: "application/pdf".into(),
                bytes: BYTES.into(),
            })
        })
    }
}

impl DocumentStorage for GrantStore {
    fn delete_orphan<'a>(
        &'a self,
        _: DocumentScope<'a>,
        _: &'a StoredBlob,
    ) -> PortFuture<'a, bool> {
        Box::pin(async { Err(ProblemCode::CapabilityUnsupported.into()) })
    }

    fn store<'a>(
        &'a self,
        scope: DocumentScope<'a>,
        blob: &'a StoredBlob,
        bytes: &'a [u8],
    ) -> PortFuture<'a, ()> {
        Box::pin(async move {
            assert_eq!(scope.seller, SELLER_P);
            assert_eq!(blob.output_digest, DIGEST);
            if self.fail_first_store.swap(false, Ordering::SeqCst) {
                return Err(ProblemCode::LookupUnavailable.into());
            }
            self.stored
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?
                .insert(blob.blob_ref.to_string(), bytes.to_vec());
            Ok(())
        })
    }

    fn issue_read_grant<'a>(
        &'a self,
        scope: DocumentScope<'a>,
        blob: &'a StoredBlob,
        expiry: UtcTimestamp,
    ) -> PortFuture<'a, String> {
        Box::pin(async move {
            assert_eq!(scope.seller, SELLER_P);
            let bytes = self
                .stored
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?
                .get(blob.blob_ref.as_str())
                .cloned()
                .ok_or(ProblemCode::LookupUnavailable)?;
            let seq = self.next_grant.fetch_add(1, Ordering::Relaxed);
            let url = format!(
                "https://storage.local/read/{}/g{seq}?exp={expiry}",
                blob.blob_ref
            );
            self.grants
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?
                .insert(url.clone(), (bytes, expiry));
            Ok(url)
        })
    }
}

impl TaxSnapshotPort for GrantStore {
    fn resolve<'a>(
        &'a self,
        _: DocumentScope<'a>,
        input: &'a RenderDocumentInput,
    ) -> PortFuture<'a, JsonObject> {
        Box::pin(async move { Ok(input.finalization.tax_snapshot.clone()) })
    }
}

impl DocumentDelivery for GrantStore {
    fn channel(&self) -> &str {
        "document-delivery"
    }
}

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

pub(super) fn make_host(
    store: PgStore,
    scope: TenantScope,
    client_seed: u8,
    srv_seed: u8,
) -> LedgerHost {
    let (_, verifier) = kp(client_seed, "client");
    let (signer, _) = kp(srv_seed, "server");
    let grant = ObservationGrant {
        channel: "payment.observation".into(),
        source: "host".into(),
        lineage: "L1".into(),
        partition: "p1".into(),
        origin: None,
    };
    LedgerHost {
        store,
        context: ObservationContext {
            financial: FinancialContext {
                scope,
                session: None,
            },
            grant,
        },
        verifier,
        signer,
    }
}

pub(super) async fn post_read(
    app: &Router,
    signer: &Ed25519Signer,
    server: &Ed25519Verifier,
    tenant: &str,
    seller: &str,
    selector: Value,
) -> Res<(u16, Value)> {
    let path = format!("/billium/v1/sellers/{seller}/queries");
    let body = json!({
        "schema": "billium.query.v1",
        "installationRef": INST,
        "environment": "test",
        "sellerRef": seller,
        "query": "readRender",
        "selector": selector
    });
    let raw = scan_json_strict(body.to_string().as_bytes())?.canonical_bytes()?;
    let headers = signed_request::headers(
        signer,
        (tenant, INST, seller, "test"),
        "POST",
        &path,
        &raw,
        None,
    )?;
    let mut req = Request::post(&path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(raw))?;
    req.headers_mut().extend(headers);
    let resp = app.clone().oneshot(req).await?;
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    let status = resp.status().as_u16();
    let sig = resp.headers()[WIRE_SIGNATURE_HEADER].to_str()?.to_owned();
    let bytes = to_bytes(resp.into_body(), 65_536).await?;
    Ok((status, verify_json(server, &sig, &bytes)?.1.decode()?))
}

pub(super) fn now_utc() -> Res<UtcTimestamp> {
    Ok(format!("{:.6}", jiff::Timestamp::now()).parse()?)
}

pub(super) fn accepted_body(r: &billium_platform::CommandReceipt) -> Res<&JsonObject> {
    match &r.result {
        ReceiptResult::Accepted { body, .. } => Ok(body),
        ReceiptResult::Refused(e) => Err(format!("refused: {:?}", e.problem).into()),
    }
}
