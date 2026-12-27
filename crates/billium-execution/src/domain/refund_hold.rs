use std::collections::BTreeSet;

use billium_core::{Money, PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

use crate::{
    AttemptState, RefundAllocationPlan, RefundAllocationPolicy, RefundLineBasis, RefundLineShare,
    RefundTarget,
};

/// Command payload to reserve refundable capacity on a payment before provider dispatch.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReserveRefundHold {
    /// Trusted source authority owning the observed payment.
    pub source_authority: String,
    /// Original observed payment reference.
    pub payment_ref: String,
    /// Stable refund operation / idempotency key.
    pub operation_ref: String,
    /// Positive refund amount to reserve.
    pub amount: Money,
    /// Canonical E51d refund policy version (`refund/1` or `l09_proportional_remaining/1`).
    pub policy_version: String,
    /// All eligible lines or an explicit targeted line subset.
    #[serde(default)]
    pub target: RefundTarget,
}

impl ReserveRefundHold {
    /// Validate wire fields before acquiring payment locks.
    pub fn validate(&self) -> Result<(), ProblemCode> {
        if self.amount.minor <= 0
            || ![
                self.source_authority.as_str(),
                self.payment_ref.as_str(),
                self.operation_ref.as_str(),
            ]
            .into_iter()
            .all(valid_reference)
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(())
    }
}

/// Executor reconciliation outcome for a previously reserved refund hold.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RefundHoldOutcome {
    /// Transport timeout or indeterminate provider state: hold stays reserved until reconciliation.
    PendingTimeout,
    /// Definitive provider confirmation: held shares become confirmed refunded shares.
    Confirmed {
        /// Authenticated provider evidence reference.
        evidence_ref: String,
    },
    /// Definitive provider decline: held shares are released once.
    Declined {
        /// Authenticated provider evidence reference.
        evidence_ref: String,
    },
}

/// Command payload to record an executor reconciliation outcome for a refund hold.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettleRefundHold {
    /// Trusted source authority owning the observed payment.
    pub source_authority: String,
    /// Original observed payment reference.
    pub payment_ref: String,
    /// Stable refund operation / idempotency key.
    pub operation_ref: String,
    /// Indeterminate timeout or definitive provider outcome.
    pub outcome: RefundHoldOutcome,
}

impl SettleRefundHold {
    /// Validate settlement input before acquiring locks.
    pub fn validate(&self) -> Result<(), ProblemCode> {
        if ![
            self.source_authority.as_str(),
            self.payment_ref.as_str(),
            self.operation_ref.as_str(),
        ]
        .into_iter()
        .all(valid_reference)
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        match &self.outcome {
            RefundHoldOutcome::PendingTimeout => Ok(()),
            RefundHoldOutcome::Confirmed { evidence_ref }
            | RefundHoldOutcome::Declined { evidence_ref } => {
                if valid_reference(evidence_ref) {
                    Ok(())
                } else {
                    Err(ProblemCode::ValidationInvalid)
                }
            }
        }
    }
}

/// Read-only query for a payment's original E48 distribution and linked refund holds.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadRefundCapacity {
    /// Trusted source authority owning the observed payment.
    pub source_authority: String,
    /// Original observed payment reference.
    pub payment_ref: String,
}

/// Persisted refund hold record linked to a payment's original E48 distribution.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefundHoldRecord {
    /// Durable prefixed ULID (`rhd_...`).
    pub hold_id: PrefixedUlid,
    /// Trusted source authority owning the observed payment.
    pub source_authority: String,
    /// Original observed payment reference.
    pub payment_ref: String,
    /// Stable refund operation / idempotency key.
    pub operation_ref: String,
    /// Canonical E51d refund policy version used when reserving.
    pub policy_version: String,
    /// Requested refund amount.
    pub requested: Money,
    /// Canonicalized target scope frozen at reservation time.
    pub target: RefundTarget,
    /// Frozen per-line breakdown computed under lock.
    pub plan: RefundAllocationPlan,
    /// Current lifecycle state (`Pending`, `Confirmed`, or `Declined`).
    pub state: AttemptState,
    /// Provider reconciliation evidence reference once definitively settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
    /// UTC timestamp when the hold was reserved.
    pub created_at: UtcTimestamp,
    /// UTC timestamp when the hold reached a terminal state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<UtcTimestamp>,
}

