//! E34a negative and boundary guards: packs, wire IDs, tenant isolation, and replay conflicts.

#[path = "support/service_term_fixture.rs"]
#[expect(dead_code, reason = "shared test helper module")]
mod fixture;

use std::error::Error;

use billium_core::{DecimalId, ProblemCode, UtcTimestamp};
use billium_schedule::{
    PeriodQuote, PlanChangeCoordinator, PlanChangeOutcome, PlanChangeRequest, ServiceTargetKind,
    ServiceTermLedger, ServiceTermRecord, SnapshotVersionAnchor, StartProfile,
    TARIFFLER_SNAPSHOT_SCHEMA_V1, TariffEdition, TariffSelection, quote,
};
use fixture::{distribution_single_line, msk_terms, order_line};

const REV_E6: &str = "trf_rev_01J00000000000000000000006";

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
    seats: u32,
    ch: char,
) -> Result<SnapshotVersionAnchor, Box<dyn Error>> {
    Ok(SnapshotVersionAnchor {
        snapshot_rev_ref: rev.into(),
        schema: TARIFFLER_SNAPSHOT_SCHEMA_V1.into(),
        policy_epoch: epoch,
        edition: TariffEdition::Prof,
        max_concurrent_seats: seats,
        policy_content_sha256: format!(
            "sha256:{}",
            std::iter::repeat_n(ch, 64).collect::<String>()
        ),
        valid_from: "2027-02-01T00:00:00Z".parse()?,
    })
}

fn setup_e33() -> Result<(ServiceTermRecord, PeriodQuote), Box<dyn Error>> {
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
    let mut anchored = terms;
    anchored.calendar.anchor_local = "2027-02-01T03:00:00".parse()?;
    Ok((started, quote(&anchored, 0)?))
}

#[test]
fn rejects_invalid_packs_raw_uuid_foreign_contract_and_conflicts() -> Result<(), Box<dyn Error>> {
    let (started, period) = setup_e33()?;
    let mut coord = PlanChangeCoordinator::new();

    // Raw UUID is rejected (must use trf_rev_<ULID> per S04-B1).
    let raw_uuid_err = coord
        .initialize_subscription(
            "P",
            "ctr-portal-p",
            "sub-p-q8",
            prof(5),
            &started,
            snap("01950f4c-0000-7000-8000-000000000001", 1, 5, 'd')?,
        )
        .err()
        .ok_or("expected invalid_snapshot_rev_ref")?;
    assert_eq!(raw_uuid_err.code, "invalid_snapshot_rev_ref");

    coord.initialize_subscription(
        "P",
        "ctr-portal-p",
        "sub-p-q8",
        prof(5),
        &started,
        snap(REV_E6, 6, 5, 'a')?,
    )?;

    assert_eq!(
        prof(7)
            .validate()
            .err()
            .ok_or("expected invalid_seat_pack")?
            .code,
        "invalid_seat_pack"
    );

    let foreign_err = coord
        .request_change(PlanChangeRequest {
            command_id: "cmd-foreign".into(),
            tenant_ref: "F".into(),
            contract_ref: "ctr-foreign".into(),
            subscription_ref: "sub-p-q8".into(),
            period_ref: "per-2027-02".into(),
            expected_revision: DecimalId::new(1)?,
            target_selection: prof(10),
            requested_at: "2027-02-05T10:00:00Z".parse()?,
            e33_term: started.clone(),
            expected_snapshot_rev_ref: REV_E6.into(),
        })
        .err()
        .ok_or("expected foreign_contract")?;
    assert_eq!(foreign_err.code, "foreign_contract");
    assert_eq!(foreign_err.problem, ProblemCode::ValidationInvalid);
    assert!(foreign_err.preserved_rights.is_none());

    let after_end = UtcTimestamp::parse(
        &period
            .service_period
            .end
            .inner()
            .checked_add(jiff::Span::new().seconds(1))?
            .to_string(),
    )?;
    let ended_err = coord
        .request_change(PlanChangeRequest {
            command_id: "cmd-after-end".into(),
            tenant_ref: "P".into(),
            contract_ref: "ctr-portal-p".into(),
            subscription_ref: "sub-p-q8".into(),
            period_ref: "per-2027-02".into(),
            expected_revision: DecimalId::new(1)?,
            target_selection: prof(10),
            requested_at: after_end,
            e33_term: started.clone(),
            expected_snapshot_rev_ref: REV_E6.into(),
        })
        .err()
        .ok_or("expected period_already_ended")?;
    assert_eq!(ended_err.code, "period_already_ended");

    let _ = coord.request_change(PlanChangeRequest {
        command_id: "cmd-idem".into(),
        tenant_ref: "P".into(),
        contract_ref: "ctr-portal-p".into(),
        subscription_ref: "sub-p-q8".into(),
        period_ref: "per-2027-02".into(),
        expected_revision: DecimalId::new(1)?,
        target_selection: prof(10),
        requested_at: "2027-02-05T10:00:00Z".parse()?,
        e33_term: started.clone(),
        expected_snapshot_rev_ref: REV_E6.into(),
    })?;
    let (rep, _, _) = coord.request_change(PlanChangeRequest {
        command_id: "cmd-idem".into(),
        tenant_ref: "P".into(),
        contract_ref: "ctr-portal-p".into(),
        subscription_ref: "sub-p-q8".into(),
        period_ref: "per-2027-02".into(),
        expected_revision: DecimalId::new(1)?,
        target_selection: prof(10),
        requested_at: "2027-02-05T10:00:00Z".parse()?,
        e33_term: started.clone(),
        expected_snapshot_rev_ref: REV_E6.into(),
    })?;
    assert_eq!(rep, PlanChangeOutcome::Replayed);

    let conflict_err = coord
        .request_change(PlanChangeRequest {
            command_id: "cmd-idem".into(),
            tenant_ref: "P".into(),
            contract_ref: "ctr-portal-p".into(),
            subscription_ref: "sub-p-q8".into(),
            period_ref: "per-2027-02".into(),
            expected_revision: DecimalId::new(2)?,
            target_selection: prof(20),
            requested_at: "2027-02-05T10:00:00Z".parse()?,
            e33_term: started,
            expected_snapshot_rev_ref: REV_E6.into(),
        })
        .err()
        .ok_or("expected command_id_conflict")?;
    assert_eq!(conflict_err.code, "command_id_conflict");
    Ok(())
}

