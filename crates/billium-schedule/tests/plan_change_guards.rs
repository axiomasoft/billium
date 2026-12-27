//! E34a negative and boundary guards: packs, wire IDs, tenant isolation, and replay conflicts.

#[path = "support/service_term_fixture.rs"]
#[expect(dead_code, reason = "shared test helper module")]
mod fixture;

use std::error::Error;

use billium_core::{DecimalId, UtcTimestamp};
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
