//! PG19 integration checks for E52c (Z60, linked refund credit note document):
//! - After E52e `ReallocationMode::CreditNote` on an issued invoice (A=12000, B=19500),
//!   links and numbers strictly ONE legal credit note document via `IssueRefundCreditNoteDocument`
//!   without double-decrementing debt or adding new allocations/offsets.
//! - Rejects `ReallocationMode::Reversal` receipts, +1 kopeck tax mismatch, amount mismatch,
//!   and standalone `IssueDocumentCreditNote` collisions with the E52e credit note or receipt ref.
//! - Survives pre-commit interruption and `pg.restart()` with idempotent replay, reads original
//!   invoice and linked credit note separately, and enforces FORCE RLS cross-seller isolation.

use billium_core::{CurrencyCode, DecimalId, ProblemCode, UtcTimestamp};
use billium_documents::{
    DocumentCreditTaxTreatment, DocumentLine, DocumentType, IssueDocumentCreditNote,
    IssueRefundCreditNoteDocument, LegalDocument, ReadLegalDocument, ReadNumberJournal,
};
use billium_ledger::{CreditNoteLine, CreditNoteMode, IssueCreditNote, ReallocationMode};
use billium_platform::JsonObject;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{PgDocuments, TenantScope};
use billium_testkit::TestPg19;

#[path = "support/active_session.rs"]
mod active_session;
#[path = "refund_credit_note_document/helpers.rs"]
mod helpers;
#[path = "support/isolation.rs"]
mod isolation;
#[path = "support/publication.rs"]
mod publication;
#[path = "support/receivables.rs"]
mod receivables;
mod support;

