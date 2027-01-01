use billium_core::{DecimalId, ProblemCode, UtcTimestamp, WireMoney};
use billium_platform::valid_reference;
use billium_rating::RatingPeriod;
use jiff::tz::TimeZone;

use super::{evaluate_addon_or_next_period, quote, quote_addon_proration};
use crate::{
    AddonEvaluation, AddonLineInput, AddonProrationQuote, Boundary, BoundaryKind, OrderLineRef,
    PaymentBasis, PeriodQuote, ProbeEntitlementMode, ReadinessEvidence, ResolvedServicePeriod,
    ScheduleTerms, ServiceObstacle, ServiceTargetKind, ServiceTermError, ServiceTermRecord,
    ServiceTermStatus, StartProfile, TransitionOutcome, WaitReason,
};

/// Context passed when finalizing an [`StartProfile::AlignedPeriodProrated`] line via E32.
#[derive(Clone, Debug)]
pub struct ProrationContext<'a> {
    /// Active pinned period quote that must remain unchanged.
    pub active_period: &'a PeriodQuote,
    /// Next period terms used when activation falls on or after the active period end.
    pub next_terms: Option<&'a ScheduleTerms>,
    /// Add-on and usage lines evaluated by E32.
    pub addon_lines: &'a [AddonLineInput],
}

pub(super) fn next_revision(current: DecimalId) -> Result<DecimalId, ServiceTermError> {
    let next = current.get().checked_add(1).ok_or_else(|| {
        ServiceTermError::new(
            ProblemCode::ValidationInvalid,
            "revision_overflow",
            "service term revision overflow",
        )
    })?;
    DecimalId::new(next).map_err(|detail| {
        ServiceTermError::new(ProblemCode::ValidationInvalid, "invalid_revision", detail)
    })
}

pub(super) fn same_payment_semantics(a: &PaymentBasis, b: &PaymentBasis) -> bool {
    a.contract_version == b.contract_version
        && a.distribution_version == b.distribution_version
        && a.distribution_digest == b.distribution_digest
        && a.invoice_ref == b.invoice_ref
        && a.obligation_ref == b.obligation_ref
        && a.basis_ref == b.basis_ref
        && a.allocated_amount == b.allocated_amount
        && a.remaining_amount == b.remaining_amount
        && a.allocation_ref == b.allocation_ref
}

pub(super) fn same_readiness_semantics(a: &ReadinessEvidence, b: &ReadinessEvidence) -> bool {
    a.receipt_ref == b.receipt_ref
        && a.order_ref == b.order_ref
        && a.line_ref == b.line_ref
        && a.target_ref == b.target_ref
        && a.tenant_ref == b.tenant_ref
        && a.target_kind == b.target_kind
        && a.observed_at == b.observed_at
        && a.probe == b.probe
        && a.activation_receipt_ref == b.activation_receipt_ref
}

pub(super) fn verify_readiness_binding(
    evidence: &ReadinessEvidence,
    record: &ServiceTermRecord,
) -> Result<(), ServiceTermError> {
    let line = &record.order_line;
    if evidence.tenant_ref != line.tenant_ref {
        return Err(ServiceTermError::new(
            ProblemCode::ValidationInvalid,
            "tenant_mismatch",
            format!(
                "readiness tenant {} does not match order line tenant {}",
                evidence.tenant_ref, line.tenant_ref
            ),
        )
        .with_record(record.clone()));
    }
    if evidence.target_ref != line.target_ref {
        return Err(ServiceTermError::new(
            ProblemCode::IdempotencyConflict,
            "target_mismatch",
            format!(
                "readiness target {} does not match order line target {}",
                evidence.target_ref, line.target_ref
            ),
        )
        .with_record(record.clone()));
    }
    if evidence.order_ref != line.order_ref
        || evidence.line_ref != line.line_ref
        || evidence.target_kind != line.target_kind
    {
        return Err(ServiceTermError::new(
            ProblemCode::ValidationInvalid,
            "order_line_mismatch",
            "readiness evidence does not match bound order, line, or target kind",
        )
        .with_record(record.clone()));
    }
    Ok(())
}

