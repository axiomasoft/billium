//! E34a / Z36 tests: prof seat upgrade, deferred downgrade at T, concurrency race, and rollback.

#[path = "support/service_term_fixture.rs"]
#[expect(dead_code, reason = "shared test helper module")]
mod fixture;

use std::error::Error;
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use billium_core::{DecimalId, ProblemCode, UtcTimestamp};
use billium_schedule::{
    ChangeTiming, PeriodQuote, PlanChangeCoordinator, PlanChangeOutcome, PlanChangeRequest,
    PlanChangeStatus, ServiceTargetKind, ServiceTermLedger, ServiceTermRecord, ServiceTermStatus,
    SnapshotVersionAnchor, StartProfile, TARIFFLER_SNAPSHOT_SCHEMA_V1, TariffEdition,
    TariffSelection, quote,
};
use fixture::{distribution_single_line, msk_terms, order_line};

const REV_E6: &str = "trf_rev_01J00000000000000000000006";
const REV_E7: &str = "trf_rev_01J00000000000000000000007";
const REV_E8: &str = "trf_rev_01J00000000000000000000008";

fn prof(seat_pack: u32) -> TariffSelection {
    TariffSelection {
        edition: TariffEdition::Prof,
        seat_pack,
        addons: Vec::new(),
        cloud_or_dev: true,
    }
}

fn snap(
    rev: &str,
    epoch: i64,
    edition: TariffEdition,
    seats: u32,
    valid_from: &str,
    ch: char,
) -> Result<SnapshotVersionAnchor, Box<dyn Error>> {
    Ok(SnapshotVersionAnchor {
        snapshot_rev_ref: rev.into(),
        schema: TARIFFLER_SNAPSHOT_SCHEMA_V1.into(),
        policy_epoch: epoch,
        edition,
        max_concurrent_seats: seats,
        policy_content_sha256: format!(
            "sha256:{}",
            std::iter::repeat_n(ch, 64).collect::<String>()
        ),
        valid_from: valid_from.parse()?,
    })
}

fn shift_seconds(ts: UtcTimestamp, delta: i64) -> Result<UtcTimestamp, Box<dyn Error>> {
    let shifted = ts.inner().checked_add(jiff::Span::new().seconds(delta))?;
    Ok(UtcTimestamp::parse(&shifted.to_string())?)
}

fn setup_e33() -> Result<(ServiceTermRecord, ServiceTermRecord, PeriodQuote), Box<dyn Error>> {
    let terms = msk_terms(
        "aifina-prof-sub",
        "off_aifina_prof_v1",
        1,
        "2027-02-01T00:00:00",
    )?;
    let line = order_line(
        "aifina-prof-sub",
        "obl-prof-1",
        "target-aifina-p",
        50_000,
        ServiceTargetKind::LocalActivation,
        StartProfile::SeparatePerTarget,
        terms.clone(),
    )?;
    let mut ledger = ServiceTermLedger::new();
    let (_, waiting) = ledger.register_order_line(line)?;
    let dist = distribution_single_line("obl-prof-1", "aifina-prof-sub", 50_000, 50_000)?;
    ledger.record_payment_distribution(
        &waiting.transition_key,
        &dist,
        "evt-pay-prof-1",
        "2027-02-01T00:00:00Z".parse()?,
        None,
    )?;
    let readiness = billium_schedule::ReadinessEvidence {
        receipt_ref: "rcpt-act-prof-1".into(),
        order_ref: "k8".into(),
        line_ref: "aifina-prof-sub".into(),
        target_ref: "target-aifina-p".into(),
        tenant_ref: "P".into(),
        target_kind: ServiceTargetKind::LocalActivation,
        observed_at: "2027-02-01T00:00:00Z".parse()?,
        probe: None,
        activation_receipt_ref: Some("act-key-prof-1".into()),
    };
    let (_, started) =
        ledger.record_readiness(&waiting.transition_key, readiness, "evt-act-prof-1", None)?;
    assert_eq!(started.status, ServiceTermStatus::Started);
    let mut anchored = terms;
    anchored.calendar.anchor_local = "2027-02-01T03:00:00".parse()?;
    Ok((waiting, started, quote(&anchored, 0)?))
}

