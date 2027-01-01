//! Regression tests ensuring active holds cannot be bypassed by arrival of the other basis.

#[path = "support/service_term_fixture.rs"]
#[expect(dead_code, reason = "shared test helper module")]
mod fixture;

use std::error::Error;

use billium_schedule::{
    ProbeEntitlementMode, ServiceTargetKind, ServiceTermLedger, ServiceTermStatus, StartProfile,
    TransitionOutcome, WaitReason,
};
use fixture::{CloudProbeInput, cloud_readiness, distribution_q8, msk_terms, order_line};

fn line_b() -> Result<billium_schedule::OrderLineRef, Box<dyn Error>> {
    let terms = msk_terms(
        "site-b-point-5",
        "off_airesto_p_v1",
        1,
        "2027-02-01T00:00:00",
    )?;
    order_line(
        "site-b-point-5",
        "obl-b",
        "target-site-b-point-5",
        19_500,
        ServiceTargetKind::CloudSite,
        StartProfile::SeparatePerTarget,
        terms,
    )
}

fn valid_probe_b(receipt_ref: &str) -> Result<billium_schedule::ReadinessEvidence, Box<dyn Error>> {
    cloud_readiness(CloudProbeInput {
        receipt_ref,
        line_ref: "site-b-point-5",
        target_ref: "target-site-b-point-5",
        tenant_ref: "P",
        observed_at: "2027-02-02T21:00:00Z",
        assignment_version: 7,
        edition: 12,
        probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
        has_paid_entitlement_grant: false,
    })
}

#[test]
fn payment_reconciliation_hold_is_not_bypassed_by_readiness_arrival() -> Result<(), Box<dyn Error>>
{
    let pay_at = "2027-02-01T20:00:00Z".parse()?;
    let full = distribution_q8(12_000, 19_500, true, false)?;
    let held_dist = distribution_q8(12_000, 19_500, true, true)?;
    let ready = valid_probe_b("rcpt-b-ok")?;

    // Case 1: Fresh line -> PaymentReconciliationHold -> valid readiness stays Held.
    let mut ledger = ServiceTermLedger::new();
    let (_, reg) = ledger.register_order_line(line_b()?)?;
    let key = reg.transition_key;

    let (h_out, h_rec) =
        ledger.record_payment_distribution(&key, &held_dist, "evt-pay-hold", pay_at, None)?;
    assert_eq!(h_out, TransitionOutcome::Held);
    assert_eq!(h_rec.status, ServiceTermStatus::Waiting);
    assert_eq!(
        h_rec.wait_reasons,
        vec![WaitReason::PaymentReconciliationHold]
    );
    assert!(h_rec.payment_basis.is_none());

    let (r_out, r_rec) = ledger.record_readiness(&key, ready.clone(), "evt-ready-ok", None)?;
    assert_eq!(r_out, TransitionOutcome::Held);
    assert_eq!(r_rec.status, ServiceTermStatus::Waiting);
    assert_eq!(
        r_rec.wait_reasons,
        vec![WaitReason::PaymentReconciliationHold]
    );
    assert_eq!(
        r_rec.obstacle.as_ref().map(|o| o.reason),
        Some(WaitReason::PaymentReconciliationHold)
    );
    assert!(r_rec.payment_basis.is_none());
    assert!(r_rec.readiness_evidence.is_some());
    assert!(r_rec.service_period.is_none());
    assert!(r_rec.start_trigger_at.is_none());
    assert!(r_rec.frozen_amount.is_none());
    assert_eq!(ledger.transition_count(), 0);

    // Replaying the same readiness keeps the hold unchanged.
    let (rep_out, rep_rec) = ledger.record_readiness(&key, ready.clone(), "evt-ready-dup", None)?;
    assert_eq!(rep_out, TransitionOutcome::Replayed);
    assert_eq!(rep_rec, r_rec);
    assert_eq!(ledger.transition_count(), 0);

    // Explicit clean payment confirmation resolves the payment hold and starts the service.
    let (ok_out, ok_rec) =
        ledger.record_payment_distribution(&key, &full, "evt-pay-resolved", pay_at, None)?;
    assert_eq!(ok_out, TransitionOutcome::Updated);
    assert_eq!(ok_rec.status, ServiceTermStatus::Started);
    assert!(ok_rec.wait_reasons.is_empty());
    assert!(ok_rec.obstacle.is_none());
    assert_eq!(ledger.transition_count(), 1);

    // Case 2: Prior confirmed payment superseded by PaymentReconciliationHold -> readiness stays Held.
    let mut prior = ServiceTermLedger::new();
    let (_, preg) = prior.register_order_line(line_b()?)?;
    let pkey = preg.transition_key;
    let (p_out, p_rec) = prior.record_payment_distribution(&pkey, &full, "evt-p1", pay_at, None)?;
    assert_eq!(p_out, TransitionOutcome::Updated);
    assert!(p_rec.payment_basis.is_some());

    let (ph_out, ph_rec) =
        prior.record_payment_distribution(&pkey, &held_dist, "evt-p-hold", pay_at, None)?;
    assert_eq!(ph_out, TransitionOutcome::Held);
    assert!(ph_rec.payment_basis.is_none());
    assert_eq!(
        ph_rec.wait_reasons,
        vec![WaitReason::PaymentReconciliationHold]
    );

    let (pr_out, pr_rec) = prior.record_readiness(&pkey, ready, "evt-r-after-hold", None)?;
    assert_eq!(pr_out, TransitionOutcome::Held);
    assert_eq!(pr_rec.status, ServiceTermStatus::Waiting);
    assert_eq!(
        pr_rec.wait_reasons,
        vec![WaitReason::PaymentReconciliationHold]
    );
    assert!(pr_rec.service_period.is_none());
    assert!(pr_rec.frozen_amount.is_none());
    assert_eq!(prior.transition_count(), 1);

    // Re-delivering the clean payment after reconciliation clears the hold and starts.
    let (res_out, res_rec) =
        prior.record_payment_distribution(&pkey, &full, "evt-p-reconciled", pay_at, None)?;
    assert_eq!(res_out, TransitionOutcome::Updated);
    assert_eq!(res_rec.status, ServiceTermStatus::Started);
    Ok(())
}

