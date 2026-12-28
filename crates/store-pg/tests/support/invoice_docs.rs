use std::error::Error;

use billium_core::{CurrencyCode, DecimalId, Money, PrefixedUlid, RoundingMode, UtcTimestamp};
use billium_documents::{
    DocumentCommand, DocumentFinalization, DocumentLine, DocumentProfile, DocumentSeries,
    DocumentType, IssueLegalDocument, SeriesPeriodPolicy,
};
use billium_ledger::{
    CreateInvoice, InvoiceLineInput, ReadInvoice, RecordObligation, prepare_command,
};
use billium_platform::JsonObject;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{
    FinancialContext, PgDocuments, PgFinancialRunner, PgStore, ReceivableHandler, TenantScope,
};
use serde::Deserialize;
use serde_json::json;

use super::receivables::{accepted, id};

pub(super) type Res<T = ()> = Result<T, Box<dyn Error>>;
pub(super) const ACCT: &str = "acct-p";
pub(super) const CUST: &str = "payer-p";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Approval {
    approved_snapshot_digest: String,
}

pub(super) fn entity(prefix: &str, n: u64) -> Res<PrefixedUlid> {
    Ok(PrefixedUlid::from_parts(prefix, 0, 0, n)?)
}

pub(super) fn doc_cmd<T>(n: u64, at: UtcTimestamp, input: T) -> Res<DocumentCommand<T>> {
    Ok(DocumentCommand {
        id: id(n)?,
        at,
        input,
    })
}

pub(super) fn dline(obligation_ref: &str, net: i64, tax: i64, rub: CurrencyCode) -> DocumentLine {
    DocumentLine {
        rounding_mode: None,
        obligation_ref: obligation_ref.into(),
        net: Money::new(net, rub),
        tax: Money::new(tax, rub),
    }
}

pub(super) async fn seed_profile_and_series(
    docs: &PgDocuments,
    ctx: &FinancialContext,
    at: UtcTimestamp,
) -> Res {
    let rev1 = DecimalId::new(1)?;
    let profile = DocumentProfile {
        profile_ref: entity("dpr", 1)?,
        version: rev1,
        legal_entity_revision: rev1,
        supported_types: vec![DocumentType::Invoice],
        seller_snapshot: JsonObject::encode(&json!({"legalName":"Seller 1"}))?,
    };
    let series = DocumentSeries {
        series_ref: entity("ser", 1)?,
        document_type: DocumentType::Invoice,
        period_key: "2026".into(),
        period_policy: SeriesPeriodPolicy::Yearly,
        timezone: "Europe/Moscow".into(),
        prefix: "INV".into(),
        padding: 6,
        legal_entity_revision: rev1,
    };
    let pr = docs
        .dispatch(ctx, "profile", doc_cmd(1, at, profile)?)
        .await
        .map_err(|p| p.title)?;
    accepted(&pr)?;
    let sr = docs
        .dispatch(ctx, "series", doc_cmd(2, at, series)?)
        .await
        .map_err(|p| p.title)?;
    accepted(&sr)?;
    Ok(())
}

