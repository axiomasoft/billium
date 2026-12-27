use std::collections::BTreeMap;

use billium_core::{DecimalId, ProblemCode, UtcTimestamp};
use billium_platform::valid_reference;

use super::plan_change_eval::{
    SubscriptionPlanState, build_basis, bump_revision, compare_snapshot, derive_key, validate_init,
};
use crate::{
    ChangeTiming, PLAN_CHANGE_SCHEMA_V1, PeriodQuote, PlanChangeError, PlanChangeOutcome,
    PlanChangeRecord, PlanChangeStatus, PlanRollbackView, SeatUsageSnapshot, ServiceTermRecord,
    ServiceTermStatus, SnapshotComparison, SnapshotVersionAnchor, TariffSelection,
    TarifflerSnapshotBasis,
};

/// Input command to record an immediate upgrade or a future end-of-period downgrade.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlanChangeRequest {
    /// Idempotent command key.
    pub command_id: String,
    /// Owning tenant reference.
    pub tenant_ref: String,
    /// Contract reference.
    pub contract_ref: String,
    /// Subscription reference.
    pub subscription_ref: String,
    /// Period reference in which the change is requested.
    pub period_ref: String,
    /// Expected current plan revision (compare-and-set).
    pub expected_revision: DecimalId,
    /// Requested target tariff selection.
    pub target_selection: TariffSelection,
    /// Request timestamp (UTC `Z`).
    pub requested_at: UtcTimestamp,
    /// Verified E33 service term status at command time.
    pub e33_term: ServiceTermRecord,
    /// Current verified S04 snapshot version anchor expected by the caller.
    pub expected_snapshot_rev_ref: String,
}

type ChangeResult = (
    PlanChangeOutcome,
    PlanChangeRecord,
    Option<TarifflerSnapshotBasis>,
);

/// Deterministic coordinator for seat upgrades, deferred downgrades, and boundary application.
#[derive(Clone, Debug, Default)]
pub struct PlanChangeCoordinator {
    subscriptions: BTreeMap<String, SubscriptionPlanState>,
    changes_by_command: BTreeMap<String, PlanChangeRecord>,
    bases_by_ref: BTreeMap<String, TarifflerSnapshotBasis>,
    bases_by_change_key: BTreeMap<String, String>,
    applied_boundary_executors: BTreeMap<String, String>,
    boundary_application_count: u64,
}

impl PlanChangeCoordinator {
    /// Create an empty plan change coordinator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Total number of boundary transitions actually applied (excludes replays/races).
    pub fn boundary_application_count(&self) -> u64 {
        self.boundary_application_count
    }

    /// Total number of distinct [`TarifflerSnapshotBasis`] records emitted.
    pub fn emitted_basis_count(&self) -> usize {
        self.bases_by_ref.len()
    }

    /// Return the emitted basis for a change key, if any.
    pub fn basis_for_change(&self, change_key: &str) -> Option<&TarifflerSnapshotBasis> {
        self.bases_by_change_key
            .get(change_key)
            .and_then(|r| self.bases_by_ref.get(r))
    }

    /// Return the recorded change by command ID, if present.
    pub fn change_by_command(&self, command_id: &str) -> Option<&PlanChangeRecord> {
        self.changes_by_command.get(command_id)
    }

    /// Return the winning executor ID for an applied boundary transition, if any.
    pub fn winning_executor(&self, change_key: &str) -> Option<&str> {
        self.applied_boundary_executors
            .get(change_key)
            .map(String::as_str)
    }

