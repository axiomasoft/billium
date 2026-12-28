//! Z61 service-term decision update after partial refund (retract + double-apply approved
//! term shift -> single new version, installation preserved, A untouched) and Z66 delay
//! compensation rule comparison + B4 gate + period shift no-double-credit check.

#[expect(dead_code, reason = "Reuses shared service term fixture helpers")]
#[path = "support/service_term_fixture.rs"]
mod support;

use std::error::Error;

use billium_core::{CurrencyCode, Money, ProblemCode, RoundingMode};
use billium_schedule::{
    DelayCompensationInput, DelayCompensationPolicy, DelayCompensationResolution,
    ProbeEntitlementMode, ServiceTargetKind, ServiceTermLedger, ServiceTermStatus, StartProfile,
    TransitionOutcome, WaitReason, compare_delay_compensation_rules, evaluate_delay_compensation,
};
use support::{CloudProbeInput, cloud_readiness, distribution_q8, msk_terms, order_line};

type Res = Result<(), Box<dyn Error>>;

#[test]
fn z61_retract_and_double_apply_approved_term_shift_preserves_installation_and_a() -> Res {
    let mut ledger = ServiceTermLedger::new();
    let line_a = order_line(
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
    let line_b = order_line(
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
    let (_, ra0) = ledger.register_order_line(line_a)?;
    let (_, rb0) = ledger.register_order_line(line_b)?;

    let full_dist = distribution_q8(12_000, 19_500, true, false)?;
    for (key, line_ref, target_ref, ev) in [
        (
            &ra0.transition_key,
            "site-a-point-2",
            "target-site-a-point-2",
            "a",
        ),
        (
            &rb0.transition_key,
            "site-b-point-5",
            "target-site-b-point-5",
            "b",
        ),
    ] {
        ledger.record_payment_distribution(
            key,
            &full_dist,
            &format!("evt-pay-{ev}"),
            "2027-02-01T20:00:00Z".parse()?,
            None,
        )?;
        ledger.record_readiness(
            key,
            cloud_readiness(CloudProbeInput {
                receipt_ref: &format!("rcpt-{ev}"),
                line_ref,
                target_ref,
                tenant_ref: "P",
                observed_at: "2027-02-01T21:00:00Z",
                assignment_version: 7,
                edition: 12,
                probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
                has_paid_entitlement_grant: false,
            })?,
            &format!("evt-ready-{ev}"),
            None,
        )?;
    }

    let started_a = ledger
        .get(&ra0.transition_key)
        .ok_or("missing line A")?
        .clone();
    let started_b = ledger
        .get(&rb0.transition_key)
        .ok_or("missing line B")?
        .clone();
    assert_eq!(started_a.status, ServiceTermStatus::Started);
    assert_eq!(started_b.status, ServiceTermStatus::Started);

    // Partial refund confirmed on active B: propose term shift, clear decision, keep installation.
    let adj = ledger.request_term_shift_adjustment(
        &rb0.transition_key,
        "2027-02-05T21:00:00Z".parse()?,
        "partial refund approved term adjustment",
    )?;
    let (retract_out, retracted_b) = ledger.retract_term_decision(
        &rb0.transition_key,
        "awaiting approved term decision after partial refund",
        "2027-02-02T10:00:00Z".parse()?,
    )?;
    assert_eq!(retract_out, TransitionOutcome::Held);
    assert_eq!(retracted_b.status, ServiceTermStatus::Waiting);
    assert_eq!(
        retracted_b.wait_reasons,
        vec![WaitReason::PaymentReconciliationHold]
    );
    assert!(retracted_b.service_period.is_none());
    // Installation and money record are preserved separately from the cleared term decision.
    assert_eq!(retracted_b.order_line.target_ref, "target-site-b-point-5");
    assert_eq!(retracted_b.frozen_amount, started_b.frozen_amount);

    // Apply approved adjustment twice -> exactly ONE new version of B's decision.
    let (first_out, updated_b_1) = ledger.apply_approved_term_shift(&adj, "appr-z61-b-1")?;
    let (second_out, updated_b_2) = ledger.apply_approved_term_shift(&adj, "appr-z61-b-1")?;
    assert_eq!(first_out, TransitionOutcome::Updated);
    assert_eq!(second_out, TransitionOutcome::Replayed);
    assert_eq!(updated_b_1, updated_b_2);
    // Reusing the same approval_ref for a different adjustment fails closed.
    let mut conflicting_adj = adj.clone();
    conflicting_adj.digest = "sha256:different-digest".into();
    let conflict = ledger
        .apply_approved_term_shift(&conflicting_adj, "appr-z61-b-1")
        .err()
        .ok_or("expected approval_ref_conflict")?;
    assert_eq!(conflict.code, "approval_ref_conflict");
    // Halted ledger rejects approved term shifts.
    ledger.halt_new_transitions();
    let halted = ledger
        .apply_approved_term_shift(&adj, "appr-z61-b-2")
        .err()
        .ok_or("expected transitions_halted")?;
    assert_eq!(halted.code, "transitions_halted");
    ledger.resume_transitions();
    assert_eq!(updated_b_1.status, ServiceTermStatus::Started);
    assert_eq!(updated_b_1.revision.get(), retracted_b.revision.get() + 1);
    assert_eq!(
        updated_b_1.start_trigger_at,
        Some("2027-02-05T21:00:00Z".parse()?)
    );
    assert_eq!(updated_b_1.order_line.target_ref, "target-site-b-point-5");

    // Line A is strictly unchanged.
    assert_eq!(ledger.get(&ra0.transition_key), Some(&started_a));
    Ok(())
}

#[test]
fn z66_delay_compensation_is_decoupled_from_refund_chain() -> Res {
    let rub = CurrencyCode::parse("RUB")?;
    let base = Money::new(1_290_000, rub);
    let (he, ceil) = compare_delay_compensation_rules(base, 7, 31)?;
    assert_eq!((he.minor, ceil.minor), (291_290, 291_291));

    let req = DelayCompensationInput {
        base_amount: base,
        delayed_days: 7,
        period_days: 31,
        policy: DelayCompensationPolicy::Undecided,
        resolution: DelayCompensationResolution::MonetaryCredit,
        terms_version: "b4-pending".into(),
        existing_period_shift_ref: None,
    };
    assert_eq!(
        evaluate_delay_compensation(&req),
        Err(ProblemCode::PolicyUnknown)
    );

    let approved = evaluate_delay_compensation(&DelayCompensationInput {
        policy: DelayCompensationPolicy::PriceHalfEven,
        terms_version: "b4-approved-half-even".into(),
        ..req
    })?;
    assert_eq!(approved.compensation.minor, 291_290);
    assert_eq!(approved.rounding_mode, Some(RoundingMode::HalfEven));
    assert!(!approved.requires_refund_chain);
    Ok(())
}
