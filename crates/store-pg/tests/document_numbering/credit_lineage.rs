use std::error::Error;

use billium_core::{DecimalId, Money, ProblemCode, UtcTimestamp};
use billium_documents::{
    DocumentCreditTaxTreatment, DocumentLine, DocumentType, IssueDocumentCreditNote, LegalDocument,
    VoidAndReissueLegalDocument,
};
use billium_ledger::{CreditNoteLine, CreditNoteMode, IssueCreditNote};
use billium_ports::CommandBus;
use billium_store_pg::{FinancialContext, PgDocuments, PgStore};

pub(super) async fn verify(
    store: &PgStore,
    ctx: &FinancialContext,
    at: UtcTimestamp,
    original: &LegalDocument,
) -> Result<(), Box<dyn Error>> {
    let docs = PgDocuments::new(store.clone());
    let currency = original.total.currency;
    let mut current = original.clone();
    for (identifier, gross, tax, valid) in [
        (4000, 3, 1, true),
        (4020, 11997, 2000, false),
        (4030, 11997, 1999, true),
    ] {
        let credit_ref = format!("lineage-{identifier}");
        let basis = super::approved_snapshot(
            identifier,
            DocumentType::CreditNote,
            credit_ref.clone(),
            DocumentLine {
                rounding_mode: None,
                obligation_ref: "obligation-2".into(),
                net: Money::new(gross - tax, currency),
                tax: Money::new(tax, currency),
            },
        )?;
        let document = super::approve(&docs, ctx, at, identifier, basis, 2).await?;
        let input = IssueDocumentCreditNote {
            tax_treatment: DocumentCreditTaxTreatment::OriginalRate,
            original_legal_document_ref: current.legal_document_ref.clone(),
            document,
            ledger: IssueCreditNote {
                billing_account_ref: super::ACCOUNT.into(),
                credit_note_ref: credit_ref.clone(),
                invoice_ref: current.economic_ref.clone(),
                mode: CreditNoteMode::OpenOnly,
                lines: vec![CreditNoteLine {
                    obligation_ref: "obligation-2".into(),
                    money: Money::new(gross, currency),
                }],
                reason: "Credit across replacement".into(),
                legal_document_ref: None,
            },
        };
        let receipt = docs
            .dispatch(ctx, &credit_ref, super::command(identifier + 1, at, input)?)
            .await
            .map_err(|p| p.title)?;
        if valid {
            let credit: LegalDocument = super::accepted(&receipt)?.decode()?;
            assert_eq!(credit.tax.minor, tax);
        } else {
            assert_eq!(
                super::accepted(&receipt).err(),
                Some(ProblemCode::InvoiceFrozen)
            );
        }
        if identifier == 4000 {
            let mut basis = super::approved_snapshot(
                4010,
                DocumentType::Invoice,
                current.economic_ref.clone(),
                DocumentLine {
                    rounding_mode: None,
                    obligation_ref: "obligation-2".into(),
                    net: current.subtotal,
                    tax: current.tax,
                },
            )?;
            basis.basis_revision = DecimalId::new(2)?;
            let mut document = super::approve(&docs, ctx, at, 4010, basis, 1).await?;
            document.document_revision = DecimalId::new(2)?;
            let receipt = docs
                .dispatch(
                    ctx,
                    "lineage-reissue",
                    super::command(
                        4011,
                        at,
                        VoidAndReissueLegalDocument {
                            original_legal_document_ref: current.legal_document_ref.clone(),
                            document,
                            reason: "Correct presentation".into(),
                        },
                    )?,
                )
                .await
                .map_err(|p| p.title)?;
            current = super::accepted(&receipt)?.decode()?;
        }
    }
    let mut tx = store.begin_read(&ctx.scope).await?;
    let totals: (i64, i64) = sqlx::query_as(
        "SELECT sum((credit.body::jsonb->'total'->>'minor')::bigint)::bigint,
                sum((credit.body::jsonb->'tax'->>'minor')::bigint)::bigint
         FROM billium_document_legal credit JOIN billium_document_legal source
           ON source.id=credit.original_legal_document_ref
         WHERE source.economic_ref=$1 AND credit.document_type='credit_note'",
    )
    .bind(&original.economic_ref)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(totals, (12000, 2000));
    Ok(())
}