/// Point-in-time read of a payment's original E48 distribution and separate refund adjustments.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefundCapacitySnapshot {
    /// Trusted source authority owning the observed payment.
    pub source_authority: String,
    /// Original observed payment reference.
    pub payment_ref: String,
    /// Original immutable E48 confirmed line distribution.
    pub original_distribution: Vec<RefundLineBasis>,
    /// Live per-line basis incorporating confirmed and pending refund holds.
    pub current_basis: Vec<RefundLineBasis>,
    /// Linked refund adjustments stored separately from the original distribution.
    pub adjustments: Vec<RefundHoldRecord>,
    /// Aggregate remaining refundable amount across lines.
    pub total_refundable: Money,
    /// Aggregate amount currently held by `Pending` refund reservations.
    pub total_held: Money,
    /// Aggregate amount confirmed by `Confirmed` refund reservations.
    pub total_refunded: Money,
}

impl RefundCapacitySnapshot {
    /// True only when the line has zero held and zero confirmed refund amounts.
    pub fn can_issue_line(&self, obligation_ref: &str) -> Result<bool, ProblemCode> {
        let line = self
            .current_basis
            .iter()
            .find(|l| l.obligation_ref == obligation_ref)
            .ok_or(ProblemCode::ReferenceUnknown)?;
        Ok(!line.is_issuance_blocked())
    }

    /// True when the line currently has a pending refund hold awaiting executor reconciliation.
    pub fn is_line_held(&self, obligation_ref: &str) -> Result<bool, ProblemCode> {
        let line = self
            .current_basis
            .iter()
            .find(|l| l.obligation_ref == obligation_ref)
            .ok_or(ProblemCode::ReferenceUnknown)?;
        Ok(line.held.minor > 0)
    }
}

