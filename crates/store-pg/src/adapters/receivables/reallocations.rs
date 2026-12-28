use std::collections::HashMap;

use billium_core::{ProblemCode, UtcTimestamp};
use billium_ledger::{
    AllocationReleaseStep, REFUND_POLICY_LEGACY_V1, ReallocatePayment, ReallocationMode,
    RefundReallocationPlan, plan_confirmed_refund_reallocation, validate_executor_refund_policy,
};
use billium_platform::{AppliedCommand, FinancialCommand, JsonObject, valid_reference};
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgRow};

use super::{
    Mutation, allocations::Posting, claim_origin, event, part_id,
    refund_reallocation::load_reallocation_snapshot, unavailable, write_error,
};
use crate::TenantTx;

/// A credit note frees placements on its target obligation.
pub(super) enum ReleaseScope<'a> {
    Obligation(&'a str),
}

pub(super) struct Release<'a> {
    pub(super) cmd: &'a FinancialCommand,
    pub(super) reference: &'a str,
    pub(super) at: UtcTimestamp,
    pub(super) parts: i32,
}

impl Release<'_> {
    pub(super) async fn apply(
        &mut self,
        tx: &mut TenantTx,
        scope: ReleaseScope<'_>,
        mut needed: i64,
        cause: &str,
    ) -> Result<Vec<Value>, ProblemCode> {
        let (payment, obligation): (Option<&str>, Option<&str>) = match scope {
            ReleaseScope::Obligation(o) => (None, Some(o)),
        };
        let rows = sqlx::query(
            "SELECT a.id,a.entry_ref,a.billing_account_ref,a.obligation_id,
                a.currency,a.payment_id,a.credit_id,a.placed_minor,o.obligation_ref
            FROM billium_allocation a JOIN billium_obligation o ON o.id=a.obligation_id
            WHERE (a.obligation_id=$1 OR a.payment_id=$2) AND a.placed_minor>0
            AND NOT EXISTS(SELECT FROM billium_allocation r WHERE r.reverses_id=a.id) ORDER BY a.posted_seq DESC",
        )
        .bind(obligation)
        .bind(payment)
        .fetch_all(tx.conn())
        .await
        .map_err(unavailable)?;
        let mut reversals = Vec::new();
        for row in rows {
            if needed == 0 {
                break;
            }
            let amount: i64 = row.try_get("placed_minor").map_err(unavailable)?;
            let released = amount.min(needed);
            let posting = Posting::reverse(&row, amount - released)?;
            self.parts = self
                .parts
                .checked_add(1)
                .ok_or(ProblemCode::ValidationInvalid)?;
            let entry = format!("{}#{}", self.reference, self.parts);
            reversals.push(
                posting
                    .record(tx, self.cmd, &entry, self.parts, cause, self.at)
                    .await?,
            );
            needed -= released;
        }
        if needed != 0 {
            return Err(ProblemCode::AllocationExceedsOpen);
        }
        Ok(reversals)
    }

    pub(super) async fn apply_steps(
        &mut self,
        tx: &mut TenantTx,
        rows: &[PgRow],
        steps: &[AllocationReleaseStep],
        cause: &str,
    ) -> Result<Vec<Value>, ProblemCode> {
        let mut by_id: HashMap<String, &PgRow> = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id").map_err(unavailable)?;
            by_id.insert(id, row);
        }
        let mut reversals = Vec::with_capacity(steps.len());
        for step in steps {
            let row = by_id
                .get(&step.allocation_id)
                .ok_or(ProblemCode::RecoveryRequired)?;
            let posting = Posting::reverse(row, step.remainder_minor)?;
            self.parts = self
                .parts
                .checked_add(1)
                .ok_or(ProblemCode::ValidationInvalid)?;
            let entry = format!("{}#{}", self.reference, self.parts);
            reversals.push(
                posting
                    .record(tx, self.cmd, &entry, self.parts, cause, self.at)
                    .await?,
            );
        }
        Ok(reversals)
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Internal helper shared by ReallocatePayment and PaymentReallocation"
)]
pub(super) async fn execute_reallocation(
    tx: &mut TenantTx,
    cmd: &FinancialCommand,
    source_authority: &str,
    payment_ref: &str,
    expected_refunded_minor: Option<i64>,
    policy_version: &str,
    approved_policy_version: &str,
    mode: ReallocationMode,
    at: UtcTimestamp,
    claim_reference: bool,
) -> Result<AppliedCommand, ProblemCode> {
    let snap = load_reallocation_snapshot(
        tx,
        source_authority,
        payment_ref,
        expected_refunded_minor,
        policy_version,
        approved_policy_version,
        true,
    )
    .await?;
    let plan = plan_confirmed_refund_reallocation(&snap.context)?;
    let RefundReallocationPlan::Release {
        observed_refunded_minor,
        excess_minor,
        steps,
        ..
    } = plan
    else {
        return Err(ProblemCode::ValidationInvalid);
    };

    let receipt_ref = ReallocatePayment {
        source_authority: source_authority.to_owned(),
        payment_ref: payment_ref.to_owned(),
        refunded_minor: observed_refunded_minor,
        policy_version: policy_version.to_owned(),
        mode,
    }
    .receipt_ref();
    if claim_reference && !claim_origin(tx, cmd, &receipt_ref).await? {
        return Err(ProblemCode::IdempotencyConflict);
    }

    let reversals = Release {
        cmd,
        reference: &receipt_ref,
        at,
        parts: 0,
    }
    .apply_steps(tx, &snap.active_rows, &steps, "refund")
    .await?;

    let mut notes = Vec::new();
    if mode == ReallocationMode::CreditNote {
        // Every credit needs an issued original, including when accounting
        // export is disabled. A missing line rolls back the entire release.
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT a.entry_ref,o.obligation_ref,a.reversed_minor-a.placed_minor
             FROM billium_allocation a JOIN billium_obligation o ON o.id=a.obligation_id
             JOIN billium_invoice_line l ON l.obligation_id=o.id JOIN billium_invoice i ON i.id=l.invoice_id
             WHERE a.receipt_id=$1 AND i.status<>'draft' ORDER BY a.part",
        )
        .bind(cmd.id().as_str())
        .fetch_all(tx.conn())
        .await
        .map_err(unavailable)?;
        if rows.len() != reversals.len() {
            return Err(ProblemCode::InvoiceTransitionInvalid);
        }
        sqlx::query(
            "UPDATE billium_obligation o SET credited_minor=o.credited_minor+s.amount,revision=o.revision+1
             FROM (SELECT obligation_id,sum(reversed_minor-placed_minor)::bigint AS amount FROM billium_allocation
             WHERE receipt_id=$1 GROUP BY obligation_id) s WHERE o.id=s.obligation_id",
        )
        .bind(cmd.id().as_str())
        .execute(tx.conn())
        .await
        .map_err(write_error)?;
        for (entry, obligation, amount) in rows {
            notes.push(json!({"credit_note_ref":entry,"obligation_ref":obligation,"amount_minor":amount.to_string()}));
        }
        sqlx::query(
            "UPDATE billium_invoice i SET credited_minor=i.credited_minor+s.amount,revision=i.revision+1,
             status=billium_collection_status(i.total_minor,i.credited_minor+i.allocated_minor+s.amount)
             FROM (SELECT l.invoice_id,sum(a.reversed_minor-a.placed_minor)::bigint AS amount FROM billium_allocation a
             JOIN billium_invoice_line l ON l.obligation_id=a.obligation_id WHERE a.receipt_id=$1 GROUP BY l.invoice_id) s WHERE i.id=s.invoice_id",
        )
        .bind(cmd.id().as_str())
        .execute(tx.conn())
        .await
        .map_err(write_error)?;
    }

    let body = json!({
        "receipt_ref": receipt_ref,
        "payment_id": snap.payment_id,
        "payment_ref": payment_ref,
        "source_authority": source_authority,
        "billing_account_ref": snap.account,
        "currency": snap.currency_raw,
        "mode": mode,
        "cause": "refund",
        "policy_version": policy_version,
        "refunded_minor": observed_refunded_minor.to_string(),
        "excess_minor": excess_minor.to_string(),
        "reversals": reversals,
        "credit_notes": notes,
    });
    let mut events = vec![event(cmd, "allocation.applied.v1", at, body.clone())?];
    if !notes.is_empty() {
        let mut note = event(cmd, "credit_note.issued.v1", at, body.clone())?;
        note.id = part_id(cmd, "evt", 1, at)?;
        events.push(note);
    }
    Ok(AppliedCommand {
        class: ReallocatePayment::KIND.into(),
        body: JsonObject::encode(&body)?,
        events,
    })
}

impl Mutation for ReallocatePayment {
    const KIND: &'static str = "ledger.reallocation";
    fn business_ref(&self) -> Result<String, ProblemCode> {
        validate_executor_refund_policy(&self.policy_version, None)?;
        if self.refunded_minor <= 0
            || !valid_reference(&self.payment_ref)
            || !valid_reference(&self.source_authority)
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(self.receipt_ref())
    }
    async fn write(
        &self,
        tx: &mut TenantTx,
        cmd: &FinancialCommand,
        _reference: &str,
        at: UtcTimestamp,
    ) -> Result<AppliedCommand, ProblemCode> {
        execute_reallocation(
            tx,
            cmd,
            &self.source_authority,
            &self.payment_ref,
            Some(self.refunded_minor),
            &self.policy_version,
            REFUND_POLICY_LEGACY_V1,
            self.mode,
            at,
            false,
        )
        .await
    }
}
