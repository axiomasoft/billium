use std::collections::BTreeMap;

use billium_core::{DecimalId, ProblemCode, UtcTimestamp};
use billium_platform::valid_reference;

use crate::domain::{bump_control_rev, control_command_digest};
use crate::{
    ControlOutcome, ControlReceipt, ControlReconciliationView, DisableRenewalRequest,
    FreezeSubscriptionRequest, HistoricalAccessAction, RenewalDecision, RenewalDirective,
    SUBSCRIPTION_CONTROL_SCHEMA_V1, SubscriptionControlError, SubscriptionControlInit,
    SubscriptionControlState, SubscriptionLifecycleState,
};

/// Pure coordinator keeping renewal cancellation, freeze gating, and sibling subscriptions separate.
#[derive(Clone, Debug, Default)]
pub struct SubscriptionControlLedger {
    subscriptions: BTreeMap<String, SubscriptionControlState>,
    receipts: BTreeMap<String, ControlReceipt>,
    freeze_transitions: BTreeMap<String, u64>,
}

impl SubscriptionControlLedger {
    /// Create an empty subscription control ledger.
    pub fn new() -> Self {
        Self::default()
    }

    /// Read current state for one subscription (tenant/contract checked; no foreign leak).
    pub fn get(
        &self,
        subscription_ref: &str,
        tenant_ref: &str,
        contract_ref: &str,
    ) -> Result<SubscriptionControlState, SubscriptionControlError> {
        let state = self.load_owned(subscription_ref, tenant_ref, contract_ref)?;
        Ok(state)
    }

    /// Number of actual `-> Frozen` state transitions recorded for one subscription.
    pub fn freeze_transition_count(&self, subscription_ref: &str) -> u64 {
        self.freeze_transitions
            .get(subscription_ref)
            .copied()
            .unwrap_or(0)
    }

    /// Recover a prior command receipt after lost response (strict tenant/contract check).
    pub fn find_command(
        &self,
        command_id: &str,
        tenant_ref: &str,
        contract_ref: &str,
    ) -> Result<Option<ControlReceipt>, SubscriptionControlError> {
        let Some(receipt) = self.receipts.get(command_id) else {
            return Ok(None);
        };
        if receipt.tenant_ref != tenant_ref || receipt.contract_ref != contract_ref {
            return Err(SubscriptionControlError::new(
                ProblemCode::ValidationInvalid,
                "foreign_contract",
                "caller tenant or contract does not own this command receipt",
            ));
        }
        Ok(Some(receipt.clone()))
    }

    /// Register one independent subscription.
    pub fn register_subscription(
        &mut self,
        init: SubscriptionControlInit,
    ) -> Result<SubscriptionControlState, SubscriptionControlError> {
        if ![
            init.subscription_ref.as_str(),
            init.contract_ref.as_str(),
            init.tenant_ref.as_str(),
            init.product_code.as_str(),
        ]
        .into_iter()
        .all(valid_reference)
        {
            return Err(SubscriptionControlError::new(
                ProblemCode::ValidationInvalid,
                "invalid_subscription_reference",
                "subscription, contract, tenant, and product references must be valid",
            ));
        }
        if init.paid_through.inner().as_microsecond()
            <= init.current_period_start.inner().as_microsecond()
        {
            return Err(SubscriptionControlError::new(
                ProblemCode::ValidationInvalid,
                "invalid_period_bounds",
                "paid_through must be strictly after current_period_start",
            ));
        }
        if self.subscriptions.contains_key(&init.subscription_ref) {
            return Err(SubscriptionControlError::new(
                ProblemCode::IdempotencyConflict,
                "subscription_already_exists",
                format!("subscription {} already registered", init.subscription_ref),
            ));
        }
        let rev = DecimalId::new(1).map_err(|d| {
            SubscriptionControlError::new(ProblemCode::ValidationInvalid, "invalid_revision", d)
        })?;
        let zero_check = DecimalId::new(1).map_err(|d| {
            SubscriptionControlError::new(ProblemCode::ValidationInvalid, "invalid_revision", d)
        })?;
        let mut state = SubscriptionControlState {
            schema: SUBSCRIPTION_CONTROL_SCHEMA_V1.into(),
            subscription_ref: init.subscription_ref.clone(),
            contract_ref: init.contract_ref,
            tenant_ref: init.tenant_ref,
            product_code: init.product_code,
            lifecycle: SubscriptionLifecycleState::Active,
            auto_renew: RenewalDirective::Enabled,
            paid_through: init.paid_through,
            current_period_start: init.current_period_start,
            next_period_start: init.next_period_start,
            revision: rev,
            verified_check_version: zero_check,
            last_freeze_check: None,
            waiting_blockers: Vec::new(),
            frozen_at: None,
            auto_exec_halted: false,
            digest: String::new(),
        };
        state.reseal()?;
        self.subscriptions
            .insert(init.subscription_ref, state.clone());
        Ok(state)
    }

