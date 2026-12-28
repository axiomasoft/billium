use billium_core::{Money, ProblemCode};
use billium_documents::{DocumentFinalization, LegalDocument};

use super::{corrections::snapshot, decode};
use crate::{TenantTx, adapters::receipt::unavailable};

pub(super) async fn verify_original_tax(
    tx: &mut TenantTx,
    original: &LegalDocument,
    credit: &DocumentFinalization,
) -> Result<(), ProblemCode> {
    let frozen = snapshot(tx, original).await?;
    let previous: Vec<String> = sqlx::query_scalar(
        "SELECT f.body FROM billium_document_legal d
         JOIN billium_document_finalization f ON f.id=d.finalization_id
         JOIN billium_document_legal source ON source.id=d.original_legal_document_ref
         WHERE source.economic_ref=$1 AND source.document_type='invoice'
           AND d.document_type='credit_note'",
    )
    .bind(&original.economic_ref)
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)?;
    let previous = previous
        .iter()
        .map(|body| decode::<DocumentFinalization>(body))
        .collect::<Result<Vec<_>, _>>()?;
    for line in &credit.lines {
        let source = frozen
            .lines
            .iter()
            .find(|source| source.obligation_ref == line.obligation_ref)
            .ok_or(ProblemCode::InvoiceFrozen)?;
        let mut prior_gross = Money::new(0, source.net.currency);
        let mut prior_tax = Money::new(0, source.net.currency);
        for previous in &previous {
            for part in previous
                .lines
                .iter()
                .filter(|part| part.obligation_ref == line.obligation_ref)
            {
                prior_gross = prior_gross
                    .checked_add(part.net)
                    .and_then(|total| total.checked_add(part.tax))
                    .map_err(|_| ProblemCode::ValidationInvalid)?;
                prior_tax = prior_tax
                    .checked_add(part.tax)
                    .map_err(|_| ProblemCode::ValidationInvalid)?;
            }
        }
        let gross = line
            .net
            .checked_add(line.tax)
            .map_err(|_| ProblemCode::ValidationInvalid)?;
        if source.cumulative_credit_tax(
            prior_gross,
            prior_tax,
            gross,
            source.rounding_mode.unwrap_or(frozen.rounding_mode),
        )? != line.tax
        {
            return Err(ProblemCode::InvoiceFrozen);
        }
    }
    Ok(())
}
