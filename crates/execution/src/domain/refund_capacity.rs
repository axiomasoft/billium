use std::collections::{BTreeMap, BTreeSet};

use billium_core::ProblemCode;
use serde::{Deserialize, Serialize};

use crate::{
    AttemptState, ProviderCapacity, RefundAllocationPlan, RefundAllocationRequest, RefundLineBasis,
    RefundTarget, aggregate_refund_capacity, allocate_refund_over_remaining,
};

/// Recorded refund adjustment linked to a payment's original E48 distribution.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedRefund {
    /// Frozen deterministic plan computed at reservation time.
    pub plan: RefundAllocationPlan,
    /// Canonicalized target scope frozen at reservation time.
    pub target: RefundTarget,
    /// Current lifecycle state (`Pending` holds capacity, `Confirmed` executes, `Declined` releases).
    pub state: AttemptState,
}

/// Stateful per-payment refund capacity tracker preserving the immutable E48 basis
/// separately from linked refund adjustments (`Pending`, `Confirmed`, `Declined`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefundCapacityState {
    original: Vec<RefundLineBasis>,
    adjustments: Vec<RecordedRefund>,
}

impl RefundCapacityState {
    /// Initialize from confirmed E48 line amounts (sorted by stable `obligation_ref`).
    pub fn from_confirmed(lines: &[RefundLineBasis]) -> Result<Self, ProblemCode> {
        let _ = aggregate_refund_capacity(lines)?;
        let mut original = lines.to_vec();
        original.sort_unstable_by(|a, b| a.obligation_ref.cmp(&b.obligation_ref));
        Ok(Self {
            original,
            adjustments: Vec::new(),
        })
    }

    /// Original E48 confirmed distribution (read separately from refund adjustments).
    pub fn original_distribution(&self) -> &[RefundLineBasis] {
        &self.original
    }

    /// Linked refund adjustments recorded against this payment.
    pub fn adjustments(&self) -> &[RecordedRefund] {
        &self.adjustments
    }

    /// Current per-line basis incorporating all `Confirmed` (refunded) and `Pending` (held) adjustments.
    pub fn current_basis(&self) -> Result<Vec<RefundLineBasis>, ProblemCode> {
        let mut current = self.original.clone();
        let index: BTreeMap<&str, usize> = self
            .original
            .iter()
            .enumerate()
            .map(|(i, line)| (line.obligation_ref.as_str(), i))
            .collect();
        for adj in &self.adjustments {
            if adj.state == AttemptState::Declined {
                continue;
            }
            for share in &adj.plan.lines {
                if share.share.minor == 0 {
                    continue;
                }
                let idx = *index
                    .get(share.obligation_ref.as_str())
                    .ok_or(ProblemCode::ReferenceUnknown)?;
                let line = &mut current[idx];
                match adj.state {
                    AttemptState::Pending => {
                        line.held.minor = line
                            .held
                            .minor
                            .checked_add(share.share.minor)
                            .ok_or(ProblemCode::ValidationInvalid)?;
                    }
                    AttemptState::Confirmed => {
                        line.refunded.minor = line
                            .refunded
                            .minor
                            .checked_add(share.share.minor)
                            .ok_or(ProblemCode::ValidationInvalid)?;
                    }
                    AttemptState::Declined => {}
                }
            }
        }
        for line in &current {
            let _ = line.remaining()?;
        }
        Ok(current)
    }

    /// Aggregate `ProviderCapacity` reflecting all confirmed and pending holds.
    pub fn provider_capacity(&self) -> Result<ProviderCapacity, ProblemCode> {
        let basis = self.current_basis()?;
        aggregate_refund_capacity(&basis)
    }

    /// Check whether a line is allowed to proceed to issuance (false if any refund is held or confirmed).
    pub fn can_issue_line(&self, obligation_ref: &str) -> Result<bool, ProblemCode> {
        let basis = self.current_basis()?;
        let line = basis
            .iter()
            .find(|l| l.obligation_ref == obligation_ref)
            .ok_or(ProblemCode::ReferenceUnknown)?;
        Ok(!line.is_issuance_blocked())
    }

    /// Idempotently plan and hold a refund on remaining capacity.
    ///
    /// - Same `operation_ref` with identical `(policy, amount, canonical target)` replays the
    ///   original breakdown without mutating state (`Ok((plan, true))`).
    /// - Same `operation_ref` with any differing parameter fails with `IdempotencyConflict`
    ///   without mutating state.
    /// - Insufficient capacity fails with `RefundCapacityExceeded` without mutating state.
    pub fn reserve_refund(
        &mut self,
        request: &RefundAllocationRequest,
    ) -> Result<(RefundAllocationPlan, bool), ProblemCode> {
        let known: BTreeSet<&str> = self
            .original
            .iter()
            .map(|l| l.obligation_ref.as_str())
            .collect();
        let canonical_target = match request.target.canonicalize(&known)? {
            None => RefundTarget::AllEligible,
            Some(set) => RefundTarget::SelectedLines {
                obligation_refs: set.into_iter().collect(),
            },
        };
        if let Some(existing) = self
            .adjustments
            .iter()
            .find(|adj| adj.plan.operation_ref == request.operation_ref)
        {
            let same = existing.plan.policy == request.policy
                && existing.plan.requested == request.amount
                && existing.target == canonical_target;
            return if same {
                Ok((existing.plan.clone(), true))
            } else {
                Err(ProblemCode::IdempotencyConflict)
            };
        }
        let basis = self.current_basis()?;
        let plan = allocate_refund_over_remaining(&basis, request)?;
        self.adjustments.push(RecordedRefund {
            plan: plan.clone(),
            target: canonical_target,
            state: AttemptState::Pending,
        });
        Ok((plan, false))
    }

    /// Confirm a pending refund (moves held shares into executed `refunded` shares).
    pub fn confirm_refund(&mut self, operation_ref: &str) -> Result<&RecordedRefund, ProblemCode> {
        let adj = self
            .adjustments
            .iter_mut()
            .find(|a| a.plan.operation_ref == operation_ref)
            .ok_or(ProblemCode::ReferenceUnknown)?;
        match adj.state {
            AttemptState::Pending => {
                adj.state = AttemptState::Confirmed;
                Ok(adj)
            }
            AttemptState::Confirmed => Ok(adj),
            AttemptState::Declined => Err(ProblemCode::IdempotencyConflict),
        }
    }

    /// Decline a pending refund (releases held capacity once).
    pub fn decline_refund(&mut self, operation_ref: &str) -> Result<&RecordedRefund, ProblemCode> {
        let adj = self
            .adjustments
            .iter_mut()
            .find(|a| a.plan.operation_ref == operation_ref)
            .ok_or(ProblemCode::ReferenceUnknown)?;
        match adj.state {
            AttemptState::Pending => {
                adj.state = AttemptState::Declined;
                Ok(adj)
            }
            AttemptState::Declined => Ok(adj),
            AttemptState::Confirmed => Err(ProblemCode::IdempotencyConflict),
        }
    }
}