#[test]
fn full_license_hold_is_not_bypassed_by_payment_arrival() -> Result<(), Box<dyn Error>> {
    let pay_at = "2027-02-01T20:00:00Z".parse()?;
    let full = distribution_q8(12_000, 19_500, true, false)?;
    let full_lic = cloud_readiness(CloudProbeInput {
        receipt_ref: "rcpt-full-lic",
        line_ref: "site-b-point-5",
        target_ref: "target-site-b-point-5",
        tenant_ref: "P",
        observed_at: "2027-02-02T20:00:00Z",
        assignment_version: 7,
        edition: 12,
        probe_mode: ProbeEntitlementMode::RequiresFullLicense,
        has_paid_entitlement_grant: false,
    })?;
    let ready = valid_probe_b("rcpt-b-ok")?;

    // Case 1: Fresh line -> FullLicenseRequiredBeforeStart -> confirmed payment stays Held & escalated.
    let mut ledger = ServiceTermLedger::new();
    let (_, reg) = ledger.register_order_line(line_b()?)?;
    let key = reg.transition_key;

    let (h_out, h_rec) = ledger.record_readiness(&key, full_lic.clone(), "evt-fl", None)?;
    assert_eq!(h_out, TransitionOutcome::Held);
    assert_eq!(h_rec.status, ServiceTermStatus::Waiting);
    assert_eq!(
        h_rec.wait_reasons,
        vec![WaitReason::FullLicenseRequiredBeforeStart]
    );
    assert!(h_rec.owner_escalation_required);
    assert!(h_rec.readiness_receipt_requested);
    assert!(h_rec.readiness_evidence.is_none());

    let (p_out, p_rec) =
        ledger.record_payment_distribution(&key, &full, "evt-pay-ok", pay_at, None)?;
    assert_eq!(p_out, TransitionOutcome::Held);
    assert_eq!(p_rec.status, ServiceTermStatus::Waiting);
    assert_eq!(
        p_rec.wait_reasons,
        vec![WaitReason::FullLicenseRequiredBeforeStart]
    );
    assert_eq!(
        p_rec.obstacle.as_ref().map(|o| o.reason),
        Some(WaitReason::FullLicenseRequiredBeforeStart)
    );
    assert!(p_rec.owner_escalation_required);
    assert!(p_rec.readiness_receipt_requested);
    assert!(p_rec.payment_basis.is_some());
    assert!(p_rec.readiness_evidence.is_none());
    assert!(p_rec.service_period.is_none());
    assert!(p_rec.start_trigger_at.is_none());
    assert!(p_rec.frozen_amount.is_none());
    assert_eq!(ledger.transition_count(), 0);

    // Replaying the same payment keeps the hold and escalation unchanged.
    let (rep_out, rep_rec) =
        ledger.record_payment_distribution(&key, &full, "evt-pay-dup", pay_at, None)?;
    assert_eq!(rep_out, TransitionOutcome::Replayed);
    assert_eq!(rep_rec, p_rec);
    assert_eq!(ledger.transition_count(), 0);

    // Explicit valid readiness probe resolves the obstacle and starts the service.
    let (ok_out, ok_rec) =
        ledger.record_readiness(&key, ready.clone(), "evt-ready-resolved", None)?;
    assert_eq!(ok_out, TransitionOutcome::Updated);
    assert_eq!(ok_rec.status, ServiceTermStatus::Started);
    assert!(ok_rec.wait_reasons.is_empty());
    assert!(ok_rec.obstacle.is_none());
    assert!(!ok_rec.owner_escalation_required);
    assert_eq!(ledger.transition_count(), 1);

    // Case 2: Prior valid readiness superseded by FullLicenseRequiredBeforeStart -> payment stays Held.
    let mut prior = ServiceTermLedger::new();
    let (_, preg) = prior.register_order_line(line_b()?)?;
    let pkey = preg.transition_key;
    let (r_out, r_rec) = prior.record_readiness(&pkey, ready.clone(), "evt-r1", None)?;
    assert_eq!(r_out, TransitionOutcome::Updated);
    assert!(r_rec.readiness_evidence.is_some());

    let (rh_out, rh_rec) = prior.record_readiness(&pkey, full_lic, "evt-r-hold", None)?;
    assert_eq!(rh_out, TransitionOutcome::Held);
    assert!(rh_rec.readiness_evidence.is_none());
    assert!(rh_rec.owner_escalation_required);
    assert_eq!(
        rh_rec.wait_reasons,
        vec![WaitReason::FullLicenseRequiredBeforeStart]
    );

    let (pp_out, pp_rec) =
        prior.record_payment_distribution(&pkey, &full, "evt-p-after-hold", pay_at, None)?;
    assert_eq!(pp_out, TransitionOutcome::Held);
    assert_eq!(pp_rec.status, ServiceTermStatus::Waiting);
    assert_eq!(
        pp_rec.wait_reasons,
        vec![WaitReason::FullLicenseRequiredBeforeStart]
    );
    assert!(pp_rec.owner_escalation_required);
    assert!(pp_rec.service_period.is_none());
    assert!(pp_rec.frozen_amount.is_none());
    assert_eq!(prior.transition_count(), 1);

    // Re-delivering valid readiness after owner resolution clears the hold and starts.
    let (res_out, res_rec) = prior.record_readiness(&pkey, ready, "evt-r-resolved", None)?;
    assert_eq!(res_out, TransitionOutcome::Updated);
    assert_eq!(res_rec.status, ServiceTermStatus::Started);
    assert!(!res_rec.owner_escalation_required);
    Ok(())
}