    /// Initialize a subscription bound to an E33 confirmation and S04 snapshot anchor.
    pub fn initialize_subscription(
        &mut self,
        tenant_ref: impl Into<String>,
        contract_ref: impl Into<String>,
        subscription_ref: impl Into<String>,
        selection: TariffSelection,
        e33_term: &ServiceTermRecord,
        snapshot: SnapshotVersionAnchor,
    ) -> Result<SeatUsageSnapshot, PlanChangeError> {
        let (tenant_ref, contract_ref, subscription_ref) = (
            tenant_ref.into(),
            contract_ref.into(),
            subscription_ref.into(),
        );
        let (terms, paid_right_through) = validate_init(
            &tenant_ref,
            &contract_ref,
            &subscription_ref,
            &selection,
            e33_term,
            &snapshot,
        )?;
        if self.subscriptions.contains_key(&subscription_ref) {
            return Err(PlanChangeError::new(
                ProblemCode::IdempotencyConflict,
                "subscription_already_initialized",
                format!("subscription {subscription_ref} is already initialized"),
            ));
        }
        let revision = DecimalId::new(1).map_err(|d| {
            PlanChangeError::new(ProblemCode::ValidationInvalid, "invalid_revision", d)
        })?;
        let state = SubscriptionPlanState {
            tenant_ref,
            contract_ref,
            subscription_ref: subscription_ref.clone(),
            revision,
            active_selection: selection,
            active_terms: terms,
            active_snapshot: snapshot,
            paid_right_through,
            pending_downgrade: None,
            e33_transition_key: e33_term.transition_key.clone(),
        };
        let usage = state.seat_usage(0);
        self.subscriptions.insert(subscription_ref, state);
        Ok(usage)
    }