fn setup_e33_for(
    tenant_ref: &str,
    contract_ref: &str,
    subscription_ref: &str,
    obligation_ref: &str,
    target_ref: &str,
    observed_at: &str,
) -> Result<ServiceTermRecord, Box<dyn Error>> {
    let terms = msk_terms(
        subscription_ref,
        "off_aifina_prof_v1",
        1,
        "2027-02-01T00:00:00",
    )?;
    let mut line = order_line(
        subscription_ref,
        obligation_ref,
        target_ref,
        50_000,
        ServiceTargetKind::LocalActivation,
        StartProfile::SeparatePerTarget,
        terms,
    )?;
    line.subscription_ref = subscription_ref.into();
    line.tenant_ref = tenant_ref.into();
    line.contract_ref = contract_ref.into();
    let mut ledger = ServiceTermLedger::new();
    let (_, waiting) = ledger.register_order_line(line)?;
    let dist = distribution_single_line(obligation_ref, subscription_ref, 50_000, 50_000)?;
    ledger.record_payment_distribution(
        &waiting.transition_key,
        &dist,
        &format!("evt-pay-{subscription_ref}"),
        observed_at.parse()?,
        None,
    )?;
    let readiness = billium_schedule::ReadinessEvidence {
        receipt_ref: format!("rcpt-act-{subscription_ref}"),
        order_ref: "k8".into(),
        line_ref: subscription_ref.into(),
        target_ref: target_ref.into(),
        tenant_ref: tenant_ref.into(),
        target_kind: ServiceTargetKind::LocalActivation,
        observed_at: observed_at.parse()?,
        probe: None,
        activation_receipt_ref: Some(format!("act-key-{subscription_ref}")),
    };
    let (_, started) = ledger.record_readiness(
        &waiting.transition_key,
        readiness,
        &format!("evt-act-{subscription_ref}"),
        None,
    )?;
    Ok(started)
}

