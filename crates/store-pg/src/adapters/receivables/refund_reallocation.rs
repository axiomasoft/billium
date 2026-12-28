use std::collections::BTreeMap;

use billium_core::{CurrencyCode, PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_ledger::{
    ActiveAllocationLine, ConfirmedHoldShare, REFUND_POLICY_LEGACY_V1, ReallocationMode,
    RefundPolicyTerms, RefundReallocationContext, RefundReallocationPlan,
    plan_confirmed_refund_reallocation, prepare_command,
};
use billium_platform::{CommandReceipt, valid_reference};
use billium_ports::CommandBus;
use serde_json::{Map, Value, json};
use sqlx::{Row, postgres::PgRow};

use super::{PaymentReallocation, unavailable};
use crate::{FinancialContext, PgFinancialRunner, PgStore, TenantTx};

pub(super) struct ReallocationSnapshot {
    pub(super) payment_id: String,
    pub(super) account: String,
    pub(super) currency_raw: String,
    pub(super) active_rows: Vec<PgRow>,
    pub(super) context: RefundReallocationContext,
}

pub(super) async fn load_reallocation_snapshot(
    tx: &mut TenantTx,
    source_authority: &str,
    payment_ref: &str,
    expected_refunded_minor: Option<i64>,
    policy_version: &str,
    approved_policy_version: &str,
    lock: bool,
) -> Result<ReallocationSnapshot, ProblemCode> {
    let payment_id: String = sqlx::query_scalar(
        "SELECT id FROM billium_observed_payment
         WHERE source_authority=$1 AND operation_ref=$2 AND parent_id IS NULL",
    )
    .bind(source_authority)
    .bind(payment_ref)
    .fetch_optional(tx.conn())
    .await
    .map_err(unavailable)?
    .ok_or(ProblemCode::ReferenceUnknown)?;

    if lock {
        // Lock potential targets in canonical order before reading the current refund basis.
        sqlx::query(
            "SELECT o.id FROM billium_obligation o WHERE EXISTS(SELECT FROM billium_allocation a
            WHERE a.obligation_id=o.id AND a.payment_id=$1) ORDER BY o.id FOR UPDATE",
        )
        .bind(&payment_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?;
        sqlx::query(
            "SELECT i.id FROM billium_invoice i WHERE EXISTS (
            SELECT FROM billium_invoice_line l JOIN billium_allocation a ON a.obligation_id=l.obligation_id
            WHERE l.invoice_id=i.id AND a.payment_id=$1) ORDER BY i.id FOR UPDATE",
        )
        .bind(&payment_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?;
        sqlx::query(
            "SELECT i.id FROM billium_settlement_intent i
             JOIN billium_observed_payment p ON p.business_intent_ref=i.business_intent_ref
             WHERE p.id=$1 FOR UPDATE OF i",
        )
        .bind(&payment_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?;
        sqlx::query("SELECT id FROM billium_observed_payment WHERE id=$1 FOR UPDATE")
            .bind(&payment_id)
            .fetch_one(tx.conn())
            .await
            .map_err(|e| tx.unavailable(e))?;
    }

    let (allocated, captured, refunded, account, currency_raw): (i64, i64, i64, String, String) =
        sqlx::query_as(
            "SELECT p.allocated_minor,r.captured_minor,r.refunded_minor,
                    coalesce(i.billing_account_ref, ''),p.currency
             FROM billium_observed_payment p
             JOIN billium_payment_revision r ON r.payment_id=p.id AND r.revision=p.applied_revision
             LEFT JOIN billium_settlement_intent i ON i.business_intent_ref=p.business_intent_ref
             WHERE p.id=$1",
        )
        .bind(&payment_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(unavailable)?
        .ok_or(ProblemCode::ReferenceUnknown)?;
    let currency =
        CurrencyCode::parse(&currency_raw).map_err(|_| ProblemCode::LookupUnavailable)?;

    let active_rows = sqlx::query(
        "SELECT a.id,a.entry_ref,a.billing_account_ref,a.obligation_id,
                a.currency,a.payment_id,a.credit_id,a.placed_minor,a.posted_seq,o.obligation_ref
         FROM billium_allocation a JOIN billium_obligation o ON o.id=a.obligation_id
         WHERE a.payment_id=$1 AND a.placed_minor>0
           AND NOT EXISTS(SELECT FROM billium_allocation r WHERE r.reverses_id=a.id)
         ORDER BY a.posted_seq DESC",
    )
    .bind(&payment_id)
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)?;

    let active_allocations: Vec<ActiveAllocationLine> = active_rows
        .iter()
        .map(|row| {
            Ok(ActiveAllocationLine {
                allocation_id: row.try_get("id").map_err(unavailable)?,
                obligation_ref: row.try_get("obligation_ref").map_err(unavailable)?,
                placed_minor: row.try_get("placed_minor").map_err(unavailable)?,
                posted_seq: row.try_get("posted_seq").map_err(unavailable)?,
            })
        })
        .collect::<Result<Vec<_>, ProblemCode>>()?;

    let (confirmed_holds_total_minor, pending_holds_total_minor, hold_line_shares) =
        load_hold_reconciliation(tx, &payment_id).await?;

    Ok(ReallocationSnapshot {
        payment_id,
        account,
        currency_raw,
        active_rows,
        context: RefundReallocationContext {
            currency,
            captured_minor: captured,
            observed_refunded_minor: refunded,
            expected_refunded_minor,
            allocated_minor: allocated,
            confirmed_holds_total_minor,
            pending_holds_total_minor,
            policy_version: policy_version.to_owned(),
            approved_policy_version: approved_policy_version.to_owned(),
            active_allocations,
            hold_line_shares,
        },
    })
}

async fn load_hold_reconciliation(
    tx: &mut TenantTx,
    payment_id: &str,
) -> Result<(i64, i64, Vec<ConfirmedHoldShare>), ProblemCode> {
    let hold_rows: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT state, requested_minor, plan_json
         FROM billium_refund_hold
         WHERE payment_id = $1 AND state IN ('pending', 'confirmed')
         ORDER BY created_at, id COLLATE \"C\"",
    )
    .bind(payment_id)
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)?;

    let mut confirmed_total = 0_i64;
    let mut pending_total = 0_i64;
    let mut confirmed_by_obl: BTreeMap<String, i64> = BTreeMap::new();
    for (state, requested_minor, plan_json) in hold_rows {
        match state.as_str() {
            "pending" => {
                pending_total = pending_total
                    .checked_add(requested_minor)
                    .ok_or(ProblemCode::ValidationInvalid)?;
            }
            "confirmed" => {
                confirmed_total = confirmed_total
                    .checked_add(requested_minor)
                    .ok_or(ProblemCode::ValidationInvalid)?;
                let plan: billium_execution::RefundAllocationPlan =
                    serde_json::from_str(&plan_json).map_err(|_| ProblemCode::LookupUnavailable)?;
                for line in plan.lines {
                    let entry = confirmed_by_obl.entry(line.obligation_ref).or_insert(0);
                    *entry = entry
                        .checked_add(line.share.minor)
                        .ok_or(ProblemCode::ValidationInvalid)?;
                }
            }
            _ => {}
        }
    }

    let released_rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT o.obligation_ref,
                coalesce(sum(a.reversed_minor - a.placed_minor), 0)::bigint AS released_minor
         FROM billium_allocation a
         JOIN billium_obligation o ON o.id = a.obligation_id
         WHERE a.payment_id = $1 AND a.cause = 'refund' AND a.reverses_id IS NOT NULL
         GROUP BY o.obligation_ref",
    )
    .bind(payment_id)
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)?;

    let mut released_by_obl: BTreeMap<String, i64> = released_rows.into_iter().collect();
    for obl in confirmed_by_obl.keys() {
        released_by_obl.entry(obl.clone()).or_insert(0);
    }
    let shares = released_by_obl
        .into_iter()
        .map(
            |(obligation_ref, already_released_minor)| ConfirmedHoldShare {
                confirmed_minor: confirmed_by_obl.get(&obligation_ref).copied().unwrap_or(0),
                obligation_ref,
                already_released_minor,
            },
        )
        .collect();
    Ok((confirmed_total, pending_total, shares))
}