/// Start line B, ask to move its term, then take the decision back for reconciliation.
fn retracted() -> Result<
    (
        ServiceTermLedger,
        String,
        billium_schedule::TermShiftAdjustmentRequest,
    ),
    Box<dyn Error>,
> {
    let mut ledger = ServiceTermLedger::new();
    let key = ledger.register_order_line(line_b()?)?.1.transition_key;
    let paid = distribution_q8(12_000, 19_500, true, false)?;
    let pay_at = "2027-02-01T20:00:00Z".parse()?;
    ledger.record_payment_distribution(&key, &paid, "evt-pay", pay_at, None)?;
    let (_, started) = ledger.record_readiness(&key, valid_probe_b("rcpt-1")?, "evt-1", None)?;
    assert_eq!(started.status, ServiceTermStatus::Started);
    let shift =
        ledger.request_term_shift_adjustment(&key, "2027-02-05T21:00:00Z".parse()?, "refund")?;
    ledger.retract_term_decision(&key, "refund in review", "2027-02-03T10:00:00Z".parse()?)?;
    Ok((ledger, key, shift))
}

#[test]
fn readiness_cannot_lift_the_reconciliation_hold_of_a_retracted_term() -> Result<(), Box<dyn Error>>
{
    let (mut ledger, key, shift) = retracted()?;
    let mut broken = valid_probe_b("rcpt-2")?;
    broken
        .probe
        .as_mut()
        .ok_or("missing probe")?
        .login_probe_passed = false;
    for (evidence, event) in [(broken, "evt-2"), (valid_probe_b("rcpt-3")?, "evt-3")] {
        let (outcome, record) = ledger.record_readiness(&key, evidence, event, None)?;
        assert_eq!(outcome, TransitionOutcome::Held, "{event}");
        assert_eq!(record.status, ServiceTermStatus::Waiting, "{event}");
        assert_eq!(
            record.wait_reasons,
            vec![WaitReason::PaymentReconciliationHold],
            "{event}"
        );
        assert!(record.owner_escalation_required, "{event}");
    }
    // The approved decision is still the way out.
    let (_, moved) = ledger.apply_approved_term_shift(&shift, "approval-1")?;
    assert_eq!(moved.status, ServiceTermStatus::Started);
    Ok(())
}

#[test]
fn approved_shift_cannot_start_a_term_whose_payment_was_withdrawn() -> Result<(), Box<dyn Error>> {
    let (mut ledger, key, shift) = retracted()?;
    let held = distribution_q8(12_000, 19_500, true, true)?;
    let at = "2027-02-04T10:00:00Z".parse()?;
    let (_, record) = ledger.record_payment_distribution(&key, &held, "evt-held", at, None)?;
    assert!(record.payment_basis.is_none());
    let refused = ledger
        .apply_approved_term_shift(&shift, "approval-1")
        .err()
        .ok_or("the shift started an unpaid term")?;
    assert_eq!(refused.code, "adjustment_basis_mismatch");
    assert_eq!(
        ledger.get(&key).map(|r| r.status),
        Some(ServiceTermStatus::Waiting)
    );
    Ok(())
}
