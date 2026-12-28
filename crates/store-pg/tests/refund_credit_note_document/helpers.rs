use std::error::Error;

use billium_core::{
    CurrencyCode, DecimalId, Money, PrefixedUlid, RoundingMode, UtcTimestamp, scan_json_strict,
};
use billium_documents::{
    DocumentCommand, DocumentFinalization, DocumentLine, DocumentProfile, DocumentSeries,
    DocumentType, IssueInvoiceDocument, IssueLegalDocument, LegalDocument, SeriesPeriodPolicy,
};
use billium_execution::{
    ExecutionCommand, RefundHoldOutcome, RefundTarget, ReserveRefundHold, SettleRefundHold,
};
use billium_ledger::*;
use billium_platform::{JsonObject, ObservationGrant};
use billium_ports::CommandBus;
use billium_store_pg::{
    ConfirmedRefundReallocationOutcome, ConfirmedRefundReallocationRequest, FinancialContext,
    ObservationContext, PaymentObservationContext, PgDocuments, PgFinancialRunner,
    PgPaymentObservations, PgRefundHold, PgRefundReallocator, PgStore, ReceivableHandler,
    TenantScope,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::receivables::{accepted, context, id};

pub(super) type Res<T = ()> = Result<T, Box<dyn Error>>;
pub(super) const ACCT: &str = "acct-p";
pub(super) const CUST: &str = "payer-p";
pub(super) const AUTHORITY: &str = "embedded-commerz";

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

pub(super) fn rub(minor: i64, c: CurrencyCode) -> Money {
    Money::new(minor, c)
}

pub(super) async fn seed_profiles_and_series(
    docs: &PgDocuments,
    ctx: &FinancialContext,
    at: UtcTimestamp,
) -> Res {
    let rev1 = DecimalId::new(1)?;
    let profile = DocumentProfile {
        profile_ref: entity("dpr", 1)?,
        version: rev1,
        legal_entity_revision: rev1,
        supported_types: vec![DocumentType::Invoice, DocumentType::CreditNote],
        seller_snapshot: JsonObject::encode(&json!({"legalName": "Seller P"}))?,
    };
    accepted(
        &docs
            .dispatch(ctx, "profile-e52c", doc_cmd(1, at, profile)?)
            .await
            .map_err(|p| p.title)?,
    )?;
    for (seq, key, doc_type, prefix) in [
        (2, "ser-inv", DocumentType::Invoice, "INV"),
        (3, "ser-cn", DocumentType::CreditNote, "CRN"),
    ] {
        let series = DocumentSeries {
            series_ref: entity("ser", seq)?,
            document_type: doc_type,
            period_key: "2026".into(),
            period_policy: SeriesPeriodPolicy::Yearly,
            timezone: "Europe/Moscow".into(),
            prefix: prefix.into(),
            padding: 6,
            legal_entity_revision: rev1,
        };
        accepted(
            &docs
                .dispatch(ctx, key, doc_cmd(seq, at, series)?)
                .await
                .map_err(|p| p.title)?,
        )?;
    }
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "test fixture helper")]
pub(super) async fn approve_doc(
    docs: &PgDocuments,
    ctx: &FinancialContext,
    at: UtcTimestamp,
    n: u64,
    doc_type: DocumentType,
    economic_ref: &str,
    series_n: u64,
    lines: Vec<DocumentLine>,
) -> Res<IssueLegalDocument> {
    let fin = entity("fin", n)?;
    let snap = DocumentFinalization {
        finalization_ref: fin.clone(),
        document_type: doc_type,
        economic_ref: economic_ref.into(),
        basis_revision: DecimalId::new(1)?,
        basis_digest: format!("sha256:{n:064x}"),
        profile_ref: entity("dpr", 1)?,
        profile_version: DecimalId::new(1)?,
        buyer_snapshot: JsonObject::encode(&json!({"legalName": "Buyer P"}))?,
        terms_snapshot: JsonObject::encode(&json!({"payment": "immediate"}))?,
        tax_snapshot: JsonObject::encode(&json!({"evidenceRef": "tax-v1"}))?,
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
        series_ref: entity("ser", series_n)?,
        period_key: "2026".into(),
    })
}