/// Request to reconcile a confirmed refund against active payment allocations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfirmedRefundReallocationRequest {
    /// Original observed payment reference.
    pub payment_ref: String,
    /// Optional pinned cumulative refund minor units; rejects stale cumulative totals.
    pub expected_refunded_minor: Option<i64>,
    /// Requested canonical E51d policy version (`refund/1` or approved L09).
    pub policy_version: String,
    /// Disposition of reopened receivables (`Reversal` or `CreditNote`).
    pub mode: ReallocationMode,
}

/// Result of reconciling a confirmed refund against active payment allocations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfirmedRefundReallocationOutcome {
    /// Excess over remaining payment cash is zero; `ReallocatePayment` was NOT invoked.
    NoReallocationNeeded {
        /// Payment reference checked.
        payment_ref: String,
        /// Observed cumulative refund on the payment.
        observed_refunded_minor: i64,
        /// Excess minor units (always `0`).
        excess_minor: i64,
        /// Free payment cash remaining after confirmed and pending holds.
        free_remaining_minor: i64,
    },
    /// Excess allocations were released atomically in one transaction (or replayed idempotently).
    Reallocated {
        /// Immutable command receipt from `PaymentReallocation`.
        receipt: CommandReceipt,
    },
}

/// Reconciles confirmed refunds (after E52b) against E51b/E52b holds, active allocations, and E51d policy.
pub struct PgRefundReallocator {
    store: PgStore,
    source_authority: String,
    approved_policy: String,
}

