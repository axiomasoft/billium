use std::collections::BTreeMap;

use billium_core::{CurrencyCode, ProblemCode};
use serde::{Deserialize, Serialize};

use crate::{REFUND_POLICY_L09_PROPORTIONAL_V1, REFUND_POLICY_LEGACY_V1, RefundPolicyTerms};

/// Active unreversed placement on a payment eligible for refund release.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActiveAllocationLine {
    /// Allocation journal identifier (`alc_...`).
    pub allocation_id: String,
    /// Target obligation reference.
    pub obligation_ref: String,
    /// Remaining placed minor units on this active allocation (> 0).
    pub placed_minor: i64,
    /// Monotonic posting sequence used for LIFO ordering (`refund/1`).
    pub posted_seq: i64,
}

/// Cumulative confirmed refund hold share vs already-released ledger amount for one obligation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfirmedHoldShare {
    /// Target obligation reference.
    pub obligation_ref: String,
    /// Cumulative confirmed share across all `Confirmed` refund holds for this payment.
    pub confirmed_minor: i64,
    /// Cumulative amount already released in `billium_allocation` with `cause = 'refund'`.
    pub already_released_minor: i64,
}

/// Snapshot of payment, reservations, active allocations, and E51d policy approval.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefundReallocationContext {
    /// Payment currency.
    pub currency: CurrencyCode,
    /// Cumulative confirmed capture on the applied payment revision.
    pub captured_minor: i64,
    /// Cumulative confirmed refund on the applied payment revision.
    pub observed_refunded_minor: i64,
    /// Optional caller-pinned cumulative refund basis; mismatch rejects stale requests.
    pub expected_refunded_minor: Option<i64>,
    /// Current net allocated minor units on the payment.
    pub allocated_minor: i64,
    /// Sum of `requested_minor` across `Confirmed` refund holds on this payment.
    pub confirmed_holds_total_minor: i64,
    /// Sum of `requested_minor` across `Pending` refund holds on this payment.
    pub pending_holds_total_minor: i64,
    /// Requested canonical E51d refund policy version.
    pub policy_version: String,
    /// Approved canonical E51d refund policy version for this executor/contract.
    pub approved_policy_version: String,
    /// Active placements (`placed_minor > 0`, unreversed) on this payment.
    pub active_allocations: Vec<ActiveAllocationLine>,
    /// Per-obligation confirmed hold shares and already-released amounts (used by L09).
    pub hold_line_shares: Vec<ConfirmedHoldShare>,
}

/// One exact allocation reversal + optional remainder placement inside a single transaction.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AllocationReleaseStep {
    /// Active allocation row to reverse.
    pub allocation_id: String,
    /// Target obligation reference.
    pub obligation_ref: String,
    /// Full prior `placed_minor` being reversed.
    pub reversed_minor: i64,
    /// Smaller remainder placed back on the same pair (`0` for full release).
    pub remainder_minor: i64,
    /// Net released minor units (`reversed_minor - remainder_minor > 0`).
    pub released_minor: i64,
}

/// Pure deterministic outcome of reconciling a confirmed refund against active allocations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RefundReallocationPlan {
    /// Excess over remaining payment cash is zero; `ReallocatePayment` MUST NOT be invoked.
    NoOp {
        /// Excess to release (always `0`).
        excess_minor: i64,
        /// Unallocated free payment cash remaining after confirmed and pending holds.
        free_remaining_minor: i64,
        /// Observed cumulative refund on the payment.
        observed_refunded_minor: i64,
    },
    /// Exact per-allocation release steps to apply atomically in one transaction.
    Release {
        /// Verified canonical E51d policy version.
        policy_version: String,
        /// Observed cumulative refund pinned by this reallocation.
        observed_refunded_minor: i64,
        /// Total excess minor units released across all steps.
        excess_minor: i64,
        /// Ordered allocation reversals and remainders (`sum(released_minor) == excess_minor`).
        steps: Vec<AllocationReleaseStep>,
    },
}