#[expect(clippy::too_many_arguments, reason = "test fixture helper")]
async fn observe(
    store: &PgStore,
    scope: &TenantScope,
    at: UtcTimestamp,
    seq: i64,
    intent: &str,
    op: &str,
    rev: i64,
    refunded: &str,
) -> Res {
    let tpl = include_str!("../fixtures/apply-gap-parked-then-drained.jsonl")
        .lines()
        .next()
        .ok_or("missing observation fixture")?;
    let mut obs: Value = serde_json::from_str(tpl)?;
    obs["sellerRef"] = json!(scope.parts().2);
    obs["businessIntentRef"] = json!(intent);
    obs["operationRef"] = json!(op);
    obs["operationRevision"] = json!(rev);
    obs["sourceSequence"] = json!(seq);
    obs["requested"]["amount"] = json!("315.00");
    obs["authorizedTotal"]["amount"] = json!("315.00");
    obs["capturedTotal"]["amount"] = json!("315.00");
    obs["refundedTotal"]["amount"] = json!(refunded);
    obs["eventId"] = json!(format!("01JBX5Q0Z8M3N4P7R9S8{seq:06}"));
    obs["contentDigest"] =
        json!(scan_json_strict(obs.to_string().as_bytes())?.envelope_digest("contentDigest")?);
    let ctx = PaymentObservationContext {
        proof: None,
        stream: ObservationContext {
            financial: context(scope)?,
            grant: ObservationGrant {
                channel: "payment.observation".into(),
                source: AUTHORITY.into(),
                lineage: "L1".into(),
                partition: "part-1".into(),
                origin: None,
            },
        },
    };
    let ibx = PrefixedUlid::from_parts("ibx", 1, 0, u64::try_from(seq)?)?;
    let out = PgPaymentObservations::new(store.clone(), at, vec![])?
        .dispatch(
            &ctx,
            ibx.as_str(),
            PaymentObservationCommand::Receive {
                bytes: JsonObject::encode(&obs)?.canonical()?,
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert!(matches!(out, PaymentObservationResult::Applied(_)));
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "test fixture helper")]
pub(super) async fn seed_issued_paid_invoice(
    store: &PgStore,
    docs: &PgDocuments,
    ctx: &FinancialContext,
    at: UtcTimestamp,
    c: CurrencyCode,
    seq: u64,
    obs_base: i64,
    tag: &str,
) -> Res<(LegalDocument, String, String, String, String)> {
    let (inv_ref, intent_ref, op_ref) = (
        format!("inv-{tag}"),
        format!("int-{tag}"),
        format!("pay-{tag}"),
    );
    let (obl_a, obl_b) = (format!("obl-{tag}-a"), format!("obl-{tag}-b"));
    let rec = PgFinancialRunner::new(
        store.clone(),
        ReceivableHandler::<RecordObligation>::new(at),
    );
    for (i, (obl, gross)) in [(&obl_a, 12_000_i64), (&obl_b, 19_500_i64)]
        .into_iter()
        .enumerate()
    {
        let cmd = RecordObligation {
            billing_account_ref: ACCT.into(),
            obligation_ref: obl.clone(),
            basis_ref: format!("basis-{obl}"),
            customer_ref: CUST.into(),
            component_ref: obl.clone(),
            money: rub(gross, c),
            terms_digest: format!("sha256:{seq:064x}"),
            price_version_ref: Some("price-v1".into()),
            tax_snapshot_ref: Some("tax-v1".into()),
            due_policy: None,
        };
        accepted(
            &rec.dispatch(ctx, obl, prepare_command(id(seq + i as u64)?, &cmd)?)
                .await
                .map_err(|p| p.title)?,
        )?;
    }
    let create = PgFinancialRunner::new(store.clone(), ReceivableHandler::<CreateInvoice>::new(at));
    let draft = CreateInvoice {
        billing_account_ref: ACCT.into(),
        invoice_ref: inv_ref.clone(),
        customer_ref: CUST.into(),
        snapshot: None,
        lines: vec![
            InvoiceLineInput {
                obligation_ref: obl_a.clone(),
                tax_minor: 2_000,
                snapshot: None,
            },
            InvoiceLineInput {
                obligation_ref: obl_b.clone(),
                tax_minor: 3_250,
                snapshot: None,
            },
        ],
    };
    accepted(
        &create
            .dispatch(
                ctx,
                &format!("create-{inv_ref}"),
                prepare_command(id(seq + 5)?, &draft)?,
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    let doc_req = approve_doc(
        docs,
        ctx,
        at,
        seq + 10,
        DocumentType::Invoice,
        &inv_ref,
        2,
        vec![
            DocumentLine {
                rounding_mode: None,
                obligation_ref: obl_a.clone(),
                net: rub(10_000, c),
                tax: rub(2_000, c),
            },
            DocumentLine {
                rounding_mode: None,
                obligation_ref: obl_b.clone(),
                net: rub(16_250, c),
                tax: rub(3_250, c),
            },
        ],
    )
    .await?;
    let issued_rcpt = docs
        .dispatch(
            ctx,
            &format!("issue-{inv_ref}"),
            doc_cmd(
                seq + 11,
                at,
                IssueInvoiceDocument {
                    document: doc_req,
                    ledger: IssueInvoice {
                        billing_account_ref: ACCT.into(),
                        invoice_ref: inv_ref.clone(),
                        expected_revision: Some(1),
                    },
                },
            )?,
        )
        .await
        .map_err(|p| p.title)?;
    let invoice_doc: LegalDocument = accepted(&issued_rcpt)?.decode()?;

    let intent_runner = PgFinancialRunner::new(
        store.clone(),
        ReceivableHandler::<DeclareSettlementIntent>::new(at),
    );
    accepted(
        &intent_runner
            .dispatch(
                ctx,
                &format!("intent-{tag}"),
                prepare_command(
                    id(seq + 12)?,
                    &DeclareSettlementIntent {
                        billing_account_ref: ACCT.into(),
                        business_intent_ref: intent_ref.clone(),
                        currency: c,
                        obligation_refs: vec![obl_a.clone(), obl_b.clone()],
                        policy_version: "pro_rata_open/1".into(),
                    },
                )?,
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    observe(
        store,
        &ctx.scope,
        at,
        obs_base,
        &intent_ref,
        &op_ref,
        1,
        "0.00",
    )
    .await?;
    let alloc_runner =
        PgFinancialRunner::new(store.clone(), ReceivableHandler::<Allocate>::new(at));
    for (i, (obl, amt)) in [(&obl_a, 12_000_i64), (&obl_b, 19_500_i64)]
        .into_iter()
        .enumerate()
    {
        let key = format!("alc-{tag}-{i}");
        accepted(
            &alloc_runner
                .dispatch(
                    ctx,
                    &key,
                    prepare_command(
                        id(seq + 13 + i as u64)?,
                        &Allocate {
                            billing_account_ref: ACCT.into(),
                            allocation_ref: key.clone(),
                            obligation_ref: obl.clone(),
                            money: rub(amt, c),
                            source: AllocationSource::Payment {
                                source_authority: AUTHORITY.into(),
                                operation_ref: op_ref.clone(),
                            },
                            cause: "confirmed_payment".into(),
                        },
                    )?,
                )
                .await
                .map_err(|p| p.title)?,
        )?;
    }
    Ok((invoice_doc, inv_ref, intent_ref, op_ref, obl_b))
}

#[expect(clippy::too_many_arguments, reason = "test fixture helper")]
pub(super) async fn confirm_refund_b(
    store: &PgStore,
    ctx: &FinancialContext,
    at: UtcTimestamp,
    c: CurrencyCode,
    seq: u64,
    obs_seq: i64,
    intent_ref: &str,
    op_ref: &str,
    obl_b: &str,
    mode: ReallocationMode,
) -> Res<(String, String)> {
    let hold_svc =
        PgRefundHold::with_approved_policy(store.clone(), REFUND_POLICY_L09_PROPORTIONAL_V1)?;
    accepted(
        &hold_svc
            .dispatch(
                ctx,
                &format!("hold-{op_ref}"),
                ExecutionCommand {
                    id: id(seq)?,
                    at,
                    input: ReserveRefundHold {
                        source_authority: AUTHORITY.into(),
                        payment_ref: op_ref.into(),
                        operation_ref: format!("ref-{op_ref}"),
                        amount: rub(19_500, c),
                        policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                        target: RefundTarget::SelectedLines {
                            obligation_refs: vec![obl_b.into()],
                        },
                    },
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    accepted(
        &hold_svc
            .dispatch(
                ctx,
                &format!("settle-{op_ref}"),
                ExecutionCommand {
                    id: id(seq + 1)?,
                    at,
                    input: SettleRefundHold {
                        source_authority: AUTHORITY.into(),
                        payment_ref: op_ref.into(),
                        operation_ref: format!("ref-{op_ref}"),
                        outcome: RefundHoldOutcome::Confirmed {
                            evidence_ref: format!("ev-{op_ref}"),
                        },
                    },
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    observe(
        store, &ctx.scope, at, obs_seq, intent_ref, op_ref, 2, "195.00",
    )
    .await?;
    let realloc = PgRefundReallocator::with_approved_policy(
        store.clone(),
        AUTHORITY,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
    )?;
    let out = realloc
        .reconcile(
            ctx,
            id(seq + 2)?,
            &format!("realloc-{op_ref}"),
            at,
            &ConfirmedRefundReallocationRequest {
                payment_ref: op_ref.into(),
                expected_refunded_minor: Some(19_500),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                mode,
            },
        )
        .await?;
    let ConfirmedRefundReallocationOutcome::Reallocated { receipt } = out else {
        return Err("expected Reallocated outcome".into());
    };
    let body: Value = accepted(&receipt)?.decode()?;
    let receipt_ref = body["receipt_ref"]
        .as_str()
        .ok_or("receipt_ref")?
        .to_owned();
    let entry_ref = body["credit_notes"][0]["credit_note_ref"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    Ok((receipt_ref, entry_ref))
}