    /// Disable automatic renewal on one subscription without resetting its active paid term.
    pub fn disable_renewal(
        &mut self,
        req: DisableRenewalRequest,
    ) -> Result<(ControlOutcome, ControlReceipt), SubscriptionControlError> {
        if !valid_reference(&req.command_id) || req.reason.trim().is_empty() {
            return Err(SubscriptionControlError::new(
                ProblemCode::ValidationInvalid,
                "invalid_renewal_request",
                "command_id must be valid and reason must not be empty",
            ));
        }
        let mut state =
            self.load_owned(&req.subscription_ref, &req.tenant_ref, &req.contract_ref)?;
        let cmd_digest = control_command_digest(&(
            "disable_renewal",
            &req.subscription_ref,
            &req.contract_ref,
            &req.tenant_ref,
            &req.effective_at.to_string(),
            &req.reason,
        ))?;
        if let Some(existing) = self.check_replay(&req.command_id, &cmd_digest, &state)? {
            return Ok((ControlOutcome::Replayed, existing));
        }
        // Refuse retroactive cancellation if the next period has already started.
        if req.requested_at.inner().as_microsecond()
            >= state.next_period_start.inner().as_microsecond()
            && req.effective_at.inner().as_microsecond()
                <= state.next_period_start.inner().as_microsecond()
        {
            return Err(SubscriptionControlError::new(
                ProblemCode::IdempotencyConflict,
                "next_period_already_started",
                "cannot retroactively cancel renewal after next period has already started",
            )
            .with_state(state));
        }
        state.auto_renew = RenewalDirective::Disabled {
            effective_at: req.effective_at,
            reason: req.reason,
            command_id: req.command_id.clone(),
            disabled_at: req.requested_at,
        };
        state.revision = bump_control_rev(state.revision)?;
        state.reseal()?;
        self.subscriptions
            .insert(req.subscription_ref.clone(), state.clone());
        let receipt = self.store_receipt(
            req.command_id,
            cmd_digest,
            ControlOutcome::Updated,
            req.requested_at,
            state,
        );
        Ok((ControlOutcome::Updated, receipt))
    }