pub(super) fn check_readiness_prerequisites(
    evidence: &ReadinessEvidence,
    line: &OrderLineRef,
) -> Option<(WaitReason, String, bool)> {
    match evidence.target_kind {
        ServiceTargetKind::CloudSite => {
            let Some(probe) = &evidence.probe else {
                return Some((
                    WaitReason::ReadinessProbeMissing,
                    "cloud site requires D27b technical probe evidence before start".into(),
                    false,
                ));
            };
            if probe.probe_mode == ProbeEntitlementMode::RequiresFullLicense {
                return Some((
                    WaitReason::FullLicenseRequiredBeforeStart,
                    "probe requires full license before start; holding transition for owner".into(),
                    true,
                ));
            }
            if probe.has_paid_entitlement_grant {
                return Some((
                    WaitReason::PaidEntitlementPreGranted,
                    "technical probe must not grant paid entitlement before service start".into(),
                    true,
                ));
            }
            if probe.assignment_version != line.expected_assignment_version {
                return Some((
                    WaitReason::AssignmentVersionMismatch,
                    format!(
                        "assignment version {} != expected {}",
                        probe.assignment_version, line.expected_assignment_version
                    ),
                    false,
                ));
            }
            if probe.edition != line.expected_edition {
                return Some((
                    WaitReason::EditionMismatch,
                    format!(
                        "edition {} != expected {}",
                        probe.edition, line.expected_edition
                    ),
                    false,
                ));
            }
            if !probe.resource_ready
                || !probe.login_probe_passed
                || !valid_reference(&probe.build_ref)
            {
                return Some((
                    WaitReason::ReadinessProbeMissing,
                    "resource, build reference, or login probe check is incomplete".into(),
                    false,
                ));
            }
            None
        }
        ServiceTargetKind::LocalActivation => {
            let valid = evidence
                .activation_receipt_ref
                .as_deref()
                .is_some_and(valid_reference);
            if valid {
                None
            } else {
                Some((
                    WaitReason::ReadinessProbeMissing,
                    "local activation requires a valid activation receipt reference".into(),
                    false,
                ))
            }
        }
    }
}

pub(super) fn is_payment_hold(reason: WaitReason) -> bool {
    matches!(
        reason,
        WaitReason::AwaitingPaymentBasis
            | WaitReason::AwaitingFullInvoicePayment
            | WaitReason::PaymentReconciliationHold
    )
}

pub(super) fn is_readiness_hold(reason: WaitReason) -> bool {
    matches!(
        reason,
        WaitReason::ReadinessProbeMissing
            | WaitReason::FullLicenseRequiredBeforeStart
            | WaitReason::PaidEntitlementPreGranted
            | WaitReason::EditionMismatch
            | WaitReason::AssignmentVersionMismatch
    )
}

pub(super) fn hold_record(
    record: &mut ServiceTermRecord,
    reason: WaitReason,
    detail: String,
    escalate: bool,
    observed_at: UtcTimestamp,
) -> Result<TransitionOutcome, ServiceTermError> {
    let same_obstacle = record.obstacle.as_ref().is_some_and(|o| {
        o.reason == reason && o.detail == detail && o.escalate_to_owner == escalate
    });
    if same_obstacle && record.wait_reasons == vec![reason] {
        return Ok(TransitionOutcome::Replayed);
    }
    if is_payment_hold(reason) {
        record.payment_basis = None;
    } else if is_readiness_hold(reason) {
        record.readiness_evidence = None;
    }
    record.status = ServiceTermStatus::Waiting;
    record.wait_reasons = vec![reason];
    record.obstacle = Some(ServiceObstacle {
        reason,
        detail,
        escalate_to_owner: escalate,
        observed_at,
    });
    record.owner_escalation_required = escalate;
    record.readiness_receipt_requested =
        is_readiness_hold(reason) || reason == WaitReason::AwaitingReadinessReceipt;
    record.revision = next_revision(record.revision)?;
    record.reseal()?;
    Ok(TransitionOutcome::Held)
}

/// Drop readiness that is no longer valid while an unresolved payment hold stays in force.
pub(super) fn keep_payment_hold(
    record: &mut ServiceTermRecord,
) -> Result<TransitionOutcome, ServiceTermError> {
    if record.readiness_evidence.take().is_some() {
        record.revision = next_revision(record.revision)?;
        record.reseal()?;
    }
    Ok(TransitionOutcome::Held)
}

