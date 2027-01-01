use billium_core::{ProblemCode, UtcTimestamp};
use billium_ledger::{RecordWriteOff, ReverseWriteOff};
use billium_platform::{AppliedCommand, FinancialCommand, OutboxEvent};
use serde_json::json;

use super::{
    Mutation,
    corrections::{LockedInvoice, Original, identity},
    event, part_id, unavailable,
};
use crate::TenantTx;

/// What each write-off of one invoice still holds, newest first. Zero once fully reversed.
///
/// The invoice keeps its open amount and status after a write-off, so the journal is the
/// only record of it. The caller holds the invoice lock, and this separate statement sees
/// every prior commit.
async fn outstanding(
    tx: &mut TenantTx,
    invoice: &LockedInvoice,
) -> Result<Vec<(String, i64)>, ProblemCode> {
    sqlx::query_as(
        "SELECT correction_ref,net::bigint FROM (
            SELECT evidence::jsonb->>'correction_ref' AS correction_ref,
                   sum(CASE WHEN kind='write_off.recorded.v1' THEN 1 ELSE -1 END
                       * (evidence::jsonb->>'amount_minor')::numeric) AS net,
                   max((occurred_at,receipt_id)) FILTER (WHERE kind='write_off.recorded.v1') AS recorded
            FROM billium_receivable_correction
            WHERE invoice_id=$1 AND kind IN ('write_off.recorded.v1','write_off.reversed.v1')
            GROUP BY 1
         ) w ORDER BY recorded DESC",
    )
    .bind(&invoice.id)
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)
}

fn total(write_offs: &[(String, i64)]) -> Result<i64, ProblemCode> {
    write_offs.iter().try_fold(0i64, |sum, (_, minor)| {
        sum.checked_add(*minor)
            .ok_or(ProblemCode::LookupUnavailable)
    })
}

/// What restores a written-off debt, kept as evidence next to the restored amount.
pub(super) struct Cause<'a> {
    pub(super) kind: &'static str,
    pub(super) reference: &'a str,
    pub(super) reason: Option<&'a str>,
}

/// Journal the return of `minor` of one write-off and build its event.
async fn reverse(
    tx: &mut TenantTx,
    cmd: &FinancialCommand,
    (account, invoice_ref, invoice): (&str, &str, &LockedInvoice),
    (correction, minor): (&str, i64),
    cause: &Cause<'_>,
    at: UtcTimestamp,
    part: i32,
) -> Result<OutboxEvent, ProblemCode> {
    let mut publication = event(
        cmd,
        "write_off.reversed.v1",
        at,
        json!({
            "reversal_ref":part_id(cmd,"wrv",part,at)?,"correction_ref":correction,
            "invoice_ref":invoice_ref,"billing_account_ref":account,
            "amount_minor":minor.to_string(),"currency":invoice.total.currency,
            "cause":cause.kind,"cause_ref":cause.reference,"reason":cause.reason
        }),
    )?;
    // Parents number their own events from zero, so reversals count down from -1.
    publication.id = part_id(cmd, "evt", -1 - part, at)?;
    Original::issued(account, invoice)?
        .record_part(tx, cmd, &publication, part)
        .await?;
    Ok(publication)
}

/// Restore the written-off debt that a payment or credit note has just settled.
///
/// Only the part that no longer fits `open` comes back, so the settlement first consumes
/// debt that was never written off. Publish the result before the settlement: accounting
/// then never sees a negative receivable. `journal` is the next free part of this receipt.
/// `invoice` holds the status from before the settlement: an uncollectible debt comes back
/// only through an explicit [`ReverseWriteOff`].
pub(super) async fn reinstate(
    tx: &mut TenantTx,
    cmd: &FinancialCommand,
    target: (&str, &str, &LockedInvoice),
    open: i64,
    cause: Cause<'_>,
    at: UtcTimestamp,
    journal: &mut i32,
) -> Result<Vec<OutboxEvent>, ProblemCode> {
    let write_offs = outstanding(tx, target.2).await?;
    let mut excess = total(&write_offs)?
        .checked_sub(open)
        .ok_or(ProblemCode::LookupUnavailable)?;
    let mut events = Vec::new();
    if excess > 0 && target.2.status == "uncollectible" {
        return Err(ProblemCode::InvoiceTransitionInvalid);
    }
    for (correction, minor) in write_offs {
        let restored = minor.min(excess);
        if restored <= 0 {
            continue;
        }
        let part = *journal;
        *journal = part.checked_add(1).ok_or(ProblemCode::ValidationInvalid)?;
        events.push(reverse(tx, cmd, target, (&correction, restored), &cause, at, part).await?);
        excess -= restored;
    }
    Ok(events)
}

