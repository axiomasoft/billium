//! Deterministic tests for per-line service term start/end transitions (E33a / Z35).

#[path = "support/service_term_fixture.rs"]
#[expect(dead_code, reason = "shared test helper module")]
mod fixture;

use std::error::Error;

use billium_core::WireMoney;
use billium_platform::JsonObject;
use billium_schedule::{
    ProbeEntitlementMode, ReadinessEvidence, ServiceTargetKind, ServiceTermLedger,
    ServiceTermRecord, ServiceTermStatus, StartProfile, TransitionOutcome, WaitReason,
};
use fixture::{CloudProbeInput, cloud_readiness, distribution_q8, msk_terms, order_line, rub};

#[test]
fn separate_target_start_delays_b_until_its_own_readiness_and_replays_idempotently()
-> Result<(), Box<dyn Error>> {
    let mut ledger = ServiceTermLedger::new();
    let terms_a = msk_terms(
        "site-a-point-2",
        "off_airesto_p_v1",
        1,
        "2027-02-01T00:00:00",
    )?;
    let terms_b = msk_terms(
        "site-b-point-5",
        "off_airesto_p_v1",
        1,
        "2027-02-01T00:00:00",
    )?;
    let line_a = order_line(
        "site-a-point-2",
        "obl-a",
        "target-site-a-point-2",
        12_000,
        ServiceTargetKind::CloudSite,
        StartProfile::SeparatePerTarget,
        terms_a,
    )?;
    let line_b = order_line(
        "site-b-point-5",
        "obl-b",
        "target-site-b-point-5",
        19_500,
        ServiceTargetKind::CloudSite,
        StartProfile::SeparatePerTarget,
        terms_b,
    )?;
    let (out_a, rec_a) = ledger.register_order_line(line_a)?;
    let (out_b, rec_b) = ledger.register_order_line(line_b)?;
    assert_eq!(
        (out_a, out_b),
        (TransitionOutcome::Updated, TransitionOutcome::Updated)
    );
    assert_eq!(rec_a.wait_reasons, vec![WaitReason::AwaitingBothBases]);
    assert_eq!(rec_b.wait_reasons, vec![WaitReason::AwaitingBothBases]);
    let (key_a, key_b) = (rec_a.transition_key.clone(), rec_b.transition_key.clone());

    // Partial settlement (Z54): 12000 allocated to A, 19500 still awaiting B.
    let partial = distribution_q8(12_000, 0, true, false)?;
    let pay_at = "2027-02-01T20:00:00Z".parse()?;
    let (pa_out, pa_rec) =
        ledger.record_payment_distribution(&key_a, &partial, "evt-pay-partial-a", pay_at, None)?;
    assert_eq!(pa_out, TransitionOutcome::Updated);
    assert_eq!(
        pa_rec.wait_reasons,
        vec![WaitReason::AwaitingReadinessReceipt]
    );
    assert!(pa_rec.readiness_receipt_requested);
    let (pb_out, pb_rec) =
        ledger.record_payment_distribution(&key_b, &partial, "evt-pay-partial-b", pay_at, None)?;
    assert_eq!(pb_out, TransitionOutcome::Held);
    assert_eq!(pb_rec.wait_reasons, vec![WaitReason::AwaitingPaymentBasis]);
    assert!(pb_rec.service_period.is_none());

    // Full 31500 confirmed and delivered with new event IDs.
    let full = distribution_q8(12_000, 19_500, true, false)?;
    let (pa2_out, pa2_rec) =
        ledger.record_payment_distribution(&key_a, &full, "evt-pay-full-a-1", pay_at, None)?;
    assert_eq!(pa2_out, TransitionOutcome::Updated);
    assert_eq!(
        pa2_rec.wait_reasons,
        vec![WaitReason::AwaitingReadinessReceipt]
    );
    let (pa_replay, pa_replay_rec) =
        ledger.record_payment_distribution(&key_a, &full, "evt-pay-full-a-2", pay_at, None)?;
    assert_eq!(pa_replay, TransitionOutcome::Replayed);
    assert_eq!(pa_replay_rec.digest, pa2_rec.digest);
    assert_eq!(pa_replay_rec.revision, pa2_rec.revision);
    assert_eq!(
        ledger.seen_events(&key_a).len(),
        3,
        "audit tracks redelivered event IDs without changing record digest"
    );

    let (pb2_out, pb2_rec) =
        ledger.record_payment_distribution(&key_b, &full, "evt-pay-full-b-1", pay_at, None)?;
    assert_eq!(pb2_out, TransitionOutcome::Updated);
    assert_eq!(
        pb2_rec.wait_reasons,
        vec![WaitReason::AwaitingReadinessReceipt]
    );

    // A becomes ready at t0; B must NOT start with A.
    let ready_a = cloud_readiness(CloudProbeInput {
        receipt_ref: "rcpt-a-1",
        line_ref: "site-a-point-2",
        target_ref: "target-site-a-point-2",
        tenant_ref: "P",
        observed_at: "2027-02-01T21:00:00Z",
        assignment_version: 7,
        edition: 12,
        probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
        has_paid_entitlement_grant: false,
    })?;
    let (ra_out, started_a) = ledger.record_readiness(&key_a, ready_a, "evt-ready-a-1", None)?;
    assert_eq!(ra_out, TransitionOutcome::Updated);
    assert_eq!(started_a.status, ServiceTermStatus::Started);
    assert_eq!(
        started_a.frozen_amount,
        Some(WireMoney::new(12_000, rub()?))
    );
    let period_a = started_a
        .service_period
        .as_ref()
        .ok_or("missing A period")?;
    assert_eq!(
        period_a.service_period.start.to_string(),
        "2027-02-01T21:00:00Z"
    );
    assert_eq!(
        period_a.service_period.end.to_string(),
        "2027-03-01T21:00:00Z"
    );
    assert!(
        ledger
            .get(&key_b)
            .ok_or("missing B")?
            .service_period
            .is_none()
    );

    // B receives edition 11 first -> held with obstacle, readiness requested.
    let probe_b_11 = cloud_readiness(CloudProbeInput {
        receipt_ref: "rcpt-b-11",
        line_ref: "site-b-point-5",
        target_ref: "target-site-b-point-5",
        tenant_ref: "P",
        observed_at: "2027-02-02T20:00:00Z",
        assignment_version: 7,
        edition: 11,
        probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
        has_paid_entitlement_grant: false,
    })?;
    let count_before_hold = ledger.transition_count();
    let (rb_11_out, rb_11) = ledger.record_readiness(&key_b, probe_b_11, "evt-ready-b-11", None)?;
    assert_eq!(rb_11_out, TransitionOutcome::Held);
    assert_eq!(rb_11.status, ServiceTermStatus::Waiting);
    assert_eq!(rb_11.wait_reasons, vec![WaitReason::EditionMismatch]);
    assert!(rb_11.readiness_receipt_requested);
    assert_eq!(ledger.transition_count(), count_before_hold);

    // B receives edition 12 twice (24h after A) with different delivery event IDs.
    let probe_b_12 = cloud_readiness(CloudProbeInput {
        receipt_ref: "rcpt-b-12",
        line_ref: "site-b-point-5",
        target_ref: "target-site-b-point-5",
        tenant_ref: "P",
        observed_at: "2027-02-02T21:00:00Z",
        assignment_version: 7,
        edition: 12,
        probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
        has_paid_entitlement_grant: false,
    })?;
    let (rb_out, started_b) =
        ledger.record_readiness(&key_b, probe_b_12.clone(), "evt-ready-b-12-1", None)?;
    assert_eq!(rb_out, TransitionOutcome::Updated);
    assert_eq!(started_b.status, ServiceTermStatus::Started);
    assert_eq!(
        started_b.frozen_amount,
        Some(WireMoney::new(19_500, rub()?))
    );
    let period_b = started_b
        .service_period
        .as_ref()
        .ok_or("missing B period")?;
    assert_eq!(
        period_b.service_period.start.to_string(),
        "2027-02-02T21:00:00Z"
    );
    assert_eq!(
        period_b.service_period.end.to_string(),
        "2027-03-02T21:00:00Z"
    );
    assert_ne!(period_a.service_period.start, period_b.service_period.start);
    assert_ne!(period_a.service_period.end, period_b.service_period.end);

    let count_after_b = ledger.transition_count();
    let (rb_rep, replayed_b) =
        ledger.record_readiness(&key_b, probe_b_12, "evt-ready-b-12-2", None)?;
    assert_eq!(rb_rep, TransitionOutcome::Replayed);
    assert_eq!(replayed_b, started_b);
    let (pb_rep, replayed_pay_b) =
        ledger.record_payment_distribution(&key_b, &full, "evt-pay-full-b-2", pay_at, None)?;
    assert_eq!(pb_rep, TransitionOutcome::Replayed);
    assert_eq!(replayed_pay_b, started_b);
    assert_eq!(ledger.transition_count(), count_after_b);
    assert_eq!(ledger.get(&key_a), Some(&started_a));

    // Point 3 and tenant F have no service and are rejected on readiness.
    let wrong_target = cloud_readiness(CloudProbeInput {
        receipt_ref: "rcpt-3",
        line_ref: "site-b-point-5",
        target_ref: "target-point-3",
        tenant_ref: "P",
        observed_at: "2027-02-02T21:00:00Z",
        assignment_version: 7,
        edition: 12,
        probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
        has_paid_entitlement_grant: false,
    })?;
    assert_eq!(
        ledger
            .record_readiness(&key_b, wrong_target, "evt-wrong-3", None)
            .err()
            .map(|e| e.code),
        Some("target_mismatch")
    );
    let wrong_tenant = cloud_readiness(CloudProbeInput {
        receipt_ref: "rcpt-f",
        line_ref: "site-b-point-5",
        target_ref: "target-site-b-point-5",
        tenant_ref: "F",
        observed_at: "2027-02-02T21:00:00Z",
        assignment_version: 7,
        edition: 12,
        probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
        has_paid_entitlement_grant: false,
    })?;
    assert_eq!(
        ledger
            .record_readiness(&key_b, wrong_tenant, "evt-wrong-f", None)
            .err()
            .map(|e| e.code),
        Some("tenant_mismatch")
    );

    // Changing readiness time after Started requires a separate adjustment without shifting dates.
    let shifted_ready = cloud_readiness(CloudProbeInput {
        receipt_ref: "rcpt-b-shifted",
        line_ref: "site-b-point-5",
        target_ref: "target-site-b-point-5",
        tenant_ref: "P",
        observed_at: "2027-02-03T21:00:00Z",
        assignment_version: 7,
        edition: 12,
        probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
        has_paid_entitlement_grant: false,
    })?;
    assert_eq!(
        ledger
            .record_readiness(&key_b, shifted_ready, "evt-shifted-b", None)
            .err()
            .map(|e| e.code),
        Some("term_shift_requires_adjustment")
    );
    assert_eq!(ledger.get(&key_b), Some(&started_b));

    // Wire round-trip preserves exact decimal strings for 64-bit version/edition.
    let canonical = JsonObject::encode(&started_b)?.canonical()?;
    assert!(canonical.contains("\"expectedAssignmentVersion\":\"7\""));
    assert!(canonical.contains("\"expectedEdition\":\"12\""));
    assert_eq!(
        JsonObject::encode(&started_b)?.decode::<ServiceTermRecord>()?,
        started_b
    );
    Ok(())
}