pub(super) fn finalize_record(
    record: &mut ServiceTermRecord,
    proration: Option<&ProrationContext<'_>>,
) -> Result<TransitionOutcome, ServiceTermError> {
    if let Some(obstacle) = &record.obstacle
        && (is_payment_hold(obstacle.reason) || is_readiness_hold(obstacle.reason))
    {
        record.status = ServiceTermStatus::Waiting;
        record.wait_reasons = vec![obstacle.reason];
        record.owner_escalation_required = obstacle.escalate_to_owner;
        record.readiness_receipt_requested = is_readiness_hold(obstacle.reason);
        record.service_period = None;
        record.start_trigger_at = None;
        record.frozen_amount = None;
        record.revision = next_revision(record.revision)?;
        record.reseal()?;
        return Ok(TransitionOutcome::Held);
    }
    let Some(payment) = record.payment_basis.clone() else {
        record.status = ServiceTermStatus::Waiting;
        record.wait_reasons = vec![WaitReason::AwaitingPaymentBasis];
        record.obstacle = None;
        record.owner_escalation_required = false;
        record.readiness_receipt_requested = false;
        record.revision = next_revision(record.revision)?;
        record.reseal()?;
        return Ok(TransitionOutcome::Updated);
    };
    let Some(readiness) = record.readiness_evidence.clone() else {
        record.status = ServiceTermStatus::Waiting;
        record.wait_reasons = vec![WaitReason::AwaitingReadinessReceipt];
        record.obstacle = None;
        record.owner_escalation_required = false;
        record.readiness_receipt_requested = true;
        record.revision = next_revision(record.revision)?;
        record.reseal()?;
        return Ok(TransitionOutcome::Updated);
    };

    let trigger_at = readiness.observed_at;
    let (resolved, frozen_amount, deferred) = match record.order_line.start_profile {
        StartProfile::SeparatePerTarget => {
            let period = resolve_separate_period(&record.order_line.terms, trigger_at)?;
            (period, payment.allocated_amount, None)
        }
        StartProfile::AlignedPeriodProrated => {
            let ctx = proration.ok_or_else(|| {
                ServiceTermError::new(
                    ProblemCode::ValidationInvalid,
                    "proration_context_required",
                    "aligned prorated start profile requires E32 proration context",
                )
            })?;
            resolve_aligned_prorated(&record.order_line, trigger_at, &payment, ctx)?
        }
    };

    if let Some((refusal_reason, refusal_detail)) = deferred {
        record.status = ServiceTermStatus::Waiting;
        record.wait_reasons = vec![refusal_reason];
        record.obstacle = Some(ServiceObstacle {
            reason: refusal_reason,
            detail: refusal_detail,
            escalate_to_owner: false,
            observed_at: trigger_at,
        });
        record.service_period = Some(resolved);
        record.start_trigger_at = None;
        record.frozen_amount = None;
        record.owner_escalation_required = false;
        record.readiness_receipt_requested = false;
        record.revision = next_revision(record.revision)?;
        record.reseal()?;
        return Ok(TransitionOutcome::Held);
    }

    record.status = ServiceTermStatus::Started;
    record.wait_reasons.clear();
    record.obstacle = None;
    record.service_period = Some(resolved);
    record.start_trigger_at = Some(trigger_at);
    record.frozen_amount = Some(frozen_amount);
    record.owner_escalation_required = false;
    record.readiness_receipt_requested = false;
    record.revision = next_revision(record.revision)?;
    record.reseal()?;
    Ok(TransitionOutcome::Updated)
}

pub(super) fn resolve_separate_period(
    terms: &ScheduleTerms,
    trigger_at: UtcTimestamp,
) -> Result<ResolvedServicePeriod, ServiceTermError> {
    let zone = TimeZone::get(&terms.calendar.timezone).map_err(|_| {
        ServiceTermError::new(
            ProblemCode::ValidationInvalid,
            "invalid_timezone",
            "contract timezone is not a valid IANA identifier",
        )
    })?;
    let mut anchored = terms.clone();
    anchored.calendar.anchor_local = trigger_at.inner().to_zoned(zone).datetime();
    let period = quote(&anchored, 0).map_err(|problem| {
        ServiceTermError::new(
            problem,
            "period_quote_failed",
            "failed to resolve full service period from readiness timestamp",
        )
    })?;
    Ok(ResolvedServicePeriod {
        service_period: period.service_period,
        start_boundary: period.start_boundary,
        end_boundary: period.end_boundary,
        timezone: terms.calendar.timezone.clone(),
        proration_quote: None,
        proration_refusal: None,
        boundary_transition_next_period: None,
        schedule_period_digest: period.digest,
    })
}