impl PgRefundReallocator {
    /// Bind the store with the default E51d-approved `refund/1` policy.
    pub fn new(store: PgStore, source_authority: impl Into<String>) -> Self {
        Self {
            store,
            source_authority: source_authority.into(),
            approved_policy: REFUND_POLICY_LEGACY_V1.to_owned(),
        }
    }

    /// Bind the store with an explicitly approved canonical E51d policy version.
    pub fn with_approved_policy(
        store: PgStore,
        source_authority: impl Into<String>,
        policy_version: &str,
    ) -> Result<Self, ProblemCode> {
        let terms = RefundPolicyTerms::for_version(policy_version)?;
        Ok(Self {
            store,
            source_authority: source_authority.into(),
            approved_policy: terms.policy_version,
        })
    }

    /// Reconcile a confirmed refund and apply exact allocation releases only when `excess > 0`.
    pub async fn reconcile(
        &self,
        ctx: &FinancialContext,
        cmd_id: PrefixedUlid,
        command_key: &str,
        at: UtcTimestamp,
        req: &ConfirmedRefundReallocationRequest,
    ) -> Result<ConfirmedRefundReallocationOutcome, ProblemCode> {
        if !valid_reference(&self.source_authority)
            || !valid_reference(&req.payment_ref)
            || !valid_reference(command_key)
        {
            return Err(ProblemCode::ValidationInvalid);
        }

        // Check for an existing receipt under `command_key` first so lost-response retries
        // always replay the original receipt (even after later refunds advance `refunded_minor`).
        let mut tx = self
            .store
            .begin_read(&ctx.scope)
            .await
            .map_err(|_| ProblemCode::LookupUnavailable)?;
        let existing_receipt: Option<String> = sqlx::query_scalar(
            "SELECT id FROM billium_idempotency_receipt
             WHERE command_key = $1 AND command_kind = $2",
        )
        .bind(command_key)
        .bind("allocation.reallocate.v1")
        .fetch_optional(tx.conn())
        .await
        .map_err(unavailable)?;

        if existing_receipt.is_none() {
            let snap = load_reallocation_snapshot(
                &mut tx,
                &self.source_authority,
                &req.payment_ref,
                req.expected_refunded_minor,
                &req.policy_version,
                &self.approved_policy,
                false,
            )
            .await?;
            tx.commit()
                .await
                .map_err(|_| ProblemCode::LookupUnavailable)?;
            match plan_confirmed_refund_reallocation(&snap.context)? {
                RefundReallocationPlan::NoOp {
                    excess_minor,
                    free_remaining_minor,
                    observed_refunded_minor,
                } => {
                    return Ok(ConfirmedRefundReallocationOutcome::NoReallocationNeeded {
                        payment_ref: req.payment_ref.clone(),
                        observed_refunded_minor,
                        excess_minor,
                        free_remaining_minor,
                    });
                }
                RefundReallocationPlan::Release { .. } => {}
            }
        } else {
            tx.commit()
                .await
                .map_err(|_| ProblemCode::LookupUnavailable)?;
        }

        let mut payload = Map::new();
        payload.insert("paymentRef".into(), json!(req.payment_ref));
        payload.insert("policyVersion".into(), json!(req.policy_version));
        payload.insert("mode".into(), json!(req.mode));
        if let Some(expected) = req.expected_refunded_minor {
            payload.insert("expectedRefundedMinor".into(), json!(expected.to_string()));
        }
        payload.insert("sourceAuthority".into(), json!(self.source_authority));
        let op = PaymentReallocation::with_approved_policy(
            self.source_authority.clone(),
            at,
            &self.approved_policy,
        )?;
        let runner = PgFinancialRunner::new(self.store.clone(), op);
        let cmd = prepare_command(cmd_id, &Value::Object(payload))?;
        let receipt = runner
            .dispatch(ctx, command_key, cmd)
            .await
            .map_err(|p| p.code())?;
        Ok(ConfirmedRefundReallocationOutcome::Reallocated { receipt })
    }
}