/// Reconcile executor cumulative refund, E51b/E52b holds, active allocations, and E51d policy.
///
/// Enforces:
/// - Fail-closed policy check (no silent fallback between `refund/1` and L09).
/// - Stale cumulative total rejection when `expected_refunded_minor` drifts from observed total.
/// - Excess-only release: returns [`RefundReallocationPlan::NoOp`] when `excess == 0`.
/// - LIFO `posted_seq DESC` release for `refund/1`.
/// - Exact hold-matched per-line release for separately approved `l09_proportional_remaining/1`,
///   failing closed with [`ProblemCode::RecoveryRequired`] on any hold/ledger discrepancy.
pub fn plan_confirmed_refund_reallocation(
    ctx: &RefundReallocationContext,
) -> Result<RefundReallocationPlan, ProblemCode> {
    let requested = RefundPolicyTerms::for_version(&ctx.policy_version)?;
    let approved = RefundPolicyTerms::for_version(&ctx.approved_policy_version)?;
    if requested.policy_version != approved.policy_version {
        return Err(ProblemCode::PolicyUnknown);
    }
    if ctx.captured_minor < 0
        || ctx.observed_refunded_minor <= 0
        || ctx.observed_refunded_minor > ctx.captured_minor
        || ctx.allocated_minor < 0
        || ctx.confirmed_holds_total_minor < 0
        || ctx.pending_holds_total_minor < 0
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    if let Some(expected) = ctx.expected_refunded_minor
        && expected != ctx.observed_refunded_minor
    {
        return Err(ProblemCode::ValidationInvalid);
    }

    let remaining_cash = ctx
        .captured_minor
        .checked_sub(ctx.observed_refunded_minor)
        .ok_or(ProblemCode::ValidationInvalid)?;
    let excess = (ctx.allocated_minor - remaining_cash).max(0);

    if excess == 0 {
        let free_remaining = remaining_cash
            .checked_sub(ctx.allocated_minor)
            .and_then(|v| v.checked_sub(ctx.pending_holds_total_minor))
            .ok_or(ProblemCode::ValidationInvalid)?
            .max(0);
        return Ok(RefundReallocationPlan::NoOp {
            excess_minor: 0,
            free_remaining_minor: free_remaining,
            observed_refunded_minor: ctx.observed_refunded_minor,
        });
    }

    let steps = match requested.policy_version.as_str() {
        REFUND_POLICY_LEGACY_V1 => plan_lifo_steps(&ctx.active_allocations, excess)?,
        REFUND_POLICY_L09_PROPORTIONAL_V1 => plan_l09_steps(ctx, excess)?,
        _ => return Err(ProblemCode::PolicyUnknown),
    };

    let released_sum = steps.iter().try_fold(0_i64, |acc, step| {
        acc.checked_add(step.released_minor)
            .ok_or(ProblemCode::ValidationInvalid)
    })?;
    if released_sum != excess {
        return Err(ProblemCode::RecoveryRequired);
    }

    Ok(RefundReallocationPlan::Release {
        policy_version: requested.policy_version,
        observed_refunded_minor: ctx.observed_refunded_minor,
        excess_minor: excess,
        steps,
    })
}

fn plan_lifo_steps(
    active_allocations: &[ActiveAllocationLine],
    mut needed: i64,
) -> Result<Vec<AllocationReleaseStep>, ProblemCode> {
    let mut ordered: Vec<&ActiveAllocationLine> = active_allocations.iter().collect();
    ordered.sort_by(|a, b| {
        b.posted_seq
            .cmp(&a.posted_seq)
            .then_with(|| a.allocation_id.cmp(&b.allocation_id))
    });
    let mut steps = Vec::new();
    for line in ordered {
        if needed == 0 {
            break;
        }
        if line.placed_minor <= 0 {
            return Err(ProblemCode::ValidationInvalid);
        }
        let released = line.placed_minor.min(needed);
        steps.push(AllocationReleaseStep {
            allocation_id: line.allocation_id.clone(),
            obligation_ref: line.obligation_ref.clone(),
            reversed_minor: line.placed_minor,
            remainder_minor: line.placed_minor - released,
            released_minor: released,
        });
        needed -= released;
    }
    if needed != 0 {
        return Err(ProblemCode::AllocationExceedsOpen);
    }
    Ok(steps)
}

fn plan_l09_steps(
    ctx: &RefundReallocationContext,
    excess: i64,
) -> Result<Vec<AllocationReleaseStep>, ProblemCode> {
    if ctx.confirmed_holds_total_minor != ctx.observed_refunded_minor {
        return Err(ProblemCode::RecoveryRequired);
    }

    let mut deltas: BTreeMap<&str, i64> = BTreeMap::new();
    for share in &ctx.hold_line_shares {
        if share.confirmed_minor < 0 || share.already_released_minor < 0 {
            return Err(ProblemCode::ValidationInvalid);
        }
        let delta = share
            .confirmed_minor
            .checked_sub(share.already_released_minor)
            .ok_or(ProblemCode::ValidationInvalid)?;
        if delta < 0 {
            return Err(ProblemCode::RecoveryRequired);
        }
        if delta > 0 {
            let entry = deltas.entry(share.obligation_ref.as_str()).or_insert(0);
            *entry = entry
                .checked_add(delta)
                .ok_or(ProblemCode::ValidationInvalid)?;
        }
    }

    let total_delta = deltas.values().try_fold(0_i64, |acc, &v| {
        acc.checked_add(v).ok_or(ProblemCode::ValidationInvalid)
    })?;
    if total_delta != excess {
        return Err(ProblemCode::RecoveryRequired);
    }

    let mut by_obligation: BTreeMap<&str, Vec<&ActiveAllocationLine>> = BTreeMap::new();
    for line in &ctx.active_allocations {
        if line.placed_minor <= 0 {
            return Err(ProblemCode::ValidationInvalid);
        }
        by_obligation
            .entry(line.obligation_ref.as_str())
            .or_default()
            .push(line);
    }
    for list in by_obligation.values_mut() {
        list.sort_by(|a, b| {
            b.posted_seq
                .cmp(&a.posted_seq)
                .then_with(|| a.allocation_id.cmp(&b.allocation_id))
        });
    }

    let mut steps = Vec::new();
    for (obligation_ref, mut needed) in deltas {
        let Some(placements) = by_obligation.get(obligation_ref) else {
            return Err(ProblemCode::RecoveryRequired);
        };
        for line in placements {
            if needed == 0 {
                break;
            }
            let released = line.placed_minor.min(needed);
            steps.push(AllocationReleaseStep {
                allocation_id: line.allocation_id.clone(),
                obligation_ref: line.obligation_ref.clone(),
                reversed_minor: line.placed_minor,
                remainder_minor: line.placed_minor - released,
                released_minor: released,
            });
            needed -= released;
        }
        if needed != 0 {
            return Err(ProblemCode::RecoveryRequired);
        }
    }
    Ok(steps)
}

#[cfg(test)]
#[path = "refund_reallocation_tests.rs"]
mod tests;