#[test]
fn z36_prof_upgrade_then_deferred_downgrade_with_concurrent_boundary_race()
-> Result<(), Box<dyn Error>> {
    let (waiting, started, period) = setup_e33()?;
    let boundary_t = started
        .service_period
        .as_ref()
        .ok_or("missing service_period")?
        .service_period
        .end;
    assert_eq!(period.service_period.end, boundary_t);

    let mut coord = PlanChangeCoordinator::new();
    let initial = coord.initialize_subscription(
        "P",
        "ctr-portal-p",
        "sub-p-q8",
        prof(5),
        &started,
        snap(
            REV_E6,
            6,
            TariffEdition::Prof,
            5,
            "2027-02-01T00:00:00Z",
            'a',
        )?,
    )?;
    assert_eq!(initial.effective_limit, 5);
    assert_eq!(initial.paid_right_through, boundary_t);

    // At 5 occupied seats, the 6th seat is closed prior to upgrade.
    let before = coord.seat_usage("sub-p-q8", 5)?;
    assert_eq!(before.entitled_remaining, 0);
    assert_eq!(before.excess_seats, 0);
    assert!(!before.new_seat_allowed);

    // Invalid base edition with 5 seats is refused without resetting rights or period.
    let base_err = coord
        .request_change(PlanChangeRequest {
            command_id: "cmd-bad-base".into(),
            tenant_ref: "P".into(),
            contract_ref: "ctr-portal-p".into(),
            subscription_ref: "sub-p-q8".into(),
            period_ref: "per-2027-02".into(),
            expected_revision: DecimalId::new(1)?,
            target_selection: TariffSelection {
                edition: TariffEdition::Base,
                seat_pack: 5,
                addons: Vec::new(),
                cloud_or_dev: false,
            },
            requested_at: "2027-02-05T10:00:00Z".parse()?,
            e33_term: started.clone(),
            expected_snapshot_rev_ref: REV_E6.into(),
        })
        .err()
        .ok_or("expected single_seat_only refusal")?;
    assert_eq!(base_err.code, "single_seat_only");
    let kept = base_err
        .preserved_rights
        .ok_or("missing preserved rights")?;
    assert_eq!(kept.effective_limit, 5);
    assert_eq!(kept.paid_right_through, boundary_t);

    // When E33 prerequisites are not met, change waits with active rights preserved.
    let (wait_out, wait_rec, wait_basis) = coord.request_change(PlanChangeRequest {
        command_id: "cmd-wait-e33".into(),
        tenant_ref: "P".into(),
        contract_ref: "ctr-portal-p".into(),
        subscription_ref: "sub-p-q8".into(),
        period_ref: "per-2027-02".into(),
        expected_revision: DecimalId::new(1)?,
        target_selection: prof(10),
        requested_at: "2027-02-05T10:05:00Z".parse()?,
        e33_term: waiting,
        expected_snapshot_rev_ref: REV_E6.into(),
    })?;
    assert_eq!(wait_out, PlanChangeOutcome::HeldWaiting);
    assert_eq!(wait_rec.status, PlanChangeStatus::WaitingPrerequisites);
    assert_eq!(wait_rec.preserved_period_end, boundary_t);
    assert!(wait_basis.is_none());

    // Valid prof upgrade 5 -> 10 applies immediately and emits one Tariffler basis.
    let (up_out, up_rec, up_basis_opt) = coord.request_change(PlanChangeRequest {
        command_id: "cmd-up-5-10".into(),
        tenant_ref: "P".into(),
        contract_ref: "ctr-portal-p".into(),
        subscription_ref: "sub-p-q8".into(),
        period_ref: "per-2027-02".into(),
        expected_revision: wait_rec.revision,
        target_selection: prof(10),
        requested_at: "2027-02-05T10:10:00Z".parse()?,
        e33_term: started.clone(),
        expected_snapshot_rev_ref: REV_E6.into(),
    })?;
    assert_eq!(up_out, PlanChangeOutcome::Updated);
    assert_eq!(up_rec.timing, ChangeTiming::EffectiveImmediately);
    let up_basis = up_basis_opt.ok_or("missing upgrade basis")?;
    assert_eq!(up_basis.expected_new_policy_epoch, 7);
    assert_eq!(up_basis.terms.max_concurrent_seats, 10);
    let cmp_up = coord.confirm_tariffler_snapshot(
        &up_basis.basis_ref,
        snap(
            REV_E7,
            7,
            TariffEdition::Prof,
            10,
            "2027-02-05T10:10:00Z",
            'b',
        )?,
    )?;
    assert!(cmp_up.matches);
    let after_up = coord.seat_usage("sub-p-q8", 5)?;
    assert_eq!(after_up.effective_limit, 10);
    assert_eq!(after_up.entitled_remaining, 5);
    assert!(after_up.new_seat_allowed);

    // Schedule downgrade 10 -> 5 for boundary T (must NOT take effect before T).
    let (dn_out, dn_rec, dn_basis) = coord.request_change(PlanChangeRequest {
        command_id: "cmd-dn-10-5".into(),
        tenant_ref: "P".into(),
        contract_ref: "ctr-portal-p".into(),
        subscription_ref: "sub-p-q8".into(),
        period_ref: "per-2027-02".into(),
        expected_revision: up_rec.revision,
        target_selection: prof(5),
        requested_at: "2027-02-10T12:00:00Z".parse()?,
        e33_term: started,
        expected_snapshot_rev_ref: REV_E7.into(),
    })?;
    assert_eq!(dn_out, PlanChangeOutcome::ScheduledPendingEop);
    assert_eq!(dn_rec.effective_from, boundary_t);
    assert!(dn_basis.is_none());

    // At T - 1s: 7 seats occupied, downgrade inactive, limit still 10, remaining right 3.
    let pre_err = coord
        .apply_boundary_transition(
            "sub-p-q8",
            "exec-a",
            "cmd-dn-10-5",
            &period,
            shift_seconds(boundary_t, -1)?,
        )
        .err()
        .ok_or("expected boundary_not_reached before T")?;
    assert_eq!(pre_err.code, "boundary_not_reached");
    let before_t = coord.seat_usage("sub-p-q8", 7)?;
    assert_eq!(before_t.effective_limit, 10);
    assert_eq!(before_t.entitled_remaining, 3);
    assert_eq!(before_t.excess_seats, 0);
    assert!(before_t.new_seat_allowed);
    assert_eq!(before_t.pending_limit, Some(5));

    // At T: two concurrent executors race; exactly one applies and emits the single basis.
    let shared = Arc::new(Mutex::new(coord));
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for exec in ["exec-1", "exec-2"] {
        let (s, b, p) = (Arc::clone(&shared), Arc::clone(&barrier), period.clone());
        handles.push(thread::spawn(move || {
            b.wait();
            let mut guard = s.lock().map_err(|_| "mutex poisoned")?;
            guard
                .apply_boundary_transition("sub-p-q8", exec, "cmd-dn-10-5", &p, boundary_t)
                .map_err(|e| e.to_string())
        }));
    }
    let mut outcomes = Vec::new();
    let mut basis_refs = Vec::new();
    for h in handles {
        let (out, _rec, basis) = h.join().map_err(|_| "thread panicked")??;
        outcomes.push(out);
        basis_refs.push(basis.basis_ref);
    }
    assert_eq!(
        outcomes
            .iter()
            .filter(|&&o| o == PlanChangeOutcome::Updated)
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|&&o| o == PlanChangeOutcome::Replayed)
            .count(),
        1
    );
    assert_eq!(basis_refs[0], basis_refs[1]);

    let mut coord = Arc::try_unwrap(shared)
        .map_err(|_| "shared refs remain")?
        .into_inner()
        .map_err(|_| "mutex poisoned")?;
    assert_eq!(coord.boundary_application_count(), 1);
    assert_eq!(coord.emitted_basis_count(), 2);

    // Repeat after T -> idempotent replay, single application and basis unchanged.
    let (rep_out, _rep_rec, rep_basis) = coord.apply_boundary_transition(
        "sub-p-q8",
        "exec-retry",
        "cmd-dn-10-5",
        &period,
        boundary_t,
    )?;
    assert_eq!(rep_out, PlanChangeOutcome::Replayed);
    assert_eq!(rep_basis.basis_ref, basis_refs[0]);
    assert_eq!(coord.boundary_application_count(), 1);

    // On T with 7 occupied seats: excess 2, limit 5, no new seats; then release 2 -> limit 5.
    let at_t = coord.seat_usage("sub-p-q8", 7)?;
    assert_eq!(
        (
            at_t.effective_limit,
            at_t.excess_seats,
            at_t.entitled_remaining
        ),
        (5, 2, 0)
    );
    assert!(!at_t.new_seat_allowed);
    let after_release = coord.seat_usage("sub-p-q8", 5)?;
    assert_eq!(
        (after_release.effective_limit, after_release.excess_seats),
        (5, 0)
    );

    // Confirm S04 snapshot epoch 8 matches; stale epoch 7 is rejected on rollback check.
    let cmp_dn = coord.confirm_tariffler_snapshot(
        &basis_refs[0],
        snap(
            REV_E8,
            8,
            TariffEdition::Prof,
            5,
            "2027-03-01T00:00:00Z",
            'c',
        )?,
    )?;
    assert!(cmp_dn.matches);
    let old_snap = snap(
        REV_E7,
        7,
        TariffEdition::Prof,
        10,
        "2027-02-05T10:10:00Z",
        'b',
    )?;
    let stale_err = coord
        .confirm_tariffler_snapshot(&basis_refs[0], old_snap.clone())
        .err()
        .ok_or("expected stale snapshot rejection")?;
    assert_eq!(stale_err.code, "stale_snapshot_rejected");
    assert_eq!(stale_err.problem, ProblemCode::IdempotencyConflict);
    let rollback = coord.rollback_view("sub-p-q8", &old_snap)?;
    assert!(rollback.external_snapshot_is_stale);
    assert_eq!(rollback.active_snapshot.policy_epoch, 8);
    Ok(())
}