use helpers::{
    ACCT, Res, approve_doc, confirm_refund_b, doc_cmd, entity, rub, seed_issued_paid_invoice,
    seed_profiles_and_series,
};
use receivables::{accepted, context};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refund_credit_note_document_links_once_without_double_credit() -> Res {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let scope_p = TenantScope::new(support::TENANT, "inst-test", "seller-p", "test")?;
    let scope_f = TenantScope::new(support::TENANT, "inst-test", "seller-f", "test")?;
    active_session::install_active_session(pg, &store, &scope_p).await?;
    {
        let mut seed = store.begin_write(&scope_p).await?;
        let (tenant, inst, _, _) = scope_p.parts();
        sqlx::query(
            "INSERT INTO billium_module_state
             (id, tenant_id, installation_ref, module_id, state, config_revision, schema_version, generation)
             VALUES ('mod_01J00000000000000000000002', $1, $2, 'documents', 'accepting', 1, 1, 1),
                    ('mod_01J00000000000000000000003', $1, $2, 'execution', 'accepting', 1, 1, 1)",
        )
        .bind(tenant)
        .bind(inst)
        .execute(seed.conn())
        .await?;
        seed.commit().await?;
    }
    let at: UtcTimestamp = "2026-12-27T19:00:00Z".parse()?;
    let c = CurrencyCode::parse("RUB")?;
    let ctx_p = context(&scope_p)?;
    let docs = PgDocuments::new(store.clone()).with_event_destinations(vec!["billing".into()])?;
    seed_profiles_and_series(&docs, &ctx_p, at).await?;

    // Z60 CreditNote invoice: A=12000, B=19500, refund B=19500 in CreditNote mode.
    let (orig_doc, inv_ref, intent_ref, op_ref, obl_b) =
        seed_issued_paid_invoice(&store, &docs, &ctx_p, at, c, 100, 1, "z60-cn").await?;
    let (cn_rcpt_ref, cn_entry_ref) = confirm_refund_b(
        &store,
        &ctx_p,
        at,
        c,
        130,
        2,
        &intent_ref,
        &op_ref,
        &obl_b,
        ReallocationMode::CreditNote,
    )
    .await?;

    // Separate Reversal invoice: must reject linking a credit note document.
    let (rev_doc, _rev_inv, rev_intent, rev_op, rev_b) =
        seed_issued_paid_invoice(&store, &docs, &ctx_p, at, c, 200, 3, "z60-rev").await?;
    let (rev_rcpt_ref, _) = confirm_refund_b(
        &store,
        &ctx_p,
        at,
        c,
        230,
        4,
        &rev_intent,
        &rev_op,
        &rev_b,
        ReallocationMode::Reversal,
    )
    .await?;

    let mut rd = store.begin_read(&scope_p).await?;
    let (credited_before, allocs_before): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT credited_minor FROM billium_invoice WHERE invoice_ref = $1),
                (SELECT count(*)::bigint FROM billium_allocation)",
    )
    .bind(&inv_ref)
    .fetch_one(rd.conn())
    .await?;
    rd.commit().await?;
    assert_eq!(credited_before, 19_500);

    // Negative 1: Reversal receipt cannot attach a credit note document.
    let rev_basis = approve_doc(
        &docs,
        &ctx_p,
        at,
        300,
        DocumentType::CreditNote,
        &rev_rcpt_ref,
        3,
        vec![DocumentLine {
            rounding_mode: None,
            obligation_ref: rev_b,
            net: rub(16_250, c),
            tax: rub(3_250, c),
        }],
    )
    .await?;
    let rev_err = docs
        .dispatch(
            &ctx_p,
            "cn-doc-reversal-bad",
            doc_cmd(
                301,
                at,
                IssueRefundCreditNoteDocument {
                    tax_treatment: DocumentCreditTaxTreatment::OriginalRate,
                    document: rev_basis,
                    original_legal_document_ref: rev_doc.legal_document_ref,
                    reallocation_receipt_ref: rev_rcpt_ref,
                },
            )?,
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        accepted(&rev_err),
        Err(ProblemCode::InvoiceTransitionInvalid)
    );

    // Negative 2: +1 kopeck tax drift & amount mismatch rejected without consuming a number.
    for (n, net, tax, exp) in [
        (310, 16_249, 3_251, ProblemCode::InvoiceFrozen),
        (312, 16_250, 3_249, ProblemCode::InvoiceFrozen),
    ] {
        let bad = approve_doc(
            &docs,
            &ctx_p,
            at,
            n,
            DocumentType::CreditNote,
            &cn_rcpt_ref,
            3,
            vec![DocumentLine {
                rounding_mode: None,
                obligation_ref: obl_b.clone(),
                net: rub(net, c),
                tax: rub(tax, c),
            }],
        )
        .await?;
        let r = docs
            .dispatch(
                &ctx_p,
                &format!("cn-bad-{n}"),
                doc_cmd(
                    n + 1,
                    at,
                    IssueRefundCreditNoteDocument {
                        tax_treatment: DocumentCreditTaxTreatment::OriginalRate,
                        document: bad,
                        original_legal_document_ref: orig_doc.legal_document_ref.clone(),
                        reallocation_receipt_ref: cn_rcpt_ref.clone(),
                    },
                )?,
            )
            .await
            .map_err(|p| p.title)?;
        assert_eq!(accepted(&r), Err(exp));
    }

    // Negative 3: standalone IssueDocumentCreditNote colliding with E52e credit note ref or receipt ref.
    for (n, ref_key) in [(320, cn_entry_ref.as_str()), (322, cn_rcpt_ref.as_str())] {
        let bad = approve_doc(
            &docs,
            &ctx_p,
            at,
            n,
            DocumentType::CreditNote,
            ref_key,
            3,
            vec![DocumentLine {
                rounding_mode: None,
                obligation_ref: obl_b.clone(),
                net: rub(16_250, c),
                tax: rub(3_250, c),
            }],
        )
        .await?;
        let r = docs
            .dispatch(
                &ctx_p,
                &format!("cn-double-{n}"),
                doc_cmd(
                    n + 1,
                    at,
                    IssueDocumentCreditNote {
                        tax_treatment: DocumentCreditTaxTreatment::OriginalRate,
                        document: bad,
                        original_legal_document_ref: orig_doc.legal_document_ref.clone(),
                        ledger: IssueCreditNote {
                            billing_account_ref: ACCT.into(),
                            credit_note_ref: ref_key.into(),
                            invoice_ref: inv_ref.clone(),
                            mode: CreditNoteMode::OpenOnly,
                            lines: vec![CreditNoteLine {
                                obligation_ref: obl_b.clone(),
                                money: rub(19_500, c),
                            }],
                            reason: "duplicate credit attempt".into(),
                            legal_document_ref: None,
                        },
                    },
                )?,
            )
            .await;
        assert_eq!(r.err(), Some(ProblemCode::IdempotencyConflict.into()));
    }

    // Positive: valid IssueRefundCreditNoteDocument, with pre-commit interruption recovery.
    let valid = approve_doc(
        &docs,
        &ctx_p,
        at,
        350,
        DocumentType::CreditNote,
        &cn_rcpt_ref,
        3,
        vec![DocumentLine {
            rounding_mode: None,
            obligation_ref: obl_b.clone(),
            net: rub(16_250, c),
            tax: rub(3_250, c),
        }],
    )
    .await?;
    let valid_json = JsonObject::encode(&IssueRefundCreditNoteDocument {
        tax_treatment: DocumentCreditTaxTreatment::OriginalRate,
        document: valid,
        original_legal_document_ref: orig_doc.legal_document_ref.clone(),
        reallocation_receipt_ref: cn_rcpt_ref.clone(),
    })?;
    publication::interrupt(
        pg,
        docs.dispatch(
            &ctx_p,
            "cn-link-ok",
            doc_cmd(
                351,
                at,
                valid_json.decode::<IssueRefundCreditNoteDocument>()?,
            )?,
        ),
    )
    .await?;
    let issued_cn_rcpt = docs
        .dispatch(
            &ctx_p,
            "cn-link-ok",
            doc_cmd(
                351,
                at,
                valid_json.decode::<IssueRefundCreditNoteDocument>()?,
            )?,
        )
        .await
        .map_err(|p| p.title)?;
    let cn_doc: LegalDocument = accepted(&issued_cn_rcpt)?.decode()?;
    assert_eq!(cn_doc.number.legal_number, "CRN-2026-000001");
    assert_eq!(
        cn_doc.original_legal_document_ref.as_ref(),
        Some(&orig_doc.legal_document_ref)
    );
    assert_eq!(
        (cn_doc.subtotal.minor, cn_doc.tax.minor, cn_doc.total.minor),
        (16_250, 3_250, 19_500)
    );

    // Zero double-credit and zero new allocations/offsets.
    let mut rd = store.begin_read(&scope_p).await?;
    let (credited_after, allocs_after): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT credited_minor FROM billium_invoice WHERE invoice_ref = $1),
                (SELECT count(*)::bigint FROM billium_allocation)",
    )
    .bind(&inv_ref)
    .fetch_one(rd.conn())
    .await?;
    rd.commit().await?;
    assert_eq!(credited_after, credited_before);
    assert_eq!(allocs_after, allocs_before);

    // pg.restart() durability, same-key replay, new-key rejection, and separate document reads.
    pg.restart()?;
    let (_, store2) = fixture.connect().await?;
    let docs2 = PgDocuments::new(store2.clone());
    let replay = docs2
        .dispatch(
            &ctx_p,
            "cn-link-ok",
            doc_cmd(
                352,
                at,
                valid_json.decode::<IssueRefundCreditNoteDocument>()?,
            )?,
        )
        .await
        .map_err(|p| p.title)?;
    assert!(replay.replayed);
    assert_eq!(accepted(&replay)?.decode::<LegalDocument>()?, cn_doc);

    let mut dup_input = valid_json.decode::<IssueRefundCreditNoteDocument>()?;
    dup_input.document.legal_document_ref = entity("doc", 360)?;
    dup_input.document.document_revision = DecimalId::new(2)?;
    assert_eq!(
        docs2
            .dispatch(&ctx_p, "cn-link-dup-key", doc_cmd(360, at, dup_input)?)
            .await
            .err(),
        Some(ProblemCode::IdempotencyConflict.into())
    );

    assert_eq!(
        docs2
            .execute(
                &scope_p,
                ReadLegalDocument(orig_doc.legal_document_ref.clone())
            )
            .await
            .map_err(|p| p.title)?,
        Some(orig_doc)
    );
    assert_eq!(
        docs2
            .execute(
                &scope_p,
                ReadLegalDocument(cn_doc.legal_document_ref.clone())
            )
            .await
            .map_err(|p| p.title)?,
        Some(cn_doc.clone())
    );
    let cn_journal = docs2
        .execute(
            &scope_p,
            ReadNumberJournal {
                series_ref: entity("ser", 3)?,
                period_key: "2026".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(cn_journal.len(), 1);
    assert_eq!(cn_journal[0].number.legal_number, "CRN-2026-000001");

    // FORCE RLS cross-seller isolation (seller-f).
    assert_eq!(
        docs2
            .execute(&scope_f, ReadLegalDocument(cn_doc.legal_document_ref))
            .await
            .map_err(|p| p.title)?,
        None
    );
    let ctx_f = context(&scope_f)?;
    let foreign_res = docs2
        .dispatch(
            &ctx_f,
            "cn-link-foreign",
            doc_cmd(
                370,
                at,
                valid_json.decode::<IssueRefundCreditNoteDocument>()?,
            )?,
        )
        .await;
    match foreign_res {
        Ok(rcpt) => assert_eq!(accepted(&rcpt), Err(ProblemCode::ReferenceUnknown)),
        Err(problem) => assert_eq!(problem.code(), ProblemCode::ReferenceUnknown),
    }

    let tbls = isolation::tables!("billium_document_legal", "billium_document_number_journal");
    isolation::assert_isolated(&store2, &scope_p, tbls).await?;
    Ok(())
}