#[test]
fn both_orders_missing_bases_full_invoice_policy_and_local_activation() -> Result<(), Box<dyn Error>>
{
    let terms = msk_terms(
        "site-a-point-2",
        "off_airesto_p_v1",
        1,
        "2027-02-01T00:00:00",
    )?;
    let line = order_line(
        "site-a-point-2",
        "obl-a",
        "target-site-a-point-2",
        12_000,
        ServiceTargetKind::CloudSite,
        StartProfile::SeparatePerTarget,
        terms.clone(),
    )?;
    let full = distribution_q8(12_000, 19_500, true, false)?;
    let pay_at = "2027-02-01T20:00:00Z".parse()?;
    let ready = cloud_readiness(CloudProbeInput {
        receipt_ref: "rcpt-order",
        line_ref: "site-a-point-2",
        target_ref: "target-site-a-point-2",
        tenant_ref: "P",
        observed_at: "2027-02-01T21:00:00Z",
        assignment_version: 7,
        edition: 12,
        probe_mode: ProbeEntitlementMode::WithoutPaidEntitlement,
        has_paid_entitlement_grant: false,
    })?;

    let mut pay_first = ServiceTermLedger::new();
    let (_, first) = pay_first.register_order_line(line.clone())?;
    let (_, first_wait) = pay_first.record_payment_distribution(
        &first.transition_key,
        &full,
        "evt-p1",
        pay_at,
        None,
    )?;
    assert_eq!(
        first_wait.wait_reasons,
        vec![WaitReason::AwaitingReadinessReceipt]
    );
    let (_, first_done) =
        pay_first.record_readiness(&first.transition_key, ready.clone(), "evt-rd-1", None)?;

    let mut ready_first = ServiceTermLedger::new();
    let (_, second) = ready_first.register_order_line(line.clone())?;
    let (_, second_wait) =
        ready_first.record_readiness(&second.transition_key, ready, "evt-rd-2", None)?;
    assert_eq!(
        second_wait.wait_reasons,
        vec![WaitReason::AwaitingPaymentBasis]
    );
    let (_, second_done) = ready_first.record_payment_distribution(
        &second.transition_key,
        &full,
        "evt-p2",
        pay_at,
        None,
    )?;

    assert_eq!(first_done.status, ServiceTermStatus::Started);
    assert_eq!(first_done.service_period, second_done.service_period);
    assert_eq!(first_done.start_trigger_at, second_done.start_trigger_at);
    assert_eq!(first_done.frozen_amount, second_done.frozen_amount);
    assert_eq!(first_done.digest, second_done.digest);

    // RequireFullInvoice holds A when B is still unpaid.
    let mut full_inv = ServiceTermLedger::new();
    let (_, strict_rec) = full_inv.register_order_line(line)?;
    let partial_strict = distribution_q8(12_000, 0, false, false)?;
    let (out, rec) = full_inv.record_payment_distribution(
        &strict_rec.transition_key,
        &partial_strict,
        "evt-ps",
        pay_at,
        None,
    )?;
    assert_eq!(out, TransitionOutcome::Held);
    assert_eq!(
        rec.wait_reasons,
        vec![WaitReason::AwaitingFullInvoicePayment]
    );

    // Local activation target starts only on explicit activation receipt.
    let local_line = order_line(
        "site-a-point-2",
        "obl-a",
        "target-local-kiosk-1",
        12_000,
        ServiceTargetKind::LocalActivation,
        StartProfile::SeparatePerTarget,
        terms,
    )?;
    let mut local_ledger = ServiceTermLedger::new();
    let (_, local_rec) = local_ledger.register_order_line(local_line)?;
    local_ledger.record_payment_distribution(
        &local_rec.transition_key,
        &full,
        "evt-lp",
        pay_at,
        None,
    )?;
    let missing_act = ReadinessEvidence {
        receipt_ref: "rcpt-local-0".into(),
        order_ref: "k8".into(),
        line_ref: "site-a-point-2".into(),
        target_ref: "target-local-kiosk-1".into(),
        tenant_ref: "P".into(),
        target_kind: ServiceTargetKind::LocalActivation,
        observed_at: "2027-02-01T21:00:00Z".parse()?,
        probe: None,
        activation_receipt_ref: None,
    };
    let (lm_out, lm_rec) = local_ledger.record_readiness(
        &local_rec.transition_key,
        missing_act.clone(),
        "evt-la-0",
        None,
    )?;
    assert_eq!(lm_out, TransitionOutcome::Held);
    assert_eq!(lm_rec.wait_reasons, vec![WaitReason::ReadinessProbeMissing]);
    let ok_act = ReadinessEvidence {
        activation_receipt_ref: Some("act-kiosk-1-confirmed".into()),
        ..missing_act
    };
    let (lo_out, lo_rec) =
        local_ledger.record_readiness(&local_rec.transition_key, ok_act, "evt-la-1", None)?;
    assert_eq!(lo_out, TransitionOutcome::Updated);
    assert_eq!(lo_rec.status, ServiceTermStatus::Started);
    Ok(())
}