/// Compute a legacy `refund/1` LIFO release plan in the caller-supplied `posted_seq DESC` order.
///
/// Spends unallocated payment cash (`free_available = payment_refundable - sum(line_remaining)`)
/// first and touches lines in `posted_seq DESC` order only for the excess
/// (`line_needed = max(0, amount - free_available)`).
/// Kept strictly separate from L09 proportional allocation (`allocate_refund_over_remaining`).
pub fn plan_legacy_lifo_refund(
    basis_in_lifo_order: &[RefundLineBasis],
    operation_ref: &str,
    amount: Money,
    payment_refundable: Money,
) -> Result<RefundAllocationPlan, ProblemCode> {
    if !valid_reference(operation_ref) || amount.minor <= 0 || payment_refundable.minor < 0 {
        return Err(ProblemCode::ValidationInvalid);
    }
    let cur = amount.currency;
    if payment_refundable.currency != cur {
        return Err(ProblemCode::MoneyCurrencyMismatch);
    }
    if amount.minor > payment_refundable.minor {
        return Err(ProblemCode::RefundCapacityExceeded);
    }
    let mut seen = BTreeSet::new();
    let mut lines_remaining = 0_i64;
    let mut remainders = Vec::with_capacity(basis_in_lifo_order.len());
    for line in basis_in_lifo_order {
        if line.confirmed.currency != cur {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }
        let rem = line.remaining()?;
        if !seen.insert(line.obligation_ref.as_str()) {
            return Err(ProblemCode::ValidationInvalid);
        }
        lines_remaining = lines_remaining
            .checked_add(rem.minor)
            .ok_or(ProblemCode::ValidationInvalid)?;
        remainders.push((line.obligation_ref.clone(), rem));
    }
    let free_available = (payment_refundable.minor - lines_remaining).max(0);
    let mut needed = (amount.minor - free_available).max(0);
    let mut shares = Vec::with_capacity(remainders.len());
    for (obligation_ref, rem) in remainders {
        let take = rem.minor.min(needed);
        needed -= take;
        shares.push(RefundLineShare {
            obligation_ref,
            available_before: rem,
            share: Money::new(take, cur),
            remaining_after: Money::new(rem.minor - take, cur),
        });
    }
    if needed != 0 {
        return Err(ProblemCode::RefundCapacityExceeded);
    }
    shares.sort_unstable_by(|a, b| a.obligation_ref.cmp(&b.obligation_ref));
    Ok(RefundAllocationPlan {
        operation_ref: operation_ref.to_owned(),
        policy: RefundAllocationPolicy::LegacyRefundV1,
        requested: amount,
        eligible_capacity_before: payment_refundable,
        total_capacity_before: payment_refundable,
        total_capacity_after: Money::new(payment_refundable.minor - amount.minor, cur),
        lines: shares,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rub(minor: i64) -> Money {
        Money::new(minor, "RUB".parse().expect("RUB"))
    }

    #[test]
    fn legacy_lifo_plan_releases_in_posted_order_and_rejects_excess() {
        let basis_lifo = vec![
            RefundLineBasis {
                obligation_ref: "obl-b".into(),
                confirmed: rub(19500),
                refunded: rub(0),
                held: rub(0),
            },
            RefundLineBasis {
                obligation_ref: "obl-a".into(),
                confirmed: rub(12000),
                refunded: rub(0),
                held: rub(0),
            },
        ];
        let plan =
            plan_legacy_lifo_refund(&basis_lifo, "ref-lifo-1", rub(10500), rub(31500)).expect("p");
        assert_eq!(plan.policy, RefundAllocationPolicy::LegacyRefundV1);
        assert_eq!(plan.lines[0].obligation_ref, "obl-a");
        assert_eq!(plan.lines[0].share, rub(0));
        assert_eq!(plan.lines[1].obligation_ref, "obl-b");
        assert_eq!(plan.lines[1].share, rub(10500));
        assert_eq!(plan.total_capacity_after, rub(21000));

        assert_eq!(
            plan_legacy_lifo_refund(&basis_lifo, "ref-lifo-2", rub(31501), rub(31500)),
            Err(ProblemCode::RefundCapacityExceeded)
        );
    }

    #[test]
    fn legacy_lifo_plan_spends_free_cash_before_lines_and_handles_unallocated() {
        let basis_lifo = vec![RefundLineBasis {
            obligation_ref: "obl-a".into(),
            confirmed: rub(12000),
            refunded: rub(0),
            held: rub(0),
        }];
        let p1 =
            plan_legacy_lifo_refund(&basis_lifo, "ref-free-1", rub(15000), rub(31500)).expect("p1");
        assert_eq!(p1.eligible_capacity_before, rub(31500));
        assert_eq!(p1.total_capacity_before, rub(31500));
        assert_eq!(p1.total_capacity_after, rub(16500));
        assert_eq!(p1.lines[0].obligation_ref, "obl-a");
        assert_eq!(p1.lines[0].share, rub(0));
        assert_eq!(p1.lines[0].remaining_after, rub(12000));

        let p2 =
            plan_legacy_lifo_refund(&basis_lifo, "ref-free-2", rub(10000), rub(16500)).expect("p2");
        assert_eq!(p2.eligible_capacity_before, rub(16500));
        assert_eq!(p2.total_capacity_before, rub(16500));
        assert_eq!(p2.total_capacity_after, rub(6500));
        assert_eq!(p2.lines[0].share, rub(5500));
        assert_eq!(p2.lines[0].remaining_after, rub(6500));

        let unalloc =
            plan_legacy_lifo_refund(&[], "ref-unalloc", rub(25000), rub(100000)).expect("unalloc");
        assert!(unalloc.lines.is_empty());
        assert_eq!(unalloc.total_capacity_before, rub(100000));
        assert_eq!(unalloc.total_capacity_after, rub(75000));
    }

    #[test]
    fn request_validation_and_json_deny_unknown_fields() {
        use billium_platform::JsonObject;

        let req = ReserveRefundHold {
            source_authority: "exec-1".into(),
            payment_ref: "pay-1".into(),
            operation_ref: "ref-1".into(),
            amount: rub(100),
            policy_version: "refund/1".into(),
            target: RefundTarget::AllEligible,
        };
        assert_eq!(req.validate(), Ok(()));
        let encoded = JsonObject::encode(&req).expect("encode");
        let decoded: ReserveRefundHold = encoded.decode().expect("decode");
        assert_eq!(decoded, req);

        let raw = encoded.canonical().expect("canonical");
        let with_extra = format!("{},\"extra\":1}}", &raw[..raw.len() - 1]);
        let obj = JsonObject::parse(with_extra.as_bytes()).expect("parse");
        assert!(obj.decode::<ReserveRefundHold>().is_err());

        let zero = ReserveRefundHold {
            amount: rub(0),
            ..req
        };
        assert_eq!(zero.validate(), Err(ProblemCode::ValidationInvalid));
    }
}
