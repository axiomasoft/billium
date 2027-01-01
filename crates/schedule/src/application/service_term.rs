use std::collections::{BTreeMap, BTreeSet};

use billium_core::{DecimalId, ProblemCode, UtcTimestamp};
use billium_ledger::AllocationDistributionV1;
use billium_platform::valid_reference;
use billium_usage::digest;

use super::service_term_eval::{
    ProrationContext, check_readiness_prerequisites, finalize_record, hold_record, is_payment_hold,
    is_readiness_hold, keep_payment_hold, next_revision, resolve_separate_period,
    same_payment_semantics, same_readiness_semantics, verify_readiness_binding,
};
use crate::{
    OrderLineRef, PaymentBasis, PaymentCheck, ReadinessEvidence, SERVICE_TERM_TRANSITION_SCHEMA_V1,
    SERVICE_TERM_TRANSITION_VERSION_V1, ServiceObstacle, ServiceTermError, ServiceTermRecord,
    ServiceTermStatus, ServiceTermSummary, TermShiftAdjustmentRequest, TransitionOutcome,
    WaitReason,
};

/// Pure, deterministic coordinator for per-line service start and end transitions.
///
/// Tracks payment confirmations (E48) and readiness receipts (including D27b cloud probes)
/// as separate bases, enforces strict idempotency across new event IDs, applies E32 proration
/// rules for aligned mid-period starts, and supports halting new transitions for rollback.
#[derive(Clone, Debug, Default)]
pub struct ServiceTermLedger {
    records: BTreeMap<String, ServiceTermRecord>,
    seen_event_ids: BTreeMap<String, BTreeSet<String>>,
    adjustments: Vec<TermShiftAdjustmentRequest>,
    applied_adjustments: BTreeMap<String, String>,
    halted: bool,
    transition_count: u64,
}

impl ServiceTermLedger {
    /// Create an empty service term ledger.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of state-advancing transitions recorded (excludes idempotent replays and holds).
    pub fn transition_count(&self) -> u64 {
        self.transition_count
    }

    /// Whether new transitions are halted for rollback verification.
    pub fn is_halted(&self) -> bool {
        self.halted
    }

    /// Stop all new transitions while leaving started services readable and intact.
    pub fn halt_new_transitions(&mut self) {
        self.halted = true;
    }

    /// Resume accepting new transitions after rollback verification completes.
    pub fn resume_transitions(&mut self) {
        self.halted = false;
    }

    /// Read the current record for a transition key without mutating state.
    pub fn get(&self, transition_key: &str) -> Option<&ServiceTermRecord> {
        self.records.get(transition_key)
    }