pub(super) async fn approve_invoice(
    docs: &PgDocuments,
    ctx: &FinancialContext,
    at: UtcTimestamp,
    n: u64,
    inv_ref: &str,
    lines: Vec<DocumentLine>,
) -> Res<IssueLegalDocument> {
    let fin = entity("fin", n)?;
    let snap = DocumentFinalization {
        finalization_ref: fin.clone(),
        document_type: DocumentType::Invoice,
        economic_ref: inv_ref.into(),
        basis_revision: DecimalId::new(1)?,
        basis_digest: format!("sha256:{}", "a".repeat(64)),
        profile_ref: entity("dpr", 1)?,
        profile_version: DecimalId::new(1)?,
        buyer_snapshot: JsonObject::encode(&json!({"legalName":"Buyer P"}))?,
        terms_snapshot: JsonObject::encode(&json!({"payment":"immediate"}))?,
        tax_snapshot: JsonObject::encode(&json!({"evidenceRef":"tax-q8-v1"}))?,
        rounding_mode: RoundingMode::HalfEven,
        lines,
    };
    let rcpt = docs
        .dispatch(ctx, &format!("approve-{n}"), doc_cmd(n, at, snap)?)
        .await
        .map_err(|p| p.title)?;
    let approval: Approval = accepted(&rcpt)?.decode()?;
    Ok(IssueLegalDocument {
        legal_document_ref: entity("doc", n)?,
        document_revision: DecimalId::new(1)?,
        finalization_ref: fin,
        approved_snapshot_digest: approval.approved_snapshot_digest,
        series_ref: entity("ser", 1)?,
        period_key: "2026".into(),
    })
}

pub(super) async fn seed_draft(
    store: &PgStore,
    ctx: &FinancialContext,
    at: UtcTimestamp,
    rub: CurrencyCode,
    seq: u64,
    inv_ref: &str,
    obls: [(&str, i64, i64); 2],
) -> Res {
    let rec = PgFinancialRunner::new(
        store.clone(),
        ReceivableHandler::<RecordObligation>::new(at),
    );
    let create = PgFinancialRunner::new(store.clone(), ReceivableHandler::<CreateInvoice>::new(at));
    let digest = format!("sha256:{}", "b".repeat(64));
    for (i, (r, gross, _)) in obls.iter().enumerate() {
        let item = RecordObligation {
            billing_account_ref: ACCT.into(),
            obligation_ref: (*r).into(),
            basis_ref: format!("basis-{r}"),
            customer_ref: CUST.into(),
            component_ref: (*r).into(),
            money: Money::new(*gross, rub),
            terms_digest: digest.clone(),
            price_version_ref: Some("price-v1".into()),
            tax_snapshot_ref: Some("tax-v1".into()),
            due_policy: None,
        };
        let res = rec
            .dispatch(ctx, r, prepare_command(id(seq + i as u64)?, &item)?)
            .await
            .map_err(|p| p.title)?;
        accepted(&res)?;
    }
    let lines = obls
        .iter()
        .map(|(r, _, tax)| InvoiceLineInput {
            obligation_ref: (*r).into(),
            tax_minor: *tax,
            snapshot: None,
        })
        .collect();
    let draft = CreateInvoice {
        billing_account_ref: ACCT.into(),
        invoice_ref: inv_ref.into(),
        customer_ref: CUST.into(),
        snapshot: None,
        lines,
    };
    let res = create
        .dispatch(ctx, inv_ref, prepare_command(id(seq + 5)?, &draft)?)
        .await
        .map_err(|p| p.title)?;
    accepted(&res)?;
    Ok(())
}

pub(super) async fn assert_unissued(
    store: &PgStore,
    scope: &TenantScope,
    inv_ref: &str,
    expected_next: i64,
) -> Res {
    let q = ReadInvoice {
        account: ACCT.into(),
        reference: inv_ref.into(),
    };
    let inv = store.execute(scope, q).await.map_err(|p| p.title)?;
    assert_eq!((inv.status.as_str(), inv.revision), ("draft", 1));
    assert!(inv.issued_at.is_none());
    let mut tx = store.begin_read(scope).await?;
    let next: i64 = sqlx::query_scalar(
        "SELECT next_number FROM billium_document_series WHERE series_ref=$1 AND period_key='2026'",
    )
    .bind(entity("ser", 1)?.as_str())
    .fetch_one(tx.conn())
    .await?;
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_document_legal),
                (SELECT count(*) FROM billium_outbox_event WHERE type='invoice.issued.v1'),
                (SELECT count(*) FROM billium_invoice_issue_source)",
    )
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!((next, counts), (expected_next, (0, 0, 0)));
    Ok(())
}
