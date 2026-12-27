//! Guard, proration (Z34 / E32), boundary transition, and rollback tests for service term transitions.

#[path = "support/service_term_fixture.rs"]
mod fixture;

use std::error::Error;

use billium_core::{ProblemCode, WireMoney};
use billium_schedule::{
    AddonLineInput, AddonLineKind, AddonRefusalReason, ProbeEntitlementMode, ProrationContext,
    ServiceTargetKind, ServiceTermLedger, ServiceTermStatus, StartProfile, TransitionOutcome,
    WaitReason, quote,
};
use fixture::{
    CloudProbeInput, cloud_readiness, distribution_q8, distribution_single_line, msk_terms,
    order_line, rub,
};

#[test]
fn cloud_probe_requiring_full_license_or_pregrant_holds_and_escalates() -> Result<(), Box<dyn Error>>
{
    let mut ledger = ServiceTermLedger::new();
    let terms = msk_terms(
        "site-b-point-5",
        "off_airesto_p_v1",
        1,
        "2027-02-01T00:00:00",
    )?;
    let line_b = order_line(
        "site-b-point-5",
        "obl-b",
        "target-site-b-point-5",
        19_500,
        ServiceTargetKind::CloudSite,
        StartProfile::SeparatePerTarget,
        terms,
    )?;
    let (_, rec) = ledger.register_order_line(line_b)?;
    let full = distribution_q8(12_000, 19_500, true, false)?;
    ledger.record_payment_distribution(
        &rec.transition_key,
        &full,
        "evt-p",
        "2027-02-01T20:00:00Z".parse()?,
        None,
    )?;

    let full_lic = cloud_readiness(CloudProbeInput {
        receipt_ref: "rcpt-full-lic",
        line_ref: "site-b-point-5",
        target_ref: "target-site-b-point-5",
        tenant_ref: "P",
        observed_at: "2027-02-02T21:00:00Z",
        assignment_version: 7,
        edition: 12,
        probe_mode: ProbeEntitlementMode::RequiresFullLicense,
        has_paid_entitlement_grant: false,
    })?;
    let (out, held) = ledger.record_readiness(&rec.transition_key, full_lic, "evt-fl", None)?;
    assert_eq!(out, TransitionOutcome::Held);
    assert_eq!(held.status, ServiceTermStatus::Waiting);
    assert_eq!(
        held.wait_reasons,
        vec![WaitReason::FullLicenseRequiredBeforeStart]
    );
    assert!(held.owner_escalation_required);
    assert!(held.readiness_receipt_requested);
    assert!(held.service_period.is_none());

    let pregrant = cloud_readiness(CloudProbeInput {
        receipt_ref: "rcpt-pregrant",
        line_ref: "site-b-point-5",
        target_ref: "target-site-b-point-5",
        tenant_ref: "P",
        observed_at: "2027-02-02T21:00:00Z",
        assignment_version: 7,
        edition: 12,
        probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
        has_paid_entitlement_grant: true,
    })?;
    let (pg_out, pg_held) =
        ledger.record_readiness(&rec.transition_key, pregrant, "evt-pg", None)?;
    assert_eq!(pg_out, TransitionOutcome::Held);
    assert_eq!(
        pg_held.wait_reasons,
        vec![WaitReason::PaidEntitlementPreGranted]
    );
    assert!(pg_held.owner_escalation_required);

    let wrong_assign = cloud_readiness(CloudProbeInput {
        receipt_ref: "rcpt-assign-8",
        line_ref: "site-b-point-5",
        target_ref: "target-site-b-point-5",
        tenant_ref: "P",
        observed_at: "2027-02-02T21:00:00Z",
        assignment_version: 8,
        edition: 12,
        probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
        has_paid_entitlement_grant: false,
    })?;
    let (wa_out, wa_held) =
        ledger.record_readiness(&rec.transition_key, wrong_assign, "evt-wa", None)?;
    assert_eq!(wa_out, TransitionOutcome::Held);
    assert_eq!(
        wa_held.wait_reasons,
        vec![WaitReason::AssignmentVersionMismatch]
    );
    Ok(())
}