    /// Freeze one subscription only after shifts, documents, queues, and check version clear.
    pub fn request_freeze(
        &mut self,
        req: FreezeSubscriptionRequest,
    ) -> Result<(ControlOutcome, ControlReceipt), SubscriptionControlError> {
        if !valid_reference(&req.command_id) {
            return Err(SubscriptionControlError::new(
                ProblemCode::ValidationInvalid,
                "invalid_command_id",
                "command_id must be a valid reference",
            ));
        }
        let mut state =
            self.load_owned(&req.subscription_ref, &req.tenant_ref, &req.contract_ref)?;
        let cmd_digest = control_command_digest(&(
            "request_freeze",
            &req.subscription_ref,
            &req.contract_ref,
            &req.tenant_ref,
            req.expected_check_version.get(),
            req.check.check_version.get(),
            req.check.open_shifts,
            req.check.unconfirmed_documents,
            req.check.pending_queues,
        ))?;
        if let Some(existing) = self.check_replay(&req.command_id, &cmd_digest, &state)? {
            return Ok((ControlOutcome::Replayed, existing));
        }
        if state.auto_exec_halted {
            return Err(SubscriptionControlError::new(
                ProblemCode::IdempotencyConflict,
                "auto_exec_halted",
                "automatic execution of disputed commands is halted for reconciliation",
            )
            .with_state(state));
        }
        if req.expected_check_version != req.check.check_version
            || req.check.check_version.get() < state.verified_check_version.get()
        {
            return Err(SubscriptionControlError::new(
                ProblemCode::IdempotencyConflict,
                "stale_check_version",
                "freeze readiness check version is stale or mismatched before commit",
            )
            .with_state(state));
        }
        if state.lifecycle == SubscriptionLifecycleState::Frozen {
            let receipt = self.store_receipt(
                req.command_id,
                cmd_digest,
                ControlOutcome::Replayed,
                req.requested_at,
                state,
            );
            return Ok((ControlOutcome::Replayed, receipt));
        }
        let blockers = req.check.blockers();
        let outcome = if blockers.is_empty() {
            state.lifecycle = SubscriptionLifecycleState::Frozen;
            state.waiting_blockers.clear();
            state.frozen_at = Some(req.check.checked_at);
            *self
                .freeze_transitions
                .entry(state.subscription_ref.clone())
                .or_insert(0) += 1;
            ControlOutcome::Updated
        } else {
            state.lifecycle = SubscriptionLifecycleState::FreezePending;
            state.waiting_blockers = blockers;
            state.frozen_at = None;
            ControlOutcome::HeldWaitingReceipts
        };
        state.verified_check_version = req.check.check_version;
        state.last_freeze_check = Some(req.check);
        state.revision = bump_control_rev(state.revision)?;
        state.reseal()?;
        self.subscriptions
            .insert(req.subscription_ref, state.clone());
        let receipt =
            self.store_receipt(req.command_id, cmd_digest, outcome, req.requested_at, state);
        Ok((outcome, receipt))
    }

    /// Mark one subscription `PastDue` without touching any other subscription.
    pub fn mark_past_due(
        &mut self,
        subscription_ref: &str,
        tenant_ref: &str,
        contract_ref: &str,
        command_id: &str,
        observed_at: UtcTimestamp,
    ) -> Result<(ControlOutcome, ControlReceipt), SubscriptionControlError> {
        if !valid_reference(command_id) {
            return Err(SubscriptionControlError::new(
                ProblemCode::ValidationInvalid,
                "invalid_command_id",
                "command_id must be a valid reference",
            ));
        }
        let mut state = self.load_owned(subscription_ref, tenant_ref, contract_ref)?;
        let cmd_digest =
            control_command_digest(&("mark_past_due", subscription_ref, contract_ref, tenant_ref))?;
        if let Some(existing) = self.check_replay(command_id, &cmd_digest, &state)? {
            return Ok((ControlOutcome::Replayed, existing));
        }
        if state.lifecycle == SubscriptionLifecycleState::Frozen {
            return Err(SubscriptionControlError::new(
                ProblemCode::IdempotencyConflict,
                "subscription_frozen",
                "cannot transition frozen subscription to past_due",
            )
            .with_state(state));
        }
        state.lifecycle = SubscriptionLifecycleState::PastDue;
        state.revision = bump_control_rev(state.revision)?;
        state.reseal()?;
        self.subscriptions
            .insert(subscription_ref.into(), state.clone());
        let receipt = self.store_receipt(
            command_id.into(),
            cmd_digest,
            ControlOutcome::Updated,
            observed_at,
            state,
        );
        Ok((ControlOutcome::Updated, receipt))
    }

    /// Evaluate whether renewal is permitted at `period_start`.
    pub fn evaluate_renewal(
        &self,
        subscription_ref: &str,
        tenant_ref: &str,
        contract_ref: &str,
        period_start: UtcTimestamp,
    ) -> RenewalDecision {
        let Ok(state) = self.load_owned(subscription_ref, tenant_ref, contract_ref) else {
            return RenewalDecision::DeniedForeignContract;
        };
        if state.auto_exec_halted {
            return RenewalDecision::BlockedAutoExecHalted;
        }
        if state.lifecycle == SubscriptionLifecycleState::Frozen {
            return RenewalDecision::BlockedFrozen;
        }
        match state.auto_renew {
            RenewalDirective::Enabled => RenewalDecision::Renew,
            RenewalDirective::Disabled { effective_at, .. } => {
                if period_start.inner().as_microsecond() >= effective_at.inner().as_microsecond() {
                    RenewalDecision::SkipCancelled
                } else {
                    RenewalDecision::Renew
                }
            }
        }
    }