    /// Read all audit-logged delivery event IDs observed for a transition key.
    pub fn seen_events(&self, transition_key: &str) -> Vec<String> {
        self.seen_event_ids
            .get(transition_key)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Return all pending separate term-shift adjustment requests.
    pub fn adjustments(&self) -> &[TermShiftAdjustmentRequest] {
        &self.adjustments
    }

    /// Reconcile every registered line without mutating any started or waiting record.
    pub fn reconcile_all(&self) -> Vec<ServiceTermSummary> {
        self.records
            .values()
            .map(|r| ServiceTermSummary {
                transition_key: r.transition_key.clone(),
                line_ref: r.order_line.line_ref.clone(),
                target_ref: r.order_line.target_ref.clone(),
                tenant_ref: r.order_line.tenant_ref.clone(),
                revision: r.revision,
                status: r.status,
                period_start: r.service_period.as_ref().map(|p| p.service_period.start),
                period_end: r.service_period.as_ref().map(|p| p.service_period.end),
                frozen_amount: r.frozen_amount,
                wait_reasons: r.wait_reasons.clone(),
                digest: r.digest.clone(),
            })
            .collect()
    }

    /// Register an E30 order line in `Waiting` state awaiting both payment and readiness.
    pub fn register_order_line(
        &mut self,
        order_line: OrderLineRef,
    ) -> Result<(TransitionOutcome, ServiceTermRecord), ServiceTermError> {
        self.ensure_not_halted()?;
        order_line.validate()?;
        let key = order_line.transition_key()?;
        if let Some(existing) = self.records.get(&key) {
            if existing.order_line == order_line {
                return Ok((TransitionOutcome::Replayed, existing.clone()));
            }
            return Err(ServiceTermError::new(
                ProblemCode::IdempotencyConflict,
                "order_line_conflict",
                "transition key already registered with different order line terms",
            )
            .with_record(existing.clone()));
        }
        let revision = DecimalId::new(1).map_err(|detail| {
            ServiceTermError::new(ProblemCode::ValidationInvalid, "invalid_revision", detail)
        })?;
        let mut record = ServiceTermRecord {
            schema: SERVICE_TERM_TRANSITION_SCHEMA_V1.into(),
            contract_version: SERVICE_TERM_TRANSITION_VERSION_V1.into(),
            transition_key: key.clone(),
            order_line,
            revision,
            status: ServiceTermStatus::Waiting,
            wait_reasons: vec![WaitReason::AwaitingBothBases],
            obstacle: None,
            payment_basis: None,
            readiness_evidence: None,
            service_period: None,
            start_trigger_at: None,
            frozen_amount: None,
            owner_escalation_required: false,
            readiness_receipt_requested: true,
            digest: String::new(),
        };
        record.reseal()?;
        self.records.insert(key.clone(), record.clone());
        self.seen_event_ids.entry(key).or_default();
        Ok((TransitionOutcome::Updated, record))
    }

    /// Register payment confirmation independently from an E48 [`AllocationDistributionV1`].
    pub fn record_payment_distribution(
        &mut self,
        transition_key: &str,
        distribution: &AllocationDistributionV1,
        event_id: &str,
        confirmed_at: UtcTimestamp,
        proration: Option<&ProrationContext<'_>>,
    ) -> Result<(TransitionOutcome, ServiceTermRecord), ServiceTermError> {
        self.ensure_not_halted()?;
        if !valid_reference(event_id) {
            return Err(ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "invalid_event_id",
                "delivery event_id must be a valid reference",
            ));
        }
        let mut record = self.load_cloned(transition_key)?;
        let check =
            PaymentBasis::check_distribution(distribution, &record.order_line, confirmed_at)
                .map_err(|err| err.with_record(record.clone()))?;

        let basis = match check {
            PaymentCheck::Confirmed(basis) => *basis,
            PaymentCheck::Held(reason, detail) => {
                if record.status == ServiceTermStatus::Started {
                    return Err(ServiceTermError::new(
                        ProblemCode::IdempotencyConflict,
                        "term_shift_requires_adjustment",
                        detail,
                    )
                    .with_record(record));
                }
                self.record_event(transition_key, event_id);
                let out = hold_record(&mut record, reason, detail, false, confirmed_at)?;
                self.records.insert(transition_key.into(), record.clone());
                return Ok((out, record));
            }
        };

        if let Some(existing) = &record.payment_basis {
            if same_payment_semantics(existing, &basis) {
                self.record_event(transition_key, event_id);
                return Ok((TransitionOutcome::Replayed, record));
            }
            if existing.allocated_amount != basis.allocated_amount {
                return Err(ServiceTermError::new(
                    ProblemCode::IdempotencyConflict,
                    "amount_mismatch",
                    format!(
                        "payment amount {} conflicts with previously confirmed {}",
                        basis.allocated_amount.minor, existing.allocated_amount.minor
                    ),
                )
                .with_record(record));
            }
            if record.status == ServiceTermStatus::Started {
                return Err(ServiceTermError::new(
                    ProblemCode::IdempotencyConflict,
                    "term_shift_requires_adjustment",
                    "confirmed service term already started; record a separate adjustment",
                )
                .with_record(record));
            }
        }

        self.record_event(transition_key, event_id);
        record.payment_basis = Some(basis);
        if record
            .obstacle
            .as_ref()
            .is_some_and(|o| is_payment_hold(o.reason))
        {
            record.obstacle = None;
        }
        let outcome = finalize_record(&mut record, proration)?;
        self.transition_count += u64::from(outcome == TransitionOutcome::Updated);
        self.records.insert(transition_key.into(), record.clone());
        Ok((outcome, record))
    }