#[test]
fn rejects_unsupported_version_tampered_digest_amount_mismatch_and_holds()
-> Result<(), Box<dyn Error>> {
    let mut ledger = ServiceTermLedger::new();
    let terms = msk_terms(
        "site-b-point-5",
        "off_airesto_p_v1",
        1,
        "2027-02-01T00:00:00",
    )?;
    let line_b = order_line(
        "site-b-point-5",
        "obl-b",
        "target-site-b-point-5",
        19_500,
        ServiceTargetKind::CloudSite,
        StartProfile::SeparatePerTarget,
        terms.clone(),
    )?;
    let (_, rec) = ledger.register_order_line(line_b)?;
    let key = rec.transition_key;
    let pay_at = "2027-02-01T20:00:00Z".parse()?;

    let mut bad_ver = distribution_q8(12_000, 19_500, true, false)?;
    bad_ver.contract_version = "v2".into();
    let err = ledger
        .record_payment_distribution(&key, &bad_ver, "evt-v2", pay_at, None)
        .err()
        .ok_or("expected SchemaUnsupported")?;
    assert_eq!(err.problem, ProblemCode::SchemaUnsupported);
    assert_eq!(err.code, "distribution_version_unsupported");

    let mut bad_digest = distribution_q8(12_000, 19_500, true, false)?;
    bad_digest.digest = format!("sha256:{}", "f".repeat(64));
    let err = ledger
        .record_payment_distribution(&key, &bad_digest, "evt-dg", pay_at, None)
        .err()
        .ok_or("expected digest mismatch")?;
    assert_eq!(err.code, "distribution_digest_mismatch");

    let wrong_amt = distribution_single_line("obl-b", "site-b-point-5", 31_500, 31_500)?;
    let err = ledger
        .record_payment_distribution(&key, &wrong_amt, "evt-amt", pay_at, None)
        .err()
        .ok_or("expected amount mismatch")?;
    assert_eq!(err.problem, ProblemCode::IdempotencyConflict);
    assert_eq!(err.code, "amount_mismatch");

    let wrong_line = distribution_single_line("obl-b", "site-other-point-3", 19_500, 19_500)?;
    let err = ledger
        .record_payment_distribution(&key, &wrong_line, "evt-line", pay_at, None)
        .err()
        .ok_or("expected target mismatch")?;
    assert_eq!(err.code, "target_mismatch");

    let held_dist = distribution_q8(12_000, 19_500, true, true)?;
    let (h_out, h_rec) =
        ledger.record_payment_distribution(&key, &held_dist, "evt-held", pay_at, None)?;
    assert_eq!(h_out, TransitionOutcome::Held);
    assert_eq!(
        h_rec.wait_reasons,
        vec![WaitReason::PaymentReconciliationHold]
    );
    assert!(h_rec.service_period.is_none());

    // Wrong expected amount on a duplicate registration conflicts without mutating.
    let mut bad_reg = order_line(
        "site-b-point-5",
        "obl-b",
        "target-site-b-point-5",
        19_501,
        ServiceTargetKind::CloudSite,
        StartProfile::SeparatePerTarget,
        terms,
    )?;
    bad_reg.expected_amount = WireMoney::new(19_501, rub()?);
    assert_eq!(
        ledger.register_order_line(bad_reg).err().map(|e| e.code),
        Some("order_line_conflict")
    );
    Ok(())
}

