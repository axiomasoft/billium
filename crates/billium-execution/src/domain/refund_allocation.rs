use std::collections::{BTreeMap, BTreeSet};

use billium_core::{AllocationError, Money, MoneyAllocation, ProblemCode};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

use crate::{PaymentAction, ProviderCapacity, ProviderOperation, Reservation};

/// Refund allocation policy identifier.
///
/// L09 proportional allocation over remaining line capacity is kept strictly
/// separate from legacy `refund/1` (LIFO release by `posted_seq DESC`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefundAllocationPolicy {
    /// Existing `refund/1` policy: releases allocations in reverse `posted_seq` order.
    LegacyRefundV1,
    /// L09 proposal: Hamilton largest-remainder over remaining line capacities sorted by stable ref.
    ProportionalRemainingL09,
}

impl RefundAllocationPolicy {
    /// Canonical policy identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LegacyRefundV1 => "refund/1",
            Self::ProportionalRemainingL09 => "l09_proportional_remaining/1",
        }
    }

    /// Parse a policy identifier.
    pub fn parse(raw: &str) -> Result<Self, ProblemCode> {
        match raw {
            "refund/1" => Ok(Self::LegacyRefundV1),
            "l09_proportional_remaining/1" => Ok(Self::ProportionalRemainingL09),
            _ => Err(ProblemCode::PolicyUnknown),
        }
    }
}

/// Confirmed E48 line basis with executed and held refund amounts.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RefundLineBasis {
    /// Stable obligation/line reference (sorted by ascending UTF-8 byte order / `TEXT COLLATE "C"`).
    pub obligation_ref: String,
    /// Confirmed allocated amount from E48.
    pub confirmed: Money,
    /// Cumulative confirmed/executed refund amount on this line.
    pub refunded: Money,
    /// Cumulative pending/reserved (held) refund amount on this line.
    pub held: Money,
}

impl RefundLineBasis {
    /// Compute remaining refundable capacity (`confirmed - refunded - held`) with overflow checks.
    pub fn remaining(&self) -> Result<Money, ProblemCode> {
        if !valid_reference(&self.obligation_ref) {
            return Err(ProblemCode::ValidationInvalid);
        }
        let cur = self.confirmed.currency;
        if self.refunded.currency != cur || self.held.currency != cur {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }
        if self.confirmed.minor < 0 || self.refunded.minor < 0 || self.held.minor < 0 {
            return Err(ProblemCode::ValidationInvalid);
        }
        let consumed = self
            .refunded
            .minor
            .checked_add(self.held.minor)
            .ok_or(ProblemCode::ValidationInvalid)?;
        if consumed > self.confirmed.minor {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(Money::new(self.confirmed.minor - consumed, cur))
    }

    /// True when the line is blocked from issuance due to an active refund hold or confirmed refund.
    pub fn is_issuance_blocked(&self) -> bool {
        self.held.minor > 0 || self.refunded.minor > 0
    }
}

/// Scope of lines eligible for a refund request.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum RefundTarget {
    /// Distribute across all confirmed lines with positive remaining capacity.
    #[default]
    AllEligible,
    /// Restrict refund strictly to the explicitly selected stable line references.
    SelectedLines {
        /// Non-empty unique list of target `obligation_ref` values.
        obligation_refs: Vec<String>,
    },
}

impl RefundTarget {
    /// Validate and canonicalize target references in ascending UTF-8 byte order.
    pub(crate) fn canonicalize(
        &self,
        known: &BTreeSet<&str>,
    ) -> Result<Option<BTreeSet<String>>, ProblemCode> {
        match self {
            Self::AllEligible => Ok(None),
            Self::SelectedLines { obligation_refs } => {
                if obligation_refs.is_empty() {
                    return Err(ProblemCode::ValidationInvalid);
                }
                let mut selected = BTreeSet::new();
                for reference in obligation_refs {
                    if !valid_reference(reference) || !selected.insert(reference.clone()) {
                        return Err(ProblemCode::ValidationInvalid);
                    }
                    if !known.contains(reference.as_str()) {
                        return Err(ProblemCode::ReferenceUnknown);
                    }
                }
                Ok(Some(selected))
            }
        }
    }
}