    /// Register technical readiness or local activation independently from payment.
    pub fn record_readiness(
        &mut self,
        transition_key: &str,
        evidence: ReadinessEvidence,
        event_id: &str,
        proration: Option<&ProrationContext<'_>>,
    ) -> Result<(TransitionOutcome, ServiceTermRecord), ServiceTermError> {
        self.ensure_not_halted()?;
        if !valid_reference(event_id) || !valid_reference(&evidence.receipt_ref) {
            return Err(ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "invalid_readiness_reference",
                "event_id and receipt_ref must be valid references",
            ));
        }
        let mut record = self.load_cloned(transition_key)?;
        verify_readiness_binding(&evidence, &record)?;

        if let Some(existing) = &record.readiness_evidence {
            if same_readiness_semantics(existing, &evidence) {
                self.record_event(transition_key, event_id);
                return Ok((TransitionOutcome::Replayed, record));
            }
            if record.status == ServiceTermStatus::Started {
                return Err(ServiceTermError::new(
                    ProblemCode::IdempotencyConflict,
                    "term_shift_requires_adjustment",
                    "service already started; changing readiness requires a separate adjustment",
                )
                .with_record(record));
            }
        }

        if let Some((reason, detail, escalate)) =
            check_readiness_prerequisites(&evidence, &record.order_line)
        {
            self.record_event(transition_key, event_id);
            let retracted = record
                .obstacle
                .as_ref()
                .is_some_and(|o| is_payment_hold(o.reason))
                && record.payment_basis.is_some();
            let out = if retracted {
                // A readiness hold here would let the next valid probe start the service.
                keep_payment_hold(&mut record)?
            } else {
                hold_record(&mut record, reason, detail, escalate, evidence.observed_at)?
            };
            self.records.insert(transition_key.into(), record.clone());
            return Ok((out, record));
        }