#[test]
fn aligned_prorated_start_applies_e32_and_defers_at_boundary_and_rolls_back()
-> Result<(), Box<dyn Error>> {
    let cur = rub()?;
    let v1 = msk_terms(
        "comp-seat-addon",
        "off_airesto_p_v1",
        1,
        "2027-02-01T00:00:00",
    )?;
    let v2 = msk_terms(
        "comp-seat-addon",
        "off_airesto_p_v2",
        2,
        "2027-02-01T00:00:00",
    )?;
    let addon_lines = vec![
        AddonLineInput {
            line_ref: "comp-seat-addon".into(),
            kind: AddonLineKind::RecurringAddon,
            base_amount: WireMoney::new(31_000, cur),
            quantity: 1,
            tax_regime: "VAT_EXEMPT_RU_SOFTWARE_ART149_2_26".into(),
            tax_exemption_basis: None,
        },
        AddonLineInput {
            line_ref: "storage-usage".into(),
            kind: AddonLineKind::UsageMetered,
            base_amount: WireMoney::new(700, cur),
            quantity: 1,
            tax_regime: "VAT_STANDARD_22".into(),
            tax_exemption_basis: None,
        },
    ];

    for (ordinal, ready_at, expected_num, expected_den, expected_total) in [
        (0, "2027-02-18T22:30:00Z", 10, 28, 11_771),
        (1, "2027-03-21T22:30:00Z", 10, 31, 10_700),
    ] {
        let mut ledger = ServiceTermLedger::new();
        let active = quote(&v1, ordinal)?;
        let mut line = order_line(
            "comp-seat-addon",
            "obl-addon",
            "target-addon-1",
            expected_total,
            ServiceTargetKind::CloudSite,
            StartProfile::AlignedPeriodProrated,
            v1.clone(),
        )?;
        line.period_ref = format!("per-ord-{ordinal}");
        let (_, reg) = ledger.register_order_line(line)?;
        let dist = distribution_single_line(
            "obl-addon",
            "comp-seat-addon",
            expected_total,
            expected_total,
        )?;
        let ctx = ProrationContext {
            active_period: &active,
            next_terms: Some(&v2),
            addon_lines: &addon_lines,
        };
        ledger.record_payment_distribution(
            &reg.transition_key,
            &dist,
            "evt-pay",
            ready_at.parse()?,
            Some(&ctx),
        )?;
        let ready = cloud_readiness(CloudProbeInput {
            receipt_ref: "rcpt-addon",
            line_ref: "comp-seat-addon",
            target_ref: "target-addon-1",
            tenant_ref: "P",
            observed_at: ready_at,
            assignment_version: 7,
            edition: 12,
            probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
            has_paid_entitlement_grant: false,
        })?;
        let (out, started) =
            ledger.record_readiness(&reg.transition_key, ready, "evt-ready", Some(&ctx))?;
        assert_eq!(out, TransitionOutcome::Updated);
        assert_eq!(started.status, ServiceTermStatus::Started);
        let pq = started
            .service_period
            .as_ref()
            .and_then(|p| p.proration_quote.as_ref())
            .ok_or("missing E32 proration quote")?;
        assert_eq!(
            (pq.remaining_days, pq.total_days),
            (expected_num, expected_den)
        );
        assert_eq!(pq.lines[1].amount, WireMoney::new(700, cur));
        assert_eq!(
            started.frozen_amount,
            Some(WireMoney::new(expected_total, cur))
        );
    }

    // Payment differing from E32 prorated total stops calculation without starting.
    let mut bad_prorated_ledger = ServiceTermLedger::new();
    let feb_check = quote(&v1, 0)?;
    let bad_prorated_line = order_line(
        "comp-seat-addon",
        "obl-addon",
        "target-addon-1",
        11_772,
        ServiceTargetKind::CloudSite,
        StartProfile::AlignedPeriodProrated,
        v1.clone(),
    )?;
    let (_, bad_reg) = bad_prorated_ledger.register_order_line(bad_prorated_line)?;
    let bad_dist = distribution_single_line("obl-addon", "comp-seat-addon", 11_772, 11_772)?;
    let bad_ctx = ProrationContext {
        active_period: &feb_check,
        next_terms: Some(&v2),
        addon_lines: &addon_lines,
    };
    bad_prorated_ledger.record_payment_distribution(
        &bad_reg.transition_key,
        &bad_dist,
        "evt-bp-bad",
        "2027-02-18T22:00:00Z".parse()?,
        Some(&bad_ctx),
    )?;
    let bad_ready = cloud_readiness(CloudProbeInput {
        receipt_ref: "rcpt-bad-prorated",
        line_ref: "comp-seat-addon",
        target_ref: "target-addon-1",
        tenant_ref: "P",
        observed_at: "2027-02-18T22:30:00Z",
        assignment_version: 7,
        edition: 12,
        probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
        has_paid_entitlement_grant: false,
    })?;
    assert_eq!(
        bad_prorated_ledger
            .record_readiness(
                &bad_reg.transition_key,
                bad_ready,
                "evt-br-bad",
                Some(&bad_ctx)
            )
            .err()
            .map(|e| e.code),
        Some("amount_mismatch")
    );

    // Exact month boundary: defer old price and re-read next period under v2.
    let mut boundary_ledger = ServiceTermLedger::new();
    let feb = quote(&v1, 0)?;
    let line = order_line(
        "comp-seat-addon",
        "obl-addon",
        "target-addon-1",
        11_771,
        ServiceTargetKind::CloudSite,
        StartProfile::AlignedPeriodProrated,
        v1,
    )?;
    let (_, reg) = boundary_ledger.register_order_line(line)?;
    let dist = distribution_single_line("obl-addon", "comp-seat-addon", 11_771, 11_771)?;
    let ctx = ProrationContext {
        active_period: &feb,
        next_terms: Some(&v2),
        addon_lines: &addon_lines,
    };
    boundary_ledger.record_payment_distribution(
        &reg.transition_key,
        &dist,
        "evt-bp",
        "2027-02-28T20:00:00Z".parse()?,
        Some(&ctx),
    )?;
    let at_end = cloud_readiness(CloudProbeInput {
        receipt_ref: "rcpt-end",
        line_ref: "comp-seat-addon",
        target_ref: "target-addon-1",
        tenant_ref: "P",
        observed_at: "2027-02-28T21:00:00Z",
        assignment_version: 7,
        edition: 12,
        probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
        has_paid_entitlement_grant: false,
    })?;
    let (b_out, b_rec) =
        boundary_ledger.record_readiness(&reg.transition_key, at_end, "evt-bend", Some(&ctx))?;
    assert_eq!(b_out, TransitionOutcome::Held);
    assert_eq!(
        b_rec.wait_reasons,
        vec![WaitReason::BoundaryTransitionRequired]
    );
    let sp = b_rec
        .service_period
        .as_ref()
        .ok_or("missing boundary evidence")?;
    let refusal = sp.proration_refusal.as_ref().ok_or("missing refusal")?;
    assert_eq!(refusal.reason, AddonRefusalReason::OnOrAfterPeriodEnd);
    assert!(refusal.price_acceptance_deferred);
    assert_eq!(sp.boundary_transition_next_period, Some(quote(&v2, 1)?));

    // Rollback: halt stops new transitions; started service remains intact and takes separate adjustment.
    let mut rb = ServiceTermLedger::new();
    let la = order_line(
        "site-a-point-2",
        "obl-a",
        "target-site-a-point-2",
        12_000,
        ServiceTargetKind::CloudSite,
        StartProfile::SeparatePerTarget,
        msk_terms(
            "site-a-point-2",
            "off_airesto_p_v1",
            1,
            "2027-02-01T00:00:00",
        )?,
    )?;
    let (_, ra) = rb.register_order_line(la)?;
    let dist_q8 = distribution_q8(12_000, 19_500, true, false)?;
    rb.record_payment_distribution(
        &ra.transition_key,
        &dist_q8,
        "evt-ra-p",
        "2027-02-01T20:00:00Z".parse()?,
        None,
    )?;
    let (_, started) = rb.record_readiness(
        &ra.transition_key,
        cloud_readiness(CloudProbeInput {
            receipt_ref: "rcpt-ra",
            line_ref: "site-a-point-2",
            target_ref: "target-site-a-point-2",
            tenant_ref: "P",
            observed_at: "2027-02-01T21:00:00Z",
            assignment_version: 7,
            edition: 12,
            probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
            has_paid_entitlement_grant: false,
        })?,
        "evt-ra-r",
        None,
    )?;
    rb.halt_new_transitions();
    assert!(rb.is_halted());
    let new_line = order_line(
        "site-b-point-5",
        "obl-b",
        "target-site-b-point-5",
        19_500,
        ServiceTargetKind::CloudSite,
        StartProfile::SeparatePerTarget,
        msk_terms(
            "site-b-point-5",
            "off_airesto_p_v1",
            1,
            "2027-02-01T00:00:00",
        )?,
    )?;
    assert_eq!(
        rb.register_order_line(new_line).err().map(|e| e.code),
        Some("transitions_halted")
    );
    let summary = rb.reconcile_all();
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0].status, ServiceTermStatus::Started);
    assert_eq!(summary[0].digest, started.digest);
    let adj = rb.request_term_shift_adjustment(
        &ra.transition_key,
        "2027-02-02T21:00:00Z".parse()?,
        "owner-approved delay compensation",
    )?;
    assert_eq!(adj.original_digest, started.digest);
    assert_eq!(rb.get(&ra.transition_key), Some(&started));
    Ok(())
}
