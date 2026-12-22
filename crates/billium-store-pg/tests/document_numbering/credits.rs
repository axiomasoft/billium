use std::error::Error;

use billium_core::{Money, ProblemCode, UtcTimestamp};
use billium_documents::{
    DocumentCreditTaxTreatment, DocumentLine, DocumentType, IssueDocumentCreditNote, LegalDocument,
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
    for (identifier, tax, valid) in [(3000, 501, false), (3010, 500, true), (3020, 500, true)] {
        let credit_ref = format!("partial-{identifier}");
        let currency = original.total.currency;
        let basis = super::approved_snapshot(
            identifier,
            DocumentType::CreditNote,
            credit_ref.clone(),
            DocumentLine {
                rounding_mode: None,
                obligation_ref: "obligation-1".into(),
                net: Money::new(3000 - tax, currency),
                tax: Money::new(tax, currency),
            },
        )?;
        let document = super::approve(&docs, ctx, at, identifier, basis, 2).await?;
        let command = IssueDocumentCreditNote {
            tax_treatment: DocumentCreditTaxTreatment::OriginalRate,
            original_legal_document_ref: original.legal_document_ref.clone(),
            document,
            ledger: IssueCreditNote {
                billing_account_ref: super::ACCOUNT.into(),
                credit_note_ref: credit_ref.clone(),
                invoice_ref: original.economic_ref.clone(),
                mode: CreditNoteMode::OpenOnly,
                lines: vec![CreditNoteLine {
                    obligation_ref: "obligation-1".into(),
                    money: Money::new(3000, currency),
                }],
                reason: "Remaining partial credit".into(),
                legal_document_ref: None,
            },
        };
        let mut input = serde_json::to_value(&command)?;
        assert_eq!(input["taxTreatment"], "original_rate");
        input
            .as_object_mut()
            .ok_or("missing command")?
            .remove("taxTreatment");
        assert!(serde_json::from_value::<IssueDocumentCreditNote>(input).is_err());
        let receipt = docs
            .dispatch(
                ctx,
                &credit_ref,
                super::command(identifier + 1, at, command)?,
            )
            .await
            .map_err(|p| p.title)?;
        if valid {
            let issued: LegalDocument = super::accepted(&receipt)?.decode()?;
            assert_eq!(issued.tax.minor, 500);
            assert_eq!(issued.total.minor, 3000);
            assert_eq!(
                issued.number.sequence_number.get(),
                if identifier == 3010 { 2 } else { 3 }
            );
        } else {
            assert_eq!(
                super::accepted(&receipt).err(),
                Some(ProblemCode::InvoiceFrozen)
            );
            let mut tx = store.begin_read(&ctx.scope).await?;
            let credited: i64 = sqlx::query_scalar(
                "SELECT credited_minor FROM billium_invoice WHERE invoice_ref=$1",
            )
            .bind(&original.economic_ref)
            .fetch_one(tx.conn())
            .await?;
            tx.commit().await?;
            assert_eq!(credited, 6000);
        }
    }
    let mut tx = store.begin_read(&ctx.scope).await?;
    let totals: (i64, i64) = sqlx::query_as(
        "SELECT sum((body::jsonb->'total'->>'minor')::bigint)::bigint,
                sum((body::jsonb->'tax'->>'minor')::bigint)::bigint
         FROM billium_document_legal WHERE original_legal_document_ref=$1 AND document_type='credit_note'",
    ).bind(original.legal_document_ref.as_str()).fetch_one(tx.conn()).await?;
    tx.commit().await?;
    assert_eq!(totals, (12000, 2000));
    Ok(())
}
