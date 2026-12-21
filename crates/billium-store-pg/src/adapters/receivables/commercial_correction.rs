use billium_core::{Money, ProblemCode, UtcTimestamp};
use billium_ledger::{CreditNoteLine, CreditNoteMode, IssueCreditNote};
use billium_platform::{FinancialCommand, OutboxEvent};
use billium_schedule::{CorrectionOutcome, OccurrenceCorrection};

use super::{
    Mutation, claim_origin,
    credit_note::{CreditParts, write_part},
};
use crate::TenantTx;

pub(in crate::adapters) async fn credit_usage(
    tx: &mut TenantTx,
    cmd: &FinancialCommand,
    booking: &OccurrenceCorrection,
    account: &str,
    mode: CreditNoteMode,
    at: UtcTimestamp,
) -> Result<(CorrectionOutcome, Vec<OutboxEvent>), ProblemCode> {
    let money = Money::new(
        booking
            .delta
            .gross
            .minor
            .checked_neg()
            .ok_or(ProblemCode::ValidationInvalid)?,
        booking.delta.gross.currency,
    );
    let mut rows: Vec<(String, Option<String>, i64, i64)> = sqlx::query_as(
        "SELECT o.obligation_ref,CASE WHEN i.status<>'draft' THEN i.invoice_ref END,
                o.open_minor + CASE WHEN $5 THEN o.allocated_minor ELSE 0 END,
                coalesce(c.revision,0)
         FROM billium_obligation o
         LEFT JOIN billium_invoice_line l ON l.obligation_id=o.id
         LEFT JOIN billium_invoice i ON i.id=l.invoice_id
         LEFT JOIN billium_schedule_usage_correction c
           ON o.basis_ref='rating:'||c.id AND c.occurrence_ref=$4
         WHERE o.billing_account_ref=$1 AND o.currency=$2
           AND (o.basis_ref='rating:'||$3 OR c.body::jsonb#>>'{outcome,state}'='obligation')
         ORDER BY o.id FOR UPDATE OF o",
    )
    .bind(account)
    .bind(money.currency.as_str())
    .bind(booking.original_basis_ref.as_str())
    .bind(&booking.occurrence_ref)
    .bind(matches!(mode, CreditNoteMode::ReverseAllocations))
    .fetch_all(tx.conn())
    .await
    .map_err(|e| tx.unavailable(e))?;
    rows.sort_by_key(|row| row.3);

    let mut remaining = money.minor;
    let mut invoices = std::collections::BTreeMap::<String, Vec<CreditNoteLine>>::new();
    for (obligation_ref, invoice_ref, capacity, _) in rows {
        let amount = remaining.min(capacity);
        if amount > 0 {
            invoices
                .entry(invoice_ref.ok_or(ProblemCode::InvoiceTransitionInvalid)?)
                .or_default()
                .push(CreditNoteLine {
                    obligation_ref,
                    money: Money::new(amount, money.currency),
                });
            remaining -= amount;
        }
    }
    if remaining != 0 {
        return Err(ProblemCode::AllocationExceedsOpen);
    }
    let invoice_refs: Vec<_> = invoices.keys().collect();
    sqlx::query("SELECT id FROM billium_invoice WHERE billing_account_ref=$1 AND invoice_ref=ANY($2) ORDER BY id FOR UPDATE")
        .bind(account).bind(&invoice_refs).fetch_all(tx.conn()).await.map_err(|e| tx.unavailable(e))?;

    let credit_note_ref = format!("rating:{}", booking.correction_ref);
    if !claim_origin(tx, cmd, &format!("credit-note:{credit_note_ref}")).await? {
        return Err(ProblemCode::IdempotencyConflict);
    }
    let mut parts = CreditParts::default();
    let mut events = Vec::new();
    let mut references = Vec::new();
    let multiple = invoices.len() > 1;
    for (invoice_ref, lines) in invoices {
        let note = IssueCreditNote {
            billing_account_ref: account.into(),
            credit_note_ref: if multiple {
                format!("{credit_note_ref}.{}", parts.notes)
            } else {
                credit_note_ref.clone()
            },
            invoice_ref,
            mode,
            lines,
            reason: "late_usage".into(),
            legal_document_ref: None,
        };
        let effect = write_part(&note, tx, cmd, &note.business_ref()?, at, &mut parts).await?;
        if multiple {
            references.push(note.credit_note_ref);
        }
        events.extend(effect.events);
    }
    Ok((
        CorrectionOutcome::CreditNote {
            credit_note_ref,
            parts: references,
        },
        events,
    ))
}