    /// Verify permitted historical actions for already-paid periods (`target_period_end <= paid_through`).
    pub fn check_past_period_action(
        &self,
        subscription_ref: &str,
        tenant_ref: &str,
        contract_ref: &str,
        _action: HistoricalAccessAction,
        target_period_end: UtcTimestamp,
    ) -> Result<(), SubscriptionControlError> {
        let state = self.load_owned(subscription_ref, tenant_ref, contract_ref)?;
        if target_period_end.inner().as_microsecond() <= state.paid_through.inner().as_microsecond()
        {
            Ok(())
        } else {
            Err(SubscriptionControlError::new(
                ProblemCode::ValidationInvalid,
                "period_not_paid",
                "historical access is only guaranteed up to paid_through",
            )
            .with_state(state))
        }
    }

    /// Rollback safeguard: pause automatic execution while keeping renewal prohibitions intact.
    pub fn halt_disputed_auto_execution(
        &mut self,
        subscription_ref: &str,
        tenant_ref: &str,
        contract_ref: &str,
    ) -> Result<ControlReconciliationView, SubscriptionControlError> {
        let mut state = self.load_owned(subscription_ref, tenant_ref, contract_ref)?;
        state.auto_exec_halted = true;
        state.revision = bump_control_rev(state.revision)?;
        state.reseal()?;
        self.subscriptions
            .insert(subscription_ref.into(), state.clone());
        Ok(ControlReconciliationView {
            subscription_ref: state.subscription_ref,
            lifecycle: state.lifecycle,
            auto_exec_halted: state.auto_exec_halted,
            renewal_prohibition_preserved: matches!(
                state.auto_renew,
                RenewalDirective::Disabled { .. }
            ),
            paid_through: state.paid_through,
            waiting_blockers: state.waiting_blockers,
            digest: state.digest,
        })
    }

    fn load_owned(
        &self,
        subscription_ref: &str,
        tenant_ref: &str,
        contract_ref: &str,
    ) -> Result<SubscriptionControlState, SubscriptionControlError> {
        let state = self
            .subscriptions
            .get(subscription_ref)
            .cloned()
            .ok_or_else(|| {
                SubscriptionControlError::new(
                    ProblemCode::ReferenceUnknown,
                    "subscription_unknown",
                    format!("unknown subscription: {subscription_ref}"),
                )
            })?;
        if state.tenant_ref != tenant_ref || state.contract_ref != contract_ref {
            return Err(SubscriptionControlError::new(
                ProblemCode::ValidationInvalid,
                "foreign_contract",
                "tenant or contract does not own this subscription",
            ));
        }
        Ok(state)
    }

    fn check_replay(
        &self,
        command_id: &str,
        cmd_digest: &str,
        state: &SubscriptionControlState,
    ) -> Result<Option<ControlReceipt>, SubscriptionControlError> {
        let Some(existing) = self.receipts.get(command_id) else {
            return Ok(None);
        };
        if existing.command_digest == cmd_digest {
            return Ok(Some(existing.clone()));
        }
        Err(SubscriptionControlError::new(
            ProblemCode::IdempotencyConflict,
            "command_id_conflict",
            "command_id was already recorded with different parameters",
        )
        .with_state(state.clone()))
    }

    fn store_receipt(
        &mut self,
        command_id: String,
        command_digest: String,
        outcome: ControlOutcome,
        recorded_at: UtcTimestamp,
        state: SubscriptionControlState,
    ) -> ControlReceipt {
        let receipt = ControlReceipt {
            command_id: command_id.clone(),
            command_digest,
            subscription_ref: state.subscription_ref.clone(),
            contract_ref: state.contract_ref.clone(),
            tenant_ref: state.tenant_ref.clone(),
            outcome,
            resulting_revision: state.revision,
            recorded_at,
            state_snapshot: state,
        };
        self.receipts.insert(command_id, receipt.clone());
        receipt
    }
}