#[test]
fn foreign_contract_never_leaks_victim_rights_or_details() -> Result<(), Box<dyn Error>> {
    let victim_started = setup_e33_for(
        "P",
        "ctr-portal-p",
        "sub-p-q8",
        "obl-prof-p",
        "target-aifina-p",
        "2027-02-01T00:00:00Z",
    )?;
    let victim_end = victim_started
        .service_period
        .as_ref()
        .ok_or("missing victim service_period")?
        .service_period
        .end;
    let foreign_started = setup_e33_for(
        "F",
        "ctr-foreign",
        "sub-f-1",
        "obl-prof-f",
        "target-aifina-f",
        "2027-02-03T00:00:00Z",
    )?;
    let foreign_end = foreign_started
        .service_period
        .as_ref()
        .ok_or("missing foreign service_period")?
        .service_period
        .end;
    assert_ne!(victim_end, foreign_end);

    let mut coord = PlanChangeCoordinator::new();
    coord.initialize_subscription(
        "P",
        "ctr-portal-p",
        "sub-p-q8",
        prof(5),
        &victim_started,
        snap(REV_E6, 6, 5, 'a')?,
    )?;
    coord.initialize_subscription(
        "F",
        "ctr-foreign",
        "sub-f-1",
        prof(20),
        &foreign_started,
        snap("trf_rev_01J00000000000000000000099", 9, 20, 'e')?,
    )?;

    // Populate victim active upgrade (10 seats) and pending downgrade (5 seats at victim_end).
    let (_, up_rec, _) = coord.request_change(PlanChangeRequest {
        command_id: "cmd-victim-up".into(),
        tenant_ref: "P".into(),
        contract_ref: "ctr-portal-p".into(),
        subscription_ref: "sub-p-q8".into(),
        period_ref: "per-2027-02".into(),
        expected_revision: DecimalId::new(1)?,
        target_selection: prof(10),
        requested_at: "2027-02-05T10:00:00Z".parse()?,
        e33_term: victim_started.clone(),
        expected_snapshot_rev_ref: REV_E6.into(),
    })?;
    let (_, _dn_rec, _) = coord.request_change(PlanChangeRequest {
        command_id: "cmd-victim-dn".into(),
        tenant_ref: "P".into(),
        contract_ref: "ctr-portal-p".into(),
        subscription_ref: "sub-p-q8".into(),
        period_ref: "per-2027-02".into(),
        expected_revision: up_rec.revision,
        target_selection: prof(5),
        requested_at: "2027-02-06T10:00:00Z".parse()?,
        e33_term: victim_started.clone(),
        expected_snapshot_rev_ref: REV_E6.into(),
    })?;
    let victim_before = coord.seat_usage("sub-p-q8", 0)?;
    assert_eq!(victim_before.effective_limit, 10);
    assert_eq!(victim_before.pending_limit, Some(5));
    assert_eq!(victim_before.pending_effective_at, Some(victim_end));
    let basis_count_before = coord.emitted_basis_count();

    let victim_end_str = victim_end.to_string();
    for (cmd_id, tenant, contract) in [
        ("cmd-foreign-both", "F", "ctr-foreign"),
        ("cmd-foreign-contract", "P", "ctr-foreign"),
        ("cmd-foreign-tenant", "F", "ctr-portal-p"),
        ("cmd-victim-up", "F", "ctr-foreign"),
    ] {
        let err = coord
            .request_change(PlanChangeRequest {
                command_id: cmd_id.into(),
                tenant_ref: tenant.into(),
                contract_ref: contract.into(),
                subscription_ref: "sub-p-q8".into(),
                period_ref: "per-2027-02".into(),
                expected_revision: DecimalId::new(1)?,
                target_selection: prof(10),
                requested_at: "2027-02-07T10:00:00Z".parse()?,
                e33_term: victim_started.clone(),
                expected_snapshot_rev_ref: REV_E6.into(),
            })
            .err()
            .ok_or("expected foreign_contract")?;
        assert_eq!(err.code, "foreign_contract");
        assert_eq!(err.problem, ProblemCode::ValidationInvalid);
        assert!(
            err.preserved_rights.is_none(),
            "foreign_contract must not attach victim SeatUsageSnapshot for {cmd_id}"
        );
        for secret in ["ctr-portal-p", &victim_end_str, "prof", "10", "5", REV_E6] {
            assert!(
                !err.detail.contains(secret),
                "foreign_contract detail leaked victim value '{secret}': {}",
                err.detail
            );
        }
    }

    // Reusing victim command_id against caller's own subscription returns only caller's rights.
    let conflict_err = coord
        .request_change(PlanChangeRequest {
            command_id: "cmd-victim-up".into(),
            tenant_ref: "F".into(),
            contract_ref: "ctr-foreign".into(),
            subscription_ref: "sub-f-1".into(),
            period_ref: "per-2027-02".into(),
            expected_revision: DecimalId::new(1)?,
            target_selection: prof(50),
            requested_at: "2027-02-07T10:05:00Z".parse()?,
            e33_term: foreign_started,
            expected_snapshot_rev_ref: "trf_rev_01J00000000000000000000099".into(),
        })
        .err()
        .ok_or("expected command_id_conflict")?;
    assert_eq!(conflict_err.code, "command_id_conflict");
    let own_rights = conflict_err
        .preserved_rights
        .ok_or("expected caller own rights on command_id_conflict")?;
    assert_eq!(own_rights.effective_limit, 20);
    assert_eq!(own_rights.paid_right_through, foreign_end);
    assert!(own_rights.pending_limit.is_none());
    assert!(own_rights.pending_effective_at.is_none());
    for secret in ["ctr-portal-p", "sub-p-q8", &victim_end_str, REV_E6] {
        assert!(
            !conflict_err.detail.contains(secret),
            "command_id_conflict detail leaked victim value '{secret}': {}",
            conflict_err.detail
        );
    }

    // Victim subscription state and basis count remain untouched.
    assert_eq!(coord.seat_usage("sub-p-q8", 0)?, victim_before);
    assert_eq!(coord.emitted_basis_count(), basis_count_before);
    assert_eq!(coord.boundary_application_count(), 0);
    Ok(())
}
