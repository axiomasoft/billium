use std::collections::{BTreeMap, BTreeSet};

use billium_core::{ProblemCode, UtcTimestamp};
use billium_documents::{DocumentCreditTaxTreatment, DocumentType, IssueRefundCreditNoteDocument};
use billium_platform::{AppliedCommand, FinancialCommand, valid_reference};
use serde_json::{Value, json};

use super::{
    DocumentMutation, accepted,
    corrections::issued_invoice,
    credit::verify_original_tax,
    issue::{issue, load_basis, load_document},
};
use crate::{
    TenantTx,
    adapters::{receipt::unavailable, receivables::claim_origin},
};

/// Reject standalone `IssueCreditNote` calls that collide with an already-applied
/// E52e `ReallocationMode::CreditNote` refund receipt or entry reference.
pub(super) async fn ensure_not_refund_credited(
    tx: &mut TenantTx,
    credit_note_ref: &str,
) -> Result<(), ProblemCode> {
    let from_refund_entry: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM billium_allocation
            WHERE entry_ref = $1 AND cause = 'refund' AND reverses_id IS NOT NULL
        )",
    )
    .bind(credit_note_ref)
    .fetch_one(tx.conn())
    .await
    .map_err(unavailable)?;
    if from_refund_entry {
        return Err(ProblemCode::IdempotencyConflict);
    }
    let from_reallocation_receipt: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM billium_ledger_origin o
            JOIN billium_idempotency_receipt r ON r.id = o.id
            WHERE o.receipt_ref = $1
              AND r.outcome = 'accepted'
              AND r.result::jsonb->>'class' = 'ledger.reallocation'
              AND r.result::jsonb#>>'{body,mode}' = 'credit_note'
        )",
    )
    .bind(credit_note_ref)
    .fetch_one(tx.conn())
    .await
    .map_err(unavailable)?;
    if from_reallocation_receipt {
        return Err(ProblemCode::IdempotencyConflict);
    }
    Ok(())
}

impl DocumentMutation for IssueRefundCreditNoteDocument {
    const KIND: &'static str = "documents.correction.refund_credit_note.v1";