/// Lock the invoice of an obligation the caller has locked, if any of it was written off.
pub(super) async fn lock_written_off(
    tx: &mut TenantTx,
    account: &str,
    obligation: &str,
) -> Result<Option<(String, LockedInvoice)>, ProblemCode> {
    let locked: Option<(String, String)> = sqlx::query_as(
        "SELECT i.id,i.invoice_ref FROM billium_invoice_line l JOIN billium_invoice i ON i.id=l.invoice_id
         WHERE l.obligation_id=$1 FOR UPDATE OF i",
    )
    .bind(obligation)
    .fetch_optional(tx.conn())
    .await
    .map_err(|e| tx.unavailable(e))?;
    let Some((id, reference)) = locked else {
        return Ok(None);
    };
    // Read after the lock so a write-off that just committed is visible.
    let written_off: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM billium_receivable_correction
         WHERE invoice_id=$1 AND kind='write_off.recorded.v1')",
    )
    .bind(&id)
    .fetch_one(tx.conn())
    .await
    .map_err(unavailable)?;
    if !written_off {
        return Ok(None);
    }
    let invoice = LockedInvoice::load(tx, account, &reference).await?;
    Ok(Some((reference, invoice)))
}

impl Mutation for ReverseWriteOff {
    const KIND: &'static str = "ledger.write_off_reversal";
    fn business_ref(&self) -> Result<String, ProblemCode> {
        if self.money.minor <= 0 {
            return Err(ProblemCode::ValidationInvalid);
        }
        identity(
            "doc-writeoff-reversal",
            &self.reversal_ref,
            &[
                &self.billing_account_ref,
                &self.correction_ref,
                &self.invoice_ref,
                &self.reason,
            ],
        )
    }
    async fn write(
        &self,
        tx: &mut TenantTx,
        cmd: &FinancialCommand,
        reference: &str,
        at: UtcTimestamp,
    ) -> Result<AppliedCommand, ProblemCode> {
        let invoice = LockedInvoice::load(tx, &self.billing_account_ref, &self.invoice_ref).await?;
        if self.money.currency != invoice.total.currency {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }
        let (_, held) = outstanding(tx, &invoice)
            .await?
            .into_iter()
            .find(|(correction, _)| *correction == self.correction_ref)
            .ok_or(ProblemCode::ReferenceUnknown)?;
        if self.money.minor > held {
            return Err(ProblemCode::AllocationExceedsOpen);
        }
        let publication = reverse(
            tx,
            cmd,
            (&self.billing_account_ref, &self.invoice_ref, &invoice),
            (&self.correction_ref, self.money.minor),
            &Cause {
                kind: "command",
                reference,
                reason: Some(&self.reason),
            },
            at,
            0,
        )
        .await?;
        Ok(AppliedCommand {
            class: Self::KIND.into(),
            body: publication.payload.clone(),
            events: vec![publication],
        })
    }
}

impl Mutation for RecordWriteOff {
    const KIND: &'static str = "ledger.write_off";
    fn business_ref(&self) -> Result<String, ProblemCode> {
        if self.money.minor <= 0 {
            return Err(ProblemCode::ValidationInvalid);
        }
        identity(
            "doc-writeoff",
            &self.correction_ref,
            &[&self.billing_account_ref, &self.invoice_ref, &self.reason],
        )
    }
    async fn write(
        &self,
        tx: &mut TenantTx,
        cmd: &FinancialCommand,
        reference: &str,
        at: UtcTimestamp,
    ) -> Result<AppliedCommand, ProblemCode> {
        let invoice = LockedInvoice::load(tx, &self.billing_account_ref, &self.invoice_ref).await?;
        let source = Original::issued(&self.billing_account_ref, &invoice)?;
        if self.money.currency != invoice.total.currency {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }
        if self.money.minor > invoice.total.minor {
            return Err(ProblemCode::ValidationInvalid);
        }
        let written_off = total(&outstanding(tx, &invoice).await?)?;
        if written_off
            .checked_add(self.money.minor)
            .is_none_or(|sum| sum > invoice.open)
        {
            return Err(ProblemCode::AllocationExceedsOpen);
        }
        let publication = event(
            cmd,
            "write_off.recorded.v1",
            at,
            json!({
                "receipt_ref":reference,"correction_ref":self.correction_ref,"invoice_ref":self.invoice_ref,
                "billing_account_ref":self.billing_account_ref,"amount_minor":self.money.minor.to_string(),
                "currency":self.money.currency,"reason":self.reason
            }),
        )?;
        source.record(tx, cmd, &publication).await?;
        Ok(AppliedCommand {
            class: Self::KIND.into(),
            body: publication.payload.clone(),
            events: vec![publication],
        })
    }
}