/// Request to allocate a refund across remaining E48 line capacities.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RefundAllocationRequest {
    /// Stable refund operation / idempotency reference.
    pub operation_ref: String,
    /// Positive refund amount to allocate.
    pub amount: Money,
    /// Explicit refund allocation policy (must be `ProportionalRemainingL09`).
    pub policy: RefundAllocationPolicy,
    /// All eligible lines or a targeted subset of lines.
    #[serde(default)]
    pub target: RefundTarget,
}

/// Computed refund share and updated remaining capacity for one line.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefundLineShare {
    /// Stable obligation/line reference.
    pub obligation_ref: String,
    /// Remaining capacity before this refund (`confirmed - refunded - held`).
    pub available_before: Money,
    /// Whole minor share allocated to this line (`0 <= share <= available_before`).
    pub share: Money,
    /// Remaining capacity after holding/applying this share (`available_before - share`).
    pub remaining_after: Money,
}

/// Deterministic L09 refund allocation plan, ordered by stable `obligation_ref`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefundAllocationPlan {
    /// Stable refund operation / idempotency reference.
    pub operation_ref: String,
    /// Policy used to compute the plan.
    pub policy: RefundAllocationPolicy,
    /// Requested total refund amount (equals the exact sum of `lines[*].share`).
    pub requested: Money,
    /// Total eligible remaining capacity before this refund.
    pub eligible_capacity_before: Money,
    /// Total remaining capacity across all lines before this refund.
    pub total_capacity_before: Money,
    /// Total remaining capacity across all lines after this refund.
    pub total_capacity_after: Money,
    /// Per-line shares sorted by ascending UTF-8 byte order of `obligation_ref`.
    pub lines: Vec<RefundLineShare>,
}

/// Compute aggregate `ProviderCapacity` from E48 line bases (`refundable = sum(remaining)`).
pub fn aggregate_refund_capacity(
    basis: &[RefundLineBasis],
) -> Result<ProviderCapacity, ProblemCode> {
    if basis.is_empty() {
        return Err(ProblemCode::ValidationInvalid);
    }
    let cur = basis[0].confirmed.currency;
    let mut seen = BTreeSet::new();
    let mut refundable = 0_i64;
    for line in basis {
        if line.confirmed.currency != cur {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }
        let rem = line.remaining()?;
        if !seen.insert(line.obligation_ref.as_str()) {
            return Err(ProblemCode::ValidationInvalid);
        }
        refundable = refundable
            .checked_add(rem.minor)
            .ok_or(ProblemCode::ValidationInvalid)?;
    }
    Ok(ProviderCapacity {
        capturable: 0,
        refundable,
    })
}