    async fn apply(
        self,
        tx: &mut TenantTx,
        command: &FinancialCommand,
        at: UtcTimestamp,
    ) -> Result<AppliedCommand, ProblemCode> {
        if !valid_reference(&self.reallocation_receipt_ref) {
            return Err(ProblemCode::ValidationInvalid);
        }

        // Verify the accepted E52e refund reallocation receipt and confirm CreditNote mode.
        let stored_result: String = sqlx::query_scalar(
            "SELECT r.result
             FROM billium_ledger_origin o
             JOIN billium_idempotency_receipt r ON r.id = o.id
             WHERE o.receipt_ref = $1
               AND r.outcome = 'accepted'
               AND r.result::jsonb->>'class' = 'ledger.reallocation'",
        )
        .bind(&self.reallocation_receipt_ref)
        .fetch_optional(tx.conn())
        .await
        .map_err(unavailable)?
        .ok_or(ProblemCode::ReferenceUnknown)?;

        let envelope: Value =
            serde_json::from_str(&stored_result).map_err(|_| ProblemCode::LookupUnavailable)?;
        let body = &envelope["body"];
        if body["mode"].as_str() != Some("credit_note") {
            return Err(ProblemCode::InvoiceTransitionInvalid);
        }
        let excess_minor: i64 = body["excess_minor"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or(ProblemCode::LookupUnavailable)?;
        let refunded_minor: i64 = body["refunded_minor"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or(ProblemCode::LookupUnavailable)?;
        let receipt_currency = body["currency"]
            .as_str()
            .ok_or(ProblemCode::LookupUnavailable)?;
        let source_authority = body["source_authority"]
            .as_str()
            .ok_or(ProblemCode::LookupUnavailable)?;
        let payment_ref = body["payment_ref"]
            .as_str()
            .ok_or(ProblemCode::LookupUnavailable)?;
        let credit_notes = body["credit_notes"]
            .as_array()
            .filter(|rows| !rows.is_empty())
            .ok_or(ProblemCode::InvoiceTransitionInvalid)?;
        if excess_minor <= 0 || refunded_minor <= 0 {
            return Err(ProblemCode::InvoiceTransitionInvalid);
        }

        // Verify original issued invoice and approved CreditNote basis snapshot.
        let original_ref = load_document(tx, &self.original_legal_document_ref)
            .await?
            .ok_or(ProblemCode::ReferenceUnknown)?;
        if original_ref.document_type != DocumentType::Invoice {
            return Err(ProblemCode::ValidationInvalid);
        }
        let basis = load_basis(
            tx,
            &self.document,
            DocumentType::CreditNote,
            &self.reallocation_receipt_ref,
        )
        .await?;
        if basis.totals.total().currency != original_ref.total.currency
            || receipt_currency != original_ref.total.currency.as_str()
        {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }

        // Load original invoice obligations and verify every E52e credit note entry matches
        // both the original invoice and the allocation journal (zero drift, no debt re-credit).
        let invoice_obls: BTreeSet<String> = sqlx::query_scalar(
            "SELECT o.obligation_ref
             FROM billium_invoice i
             JOIN billium_invoice_line l ON l.invoice_id = i.id
             JOIN billium_obligation o ON o.id = l.obligation_id
             WHERE i.invoice_ref = $1",
        )
        .bind(&original_ref.economic_ref)
        .fetch_all(tx.conn())
        .await
        .map_err(unavailable)?
        .into_iter()
        .collect();

        let mut credited_by_obl: BTreeMap<String, i64> = BTreeMap::new();
        let mut total_credited = 0_i64;
        for note in credit_notes {
            let entry_ref = note["credit_note_ref"]
                .as_str()
                .ok_or(ProblemCode::LookupUnavailable)?;
            let obl_ref = note["obligation_ref"]
                .as_str()
                .ok_or(ProblemCode::LookupUnavailable)?;
            let amount_minor: i64 = note["amount_minor"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or(ProblemCode::LookupUnavailable)?;
            if amount_minor <= 0 || !invoice_obls.contains(obl_ref) {
                return Err(ProblemCode::InvoiceFrozen);
            }
            // Cross-check the allocation journal reversal for this exact credit_note_ref.
            let journal_amount: Option<i64> = sqlx::query_scalar(
                "SELECT a.reversed_minor - a.placed_minor
                 FROM billium_allocation a
                 JOIN billium_obligation o ON o.id = a.obligation_id
                 WHERE a.entry_ref = $1
                   AND o.obligation_ref = $2
                   AND a.cause = 'refund'
                   AND a.reverses_id IS NOT NULL",
            )
            .bind(entry_ref)
            .bind(obl_ref)
            .fetch_optional(tx.conn())
            .await
            .map_err(unavailable)?;
            if journal_amount != Some(amount_minor) {
                return Err(ProblemCode::RecoveryRequired);
            }
            let entry = credited_by_obl.entry(obl_ref.to_owned()).or_insert(0);
            *entry = entry
                .checked_add(amount_minor)
                .ok_or(ProblemCode::ValidationInvalid)?;
            total_credited = total_credited
                .checked_add(amount_minor)
                .ok_or(ProblemCode::ValidationInvalid)?;
        }
        if total_credited != excess_minor {
            return Err(ProblemCode::RecoveryRequired);
        }

        // Exact 1:1 check between approved snapshot lines and E52e credited obligations.
        if basis.snapshot.lines.len() != credited_by_obl.len()
            || !basis.snapshot.lines.iter().all(|line| {
                line.net.checked_add(line.tax).is_ok_and(|gross| {
                    credited_by_obl.get(&line.obligation_ref) == Some(&gross.minor)
                })
            })
        {
            return Err(ProblemCode::InvoiceFrozen);
        }

        // Reserve one legal credit note document per E52e refund reallocation receipt.
        let origin_ref = format!("refund-credit-doc:{}", self.reallocation_receipt_ref);
        if !claim_origin(tx, command, &origin_ref).await? {
            return Err(ProblemCode::IdempotencyConflict);
        }

        // Lock the original invoice document and verify tax conservation when OriginalRate.
        let original = issued_invoice(tx, &self.original_legal_document_ref).await?;
        if self.tax_treatment == DocumentCreditTaxTreatment::OriginalRate {
            verify_original_tax(tx, &original, &basis.snapshot).await?;
        }

        // Issue the linked legal document ONLY — do NOT call IssueCreditNote / modify debt.
        let ledger = accepted(
            "documents.refund_credit_note.linked",
            &json!({
                "reallocation_receipt_ref": self.reallocation_receipt_ref,
                "original_legal_document_ref": self.original_legal_document_ref,
                "payment_ref": payment_ref,
                "source_authority": source_authority,
                "refunded_minor": refunded_minor.to_string(),
                "excess_minor": excess_minor.to_string(),
                "debt_already_credited": true,
            }),
        )?;
        issue(
            tx,
            command,
            at,
            self.document,
            basis,
            Some(self.original_legal_document_ref),
            ledger,
        )
        .await
    }
}