    /// Evaluate and record an upgrade (`EffectiveImmediately`) or downgrade (`PendingEndOfPeriod`).
    pub fn request_change(
        &mut self,
        req: PlanChangeRequest,
    ) -> Result<ChangeResult, PlanChangeError> {
        if !valid_reference(&req.command_id) || !valid_reference(&req.period_ref) {
            return Err(PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "invalid_command_reference",
                "command_id and period_ref must be valid references",
            ));
        }
        let state = self.load_state(&req.subscription_ref)?;
        let preserved = state.seat_usage(0);
        if state.tenant_ref != req.tenant_ref || state.contract_ref != req.contract_ref {
            return Err(PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "foreign_contract",
                "tenant or contract does not own this subscription",
            )
            .with_rights(preserved));
        }
        if let Some(existing) = self.changes_by_command.get(&req.command_id) {
            if existing.subscription_ref == req.subscription_ref
                && existing.tenant_ref == req.tenant_ref
                && existing.contract_ref == req.contract_ref
                && existing.target_selection == req.target_selection
                && existing.period_ref == req.period_ref
            {
                let basis = self.basis_for_change(&existing.change_key).cloned();
                return Ok((PlanChangeOutcome::Replayed, existing.clone(), basis));
            }
            return Err(PlanChangeError::new(
                ProblemCode::IdempotencyConflict,
                "command_id_conflict",
                "command_id was already used with different plan change terms",
            )
            .with_rights(preserved));
        }
        if req.expected_revision != state.revision {
            return Err(PlanChangeError::new(
                ProblemCode::IdempotencyConflict,
                "stale_revision",
                format!(
                    "expected {} != active {}",
                    req.expected_revision, state.revision
                ),
            )
            .with_rights(preserved));
        }
        if req.expected_snapshot_rev_ref != state.active_snapshot.snapshot_rev_ref {
            return Err(PlanChangeError::new(
                ProblemCode::IdempotencyConflict,
                "snapshot_version_mismatch",
                "caller snapshot anchor does not match active S04 snapshot revision",
            )
            .with_rights(preserved));
        }
        if req.e33_term.transition_key != state.e33_transition_key {
            return Err(PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "e33_binding_mismatch",
                "E33 transition key does not match subscription binding",
            )
            .with_rights(preserved));
        }
        let target_terms = req
            .target_selection
            .validate()
            .map_err(|e| e.with_rights(preserved.clone()))?;
        let change_key = derive_key(
            "plc",
            &req.contract_ref,
            &req.subscription_ref,
            &req.command_id,
        )?;
        let next_rev = bump_revision(state.revision)?;

        let (timing, status, effective_from, wait_reason) =
            if req.e33_term.status != ServiceTermStatus::Started {
                (
                    ChangeTiming::EffectiveImmediately,
                    PlanChangeStatus::WaitingPrerequisites,
                    req.requested_at,
                    Some("e33_service_term_not_started".into()),
                )
            } else {
                let (t, eff) = state
                    .active_selection
                    .classify_change(
                        &req.target_selection,
                        req.requested_at,
                        state.paid_right_through,
                    )
                    .map_err(|e| e.with_rights(preserved))?;
                let st = match t {
                    ChangeTiming::EffectiveImmediately => PlanChangeStatus::Applied,
                    ChangeTiming::PendingEndOfPeriod => PlanChangeStatus::ScheduledPendingEop,
                };
                (t, st, eff, None)
            };

        let mut rec = PlanChangeRecord {
            schema: PLAN_CHANGE_SCHEMA_V1.into(),
            change_key: change_key.clone(),
            command_id: req.command_id.clone(),
            tenant_ref: req.tenant_ref,
            contract_ref: req.contract_ref,
            subscription_ref: req.subscription_ref.clone(),
            period_ref: req.period_ref,
            revision: next_rev,
            timing,
            status,
            previous_selection: state.active_selection.clone(),
            target_selection: req.target_selection.clone(),
            effective_from,
            preserved_period_end: state.paid_right_through,
            wait_reason,
            snapshot_basis_ref: None,
            digest: String::new(),
        };
        let emitted = if status == PlanChangeStatus::Applied {
            let basis = build_basis(&state, &rec, &target_terms, effective_from)?;
            rec.snapshot_basis_ref = Some(basis.basis_ref.clone());
            self.bases_by_ref
                .insert(basis.basis_ref.clone(), basis.clone());
            self.bases_by_change_key
                .insert(change_key, basis.basis_ref.clone());
            Some(basis)
        } else {
            None
        };
        rec.reseal()?;
        self.changes_by_command.insert(req.command_id, rec.clone());
        if let Some(s) = self.subscriptions.get_mut(&req.subscription_ref) {
            s.revision = next_rev;
            match status {
                PlanChangeStatus::Applied => {
                    s.active_selection = req.target_selection;
                    s.active_terms = target_terms;
                    s.pending_downgrade = None;
                }
                PlanChangeStatus::ScheduledPendingEop => s.pending_downgrade = Some(rec.clone()),
                PlanChangeStatus::WaitingPrerequisites => {}
            }
        }
        let outcome = match status {
            PlanChangeStatus::Applied => PlanChangeOutcome::Updated,
            PlanChangeStatus::ScheduledPendingEop => PlanChangeOutcome::ScheduledPendingEop,
            PlanChangeStatus::WaitingPrerequisites => PlanChangeOutcome::HeldWaiting,
        };
        Ok((outcome, rec, emitted))
    }

    /// Apply a scheduled downgrade exactly once at boundary `T` after re-reading `current_period`.
    pub fn apply_boundary_transition(
        &mut self,
        subscription_ref: &str,
        executor_id: &str,
        command_id: &str,
        current_period: &PeriodQuote,
        at: UtcTimestamp,
    ) -> Result<(PlanChangeOutcome, PlanChangeRecord, TarifflerSnapshotBasis), PlanChangeError>
    {
        if !valid_reference(executor_id) || !valid_reference(command_id) {
            return Err(PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "invalid_executor_reference",
                "executor_id and command_id must be valid references",
            ));
        }
        let state = self.load_state(subscription_ref)?;
        let preserved = state.seat_usage(0);
        if let Some(existing) = self.changes_by_command.get(command_id)
            && existing.status == PlanChangeStatus::Applied
            && existing.subscription_ref == subscription_ref
            && let Some(basis) = self.basis_for_change(&existing.change_key).cloned()
        {
            return Ok((PlanChangeOutcome::Replayed, existing.clone(), basis));
        }
        let pending = state.pending_downgrade.clone().ok_or_else(|| {
            PlanChangeError::new(
                ProblemCode::IdempotencyConflict,
                "no_pending_downgrade",
                "no pending end-of-period downgrade scheduled for subscription",
            )
            .with_rights(preserved.clone())
        })?;
        if pending.command_id != command_id {
            return Err(PlanChangeError::new(
                ProblemCode::IdempotencyConflict,
                "command_id_mismatch",
                "boundary command_id does not match pending downgrade",
            )
            .with_rights(preserved));
        }
        if current_period.service_period.end != state.paid_right_through {
            return Err(PlanChangeError::new(
                ProblemCode::IdempotencyConflict,
                "period_boundary_mismatch",
                "re-read period end does not match preserved subscription boundary T",
            )
            .with_rights(preserved));
        }
        if at.inner().as_microsecond() < pending.effective_from.inner().as_microsecond() {
            return Err(PlanChangeError::new(
                ProblemCode::IdempotencyConflict,
                "boundary_not_reached",
                format!(
                    "{} is before boundary {}; downgrade inactive",
                    at, pending.effective_from
                ),
            )
            .with_rights(preserved));
        }
        let target_terms = pending.target_selection.validate()?;
        let basis = build_basis(&state, &pending, &target_terms, pending.effective_from)?;
        let next_rev = bump_revision(state.revision)?;
        let mut applied = pending;
        applied.status = PlanChangeStatus::Applied;
        applied.revision = next_rev;
        applied.snapshot_basis_ref = Some(basis.basis_ref.clone());
        applied.reseal()?;
        self.bases_by_ref
            .insert(basis.basis_ref.clone(), basis.clone());
        self.bases_by_change_key
            .insert(applied.change_key.clone(), basis.basis_ref.clone());
        self.applied_boundary_executors
            .insert(applied.change_key.clone(), executor_id.into());
        self.boundary_application_count += 1;
        self.changes_by_command
            .insert(applied.command_id.clone(), applied.clone());
        if let Some(s) = self.subscriptions.get_mut(subscription_ref) {
            s.revision = next_rev;
            s.active_selection = applied.target_selection.clone();
            s.active_terms = target_terms;
            s.pending_downgrade = None;
        }
        Ok((PlanChangeOutcome::Updated, applied, basis))
    }

    /// Compare and confirm the returned S04 snapshot, rejecting older epochs.
    pub fn confirm_tariffler_snapshot(
        &mut self,
        basis_ref: &str,
        returned: SnapshotVersionAnchor,
    ) -> Result<SnapshotComparison, PlanChangeError> {
        let basis = self.bases_by_ref.get(basis_ref).cloned().ok_or_else(|| {
            PlanChangeError::new(
                ProblemCode::ReferenceUnknown,
                "basis_unknown",
                format!("unknown snapshot basis: {basis_ref}"),
            )
        })?;
        returned.validate()?;
        let state = self.load_state(&basis.subscription_ref)?;
        if returned.policy_epoch < state.active_snapshot.policy_epoch {
            return Err(PlanChangeError::new(
                ProblemCode::IdempotencyConflict,
                "stale_snapshot_rejected",
                "refusing to replace newer decision with an older S04 snapshot",
            )
            .with_rights(state.seat_usage(0)));
        }
        let cmp = compare_snapshot(&basis, &returned);
        if cmp.matches
            && let Some(s) = self.subscriptions.get_mut(&basis.subscription_ref)
        {
            s.active_snapshot = returned;
        }
        Ok(cmp)
    }

    /// Inspect occupied seats vs active limit, remaining rights, excess, and admission eligibility.
    pub fn seat_usage(
        &self,
        subscription_ref: &str,
        occupied_seats: u32,
    ) -> Result<SeatUsageSnapshot, PlanChangeError> {
        self.load_state(subscription_ref)
            .map(|s| s.seat_usage(occupied_seats))
    }

    /// Read-only rollback view comparing active snapshot against an external version.
    pub fn rollback_view(
        &self,
        subscription_ref: &str,
        external_snapshot: &SnapshotVersionAnchor,
    ) -> Result<PlanRollbackView, PlanChangeError> {
        let s = self.load_state(subscription_ref)?;
        Ok(PlanRollbackView {
            subscription_ref: s.subscription_ref,
            external_snapshot_is_stale: external_snapshot.policy_epoch
                < s.active_snapshot.policy_epoch,
            active_snapshot: s.active_snapshot,
            pending_change: s.pending_downgrade,
            preserved_period_end: s.paid_right_through,
        })
    }

    fn load_state(&self, subscription_ref: &str) -> Result<SubscriptionPlanState, PlanChangeError> {
        self.subscriptions
            .get(subscription_ref)
            .cloned()
            .ok_or_else(|| {
                PlanChangeError::new(
                    ProblemCode::ReferenceUnknown,
                    "subscription_unknown",
                    format!("unknown subscription: {subscription_ref}"),
                )
            })
    }
}