type ProratedOutcome = (
    ResolvedServicePeriod,
    WireMoney,
    Option<(WaitReason, String)>,
);

fn build_prorated_period(
    zone: &TimeZone,
    trigger_at: UtcTimestamp,
    payment: &PaymentBasis,
    pq: AddonProrationQuote,
    active_digest: &str,
) -> Result<ProratedOutcome, ServiceTermError> {
    if payment.allocated_amount != pq.total_amount {
        return Err(ServiceTermError::new(
            ProblemCode::IdempotencyConflict,
            "amount_mismatch",
            format!(
                "payment amount {} != prorated E32 total {}",
                payment.allocated_amount.minor, pq.total_amount.minor
            ),
        ));
    }
    let local = trigger_at.inner().to_zoned(zone.clone());
    let start_boundary = Boundary {
        utc: trigger_at,
        requested_local: local.datetime(),
        resolved_local: local.datetime(),
        offset_seconds: local.offset().seconds(),
        disposition: BoundaryKind::Exact,
    };
    Ok((
        ResolvedServicePeriod {
            service_period: RatingPeriod {
                start: trigger_at,
                end: pq.period_end.utc,
            },
            start_boundary,
            end_boundary: pq.period_end.clone(),
            timezone: pq.timezone.clone(),
            proration_quote: Some(pq),
            proration_refusal: None,
            boundary_transition_next_period: None,
            schedule_period_digest: active_digest.into(),
        },
        payment.allocated_amount,
        None,
    ))
}

fn resolve_aligned_prorated(
    line: &OrderLineRef,
    trigger_at: UtcTimestamp,
    payment: &PaymentBasis,
    ctx: &ProrationContext<'_>,
) -> Result<ProratedOutcome, ServiceTermError> {
    let currency = line.expected_amount.currency;
    let zone = TimeZone::get(&line.terms.calendar.timezone).map_err(|_| {
        ServiceTermError::new(
            ProblemCode::ValidationInvalid,
            "invalid_timezone",
            "contract timezone is not a valid IANA identifier",
        )
    })?;
    if let Some(next_terms) = ctx.next_terms {
        match evaluate_addon_or_next_period(
            &line.terms,
            next_terms,
            ctx.active_period,
            trigger_at,
            currency,
            ctx.addon_lines,
        )
        .map_err(|r| ServiceTermError::new(r.problem, "proration_refused", r.to_string()))?
        {
            AddonEvaluation::CurrentPeriodProration(pq) => {
                build_prorated_period(&zone, trigger_at, payment, pq, &ctx.active_period.digest)
            }
            AddonEvaluation::NextPeriodRequired(tr) => {
                let next = tr.next_period;
                Ok((
                    ResolvedServicePeriod {
                        service_period: next.service_period,
                        start_boundary: next.start_boundary.clone(),
                        end_boundary: next.end_boundary.clone(),
                        timezone: line.terms.calendar.timezone.clone(),
                        proration_quote: None,
                        proration_refusal: Some(tr.refused),
                        boundary_transition_next_period: Some(next.clone()),
                        schedule_period_digest: next.digest,
                    },
                    payment.allocated_amount,
                    Some((
                        WaitReason::BoundaryTransitionRequired,
                        "activation reached period end; old price deferred pending next period"
                            .into(),
                    )),
                ))
            }
        }
    } else {
        let pq = quote_addon_proration(
            &line.terms,
            ctx.active_period,
            trigger_at,
            currency,
            ctx.addon_lines,
            None,
        )
        .map_err(|r| ServiceTermError::new(r.problem, "proration_refused", r.to_string()))?;
        build_prorated_period(&zone, trigger_at, payment, pq, &ctx.active_period.digest)
    }
}