        self.record_event(transition_key, event_id);
        record.readiness_evidence = Some(evidence);
        if record
            .obstacle
            .as_ref()
            .is_some_and(|o| is_readiness_hold(o.reason))
        {
            record.obstacle = None;
        }
        let outcome = finalize_record(&mut record, proration)?;
        self.transition_count += u64::from(outcome == TransitionOutcome::Updated);
        self.records.insert(transition_key.into(), record.clone());
        Ok((outcome, record))
    }

    /// Record a separate adjustment request for an already-started term without altering its dates.
    pub fn request_term_shift_adjustment(
        &mut self,
        transition_key: &str,
        proposed_start: UtcTimestamp,
        reason: impl Into<String>,
    ) -> Result<TermShiftAdjustmentRequest, ServiceTermError> {
        let record = self.load_cloned(transition_key)?;
        if record.status != ServiceTermStatus::Started {
            return Err(ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "service_not_started",
                "term shift adjustment requires an already-started service term",
            )
            .with_record(record));
        }
        let reason = reason.into();
        if reason.trim().is_empty() {
            return Err(ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "adjustment_reason_required",
                "adjustment reason must not be empty",
            ));
        }
        let mut req = TermShiftAdjustmentRequest {
            transition_key: record.transition_key,
            original_digest: record.digest,
            original_revision: record.revision,
            proposed_start,
            reason,
            digest: String::new(),
        };
        req.digest = digest(&req, "digest").map_err(|problem| {
            ServiceTermError::new(
                problem,
                "adjustment_digest_failed",
                "failed to compute adjustment request digest",
            )
        })?;
        self.adjustments.push(req.clone());
        Ok(req)
    }

    /// Clear a started line's term decision during refund review while keeping the installation,
    /// target reference, and frozen money evidence intact (Z61).
    pub fn retract_term_decision(
        &mut self,
        transition_key: &str,
        reason: impl Into<String>,
        observed_at: UtcTimestamp,
    ) -> Result<(TransitionOutcome, ServiceTermRecord), ServiceTermError> {
        let mut record = self.load_cloned(transition_key)?;
        let reason = reason.into();
        if reason.trim().is_empty() {
            return Err(ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "retract_reason_required",
                "retraction reason must not be empty",
            ));
        }
        if record.status == ServiceTermStatus::Waiting
            && record.service_period.is_none()
            && record.obstacle.as_ref().is_some_and(|o| {
                o.reason == WaitReason::PaymentReconciliationHold && o.detail == reason
            })
        {
            return Ok((TransitionOutcome::Replayed, record));
        }
        record.status = ServiceTermStatus::Waiting;
        record.wait_reasons = vec![WaitReason::PaymentReconciliationHold];
        record.obstacle = Some(ServiceObstacle {
            reason: WaitReason::PaymentReconciliationHold,
            detail: reason,
            escalate_to_owner: true,
            observed_at,
        });
        record.service_period = None;
        record.start_trigger_at = None;
        record.owner_escalation_required = true;
        record.readiness_receipt_requested = false;
        record.revision = next_revision(record.revision)?;
        record.reseal()?;
        self.records.insert(transition_key.into(), record.clone());
        Ok((TransitionOutcome::Held, record))
    }

    /// Apply an approved term-shift adjustment exactly once (Z61).
    ///
    /// A duplicate call with the same adjustment digest or approval reference returns
    /// [`TransitionOutcome::Replayed`] with the same single new revision and leaves
    /// all other lines untouched.
    pub fn apply_approved_term_shift(
        &mut self,
        request: &TermShiftAdjustmentRequest,
        approval_ref: &str,
    ) -> Result<(TransitionOutcome, ServiceTermRecord), ServiceTermError> {
        self.ensure_not_halted()?;
        if !valid_reference(approval_ref) {
            return Err(ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "invalid_approval_ref",
                "approval reference must be non-empty",
            ));
        }
        let record = self.load_cloned(&request.transition_key)?;
        let approval_key = format!("{}:approval:{approval_ref}", request.transition_key);
        let digest_key = format!("{}:digest:{}", request.transition_key, request.digest);
        if let Some(prev_digest) = self.applied_adjustments.get(&approval_key) {
            if prev_digest == &request.digest {
                return Ok((TransitionOutcome::Replayed, record));
            }
            return Err(ServiceTermError::new(
                ProblemCode::IdempotencyConflict,
                "approval_ref_conflict",
                "approval reference already used for a different adjustment",
            )
            .with_record(record));
        }
        if self.applied_adjustments.contains_key(&digest_key) {
            return Ok((TransitionOutcome::Replayed, record));
        }
        let registered = self
            .adjustments
            .iter()
            .any(|a| a.digest == request.digest && a.original_digest == request.original_digest);
        let compatible_state = record.status == ServiceTermStatus::Started
            && record.digest == request.original_digest
            || (record.status == ServiceTermStatus::Waiting
                && record.service_period.is_none()
                && record.obstacle.is_some()
                && record.payment_basis.is_some()
                && record.readiness_evidence.is_some()
                && registered);
        if !compatible_state {
            return Err(ServiceTermError::new(
                ProblemCode::IdempotencyConflict,
                "adjustment_basis_mismatch",
                "term shift adjustment does not match the active or retracted decision",
            )
            .with_record(record));
        }
        let resolved = resolve_separate_period(&record.order_line.terms, request.proposed_start)?;
        let mut updated = record;
        updated.status = ServiceTermStatus::Started;
        updated.wait_reasons.clear();
        updated.obstacle = None;
        updated.service_period = Some(resolved);
        updated.start_trigger_at = Some(request.proposed_start);
        updated.owner_escalation_required = false;
        updated.readiness_receipt_requested = false;
        updated.revision = next_revision(updated.revision)?;
        updated.reseal()?;
        self.applied_adjustments
            .insert(approval_key, request.digest.clone());
        self.applied_adjustments
            .insert(digest_key, request.digest.clone());
        self.transition_count += 1;
        self.records
            .insert(request.transition_key.clone(), updated.clone());
        Ok((TransitionOutcome::Updated, updated))
    }

    fn ensure_not_halted(&self) -> Result<(), ServiceTermError> {
        if self.halted {
            return Err(ServiceTermError::new(
                ProblemCode::IdempotencyConflict,
                "transitions_halted",
                "new service term transitions are halted for rollback verification",
            ));
        }
        Ok(())
    }

    fn load_cloned(&self, key: &str) -> Result<ServiceTermRecord, ServiceTermError> {
        self.records.get(key).cloned().ok_or_else(|| {
            ServiceTermError::new(
                ProblemCode::ReferenceUnknown,
                "order_line_unknown",
                format!("unknown service term transition key: {key}"),
            )
        })
    }

    fn record_event(&mut self, key: &str, event_id: &str) {
        self.seen_event_ids
            .entry(key.into())
            .or_default()
            .insert(event_id.into());
    }
}