/// Allocate a refund across eligible remaining E48 line capacities using the L09 rule.
///
/// Subtracts executed (`refunded`) and held (`held`) shares from confirmed E48 amounts,
/// selects only eligible lines for targeted requests, sorts by stable `obligation_ref`
/// (UTF-8 byte order, matching `TEXT COLLATE "C"`), and distributes whole minor units
/// with Hamilton largest-remainder via [`MoneyAllocation::allocate_by_ref`].
pub fn allocate_refund_over_remaining(
    basis: &[RefundLineBasis],
    request: &RefundAllocationRequest,
) -> Result<RefundAllocationPlan, ProblemCode> {
    if request.policy != RefundAllocationPolicy::ProportionalRemainingL09 {
        return Err(ProblemCode::PolicyUnknown);
    }
    if !valid_reference(&request.operation_ref) || request.amount.minor <= 0 || basis.is_empty() {
        return Err(ProblemCode::ValidationInvalid);
    }
    let cur = request.amount.currency;
    let mut sorted: Vec<(&str, Money)> = Vec::with_capacity(basis.len());
    let mut known = BTreeSet::new();
    let mut total_capacity_before = 0_i64;
    for line in basis {
        if line.confirmed.currency != cur {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }
        let rem = line.remaining()?;
        if !known.insert(line.obligation_ref.as_str()) {
            return Err(ProblemCode::ValidationInvalid);
        }
        total_capacity_before = total_capacity_before
            .checked_add(rem.minor)
            .ok_or(ProblemCode::ValidationInvalid)?;
        sorted.push((line.obligation_ref.as_str(), rem));
    }
    sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));

    let selected = request.target.canonicalize(&known)?;
    let mut eligible_buckets: Vec<(&str, Money)> = Vec::with_capacity(sorted.len());
    let mut eligible_capacity_before = 0_i64;
    for &(reference, rem) in &sorted {
        if selected.as_ref().is_none_or(|set| set.contains(reference)) && rem.minor > 0 {
            eligible_capacity_before = eligible_capacity_before
                .checked_add(rem.minor)
                .ok_or(ProblemCode::ValidationInvalid)?;
            eligible_buckets.push((reference, rem));
        }
    }
    if request.amount.minor > eligible_capacity_before {
        return Err(ProblemCode::RefundCapacityExceeded);
    }

    let allocated = MoneyAllocation::allocate_by_ref(request.amount, &eligible_buckets)
        .map_err(map_allocation_error)?;
    let share_map: BTreeMap<&str, Money> = allocated.into_iter().collect();
    let zero = Money::new(0, cur);

    let mut lines = Vec::with_capacity(sorted.len());
    let mut sum_shares = 0_i64;
    for (reference, available_before) in sorted {
        let share = share_map.get(reference).copied().unwrap_or(zero);
        if share.minor < 0 || share.minor > available_before.minor {
            return Err(ProblemCode::ValidationInvalid);
        }
        sum_shares = sum_shares
            .checked_add(share.minor)
            .ok_or(ProblemCode::ValidationInvalid)?;
        lines.push(RefundLineShare {
            obligation_ref: reference.to_owned(),
            available_before,
            share,
            remaining_after: Money::new(available_before.minor - share.minor, cur),
        });
    }
    if sum_shares != request.amount.minor {
        return Err(ProblemCode::ValidationInvalid);
    }

    Ok(RefundAllocationPlan {
        operation_ref: request.operation_ref.clone(),
        policy: request.policy,
        requested: request.amount,
        eligible_capacity_before: Money::new(eligible_capacity_before, cur),
        total_capacity_before: Money::new(total_capacity_before, cur),
        total_capacity_after: Money::new(total_capacity_before - sum_shares, cur),
        lines,
    })
}

/// Validate a `ProviderOperation` for a refund against the locked reservation and line capacities,
/// then compute the deterministic L09 refund allocation plan.
pub fn validate_and_plan_refund(
    root: &Reservation,
    operation: &ProviderOperation,
    basis: &[RefundLineBasis],
    policy: RefundAllocationPolicy,
    target: RefundTarget,
) -> Result<RefundAllocationPlan, ProblemCode> {
    if operation.action != PaymentAction::Refund {
        return Err(ProblemCode::ValidationInvalid);
    }
    let capacity = aggregate_refund_capacity(basis)?;
    operation.validate(root, capacity)?;
    allocate_refund_over_remaining(
        basis,
        &RefundAllocationRequest {
            operation_ref: operation.operation_ref.clone(),
            amount: operation.money,
            policy,
            target,
        },
    )
}

fn map_allocation_error(err: AllocationError) -> ProblemCode {
    match err {
        AllocationError::CurrencyMismatch => ProblemCode::MoneyCurrencyMismatch,
        AllocationError::ExceedsCapacity => ProblemCode::RefundCapacityExceeded,
        _ => ProblemCode::ValidationInvalid,
    }
}

#[cfg(test)]
#[path = "refund_allocation_tests.rs"]
mod tests;
