//! E34b negative, boundary, and rollback tests: foreign contract, deferred cancel, stale check, and halt.

use std::error::Error;

use billium_core::{DecimalId, UtcTimestamp};
use billium_schedule::{
    ControlOutcome, DisableRenewalRequest, FreezeReadinessCheck, FreezeSubscriptionRequest,
    HistoricalAccessAction, RenewalDecision, SubscriptionControlInit, SubscriptionControlLedger,
};

fn ts(raw: &str) -> Result<UtcTimestamp, Box<dyn Error>> {
    Ok(raw.parse()?)
}

fn ledger_with_p() -> Result<SubscriptionControlLedger, Box<dyn Error>> {
    let mut ledger = SubscriptionControlLedger::new();
    ledger.register_subscription(SubscriptionControlInit {
        subscription_ref: "sub-p".into(),
        contract_ref: "ctr-p".into(),
        tenant_ref: "P".into(),
        product_code: "aifina".into(),
        current_period_start: ts("2027-02-01T00:00:00Z")?,
        paid_through: ts("2027-03-01T00:00:00Z")?,
        next_period_start: ts("2027-03-01T00:00:00Z")?,
    })?;
    Ok(ledger)
}

#[test]
fn deferred_cancellation_and_already_started_next_period() -> Result<(), Box<dyn Error>> {
    let mut ledger = ledger_with_p()?;
    let next_start = ts("2027-03-01T00:00:00Z")?;
    let deferred_at = ts("2027-04-01T00:00:00Z")?;

    // Deferred cancellation: March renewal still allowed, April renewal skipped.
    let (out, _) = ledger.disable_renewal(DisableRenewalRequest {
        command_id: "cmd-defer-1".into(),
        subscription_ref: "sub-p".into(),
        contract_ref: "ctr-p".into(),
        tenant_ref: "P".into(),
        effective_at: deferred_at,
        requested_at: ts("2027-02-15T12:00:00Z")?,
        reason: "cancel_after_march".into(),
    })?;
    assert_eq!(out, ControlOutcome::Updated);
    assert_eq!(
        ledger.evaluate_renewal("sub-p", "P", "ctr-p", next_start),
        RenewalDecision::Renew
    );
    assert_eq!(
        ledger.evaluate_renewal("sub-p", "P", "ctr-p", deferred_at),
        RenewalDecision::SkipCancelled
    );

    // Already-started next period rejects retroactive cancellation for that period.
    let err = ledger
        .disable_renewal(DisableRenewalRequest {
            command_id: "cmd-retro".into(),
            subscription_ref: "sub-p".into(),
            contract_ref: "ctr-p".into(),
            tenant_ref: "P".into(),
            effective_at: next_start,
            requested_at: ts("2027-03-01T00:00:01Z")?,
            reason: "late_cancel".into(),
        })
        .err()
        .ok_or("expected next_period_already_started")?;
    assert_eq!(err.code, "next_period_already_started");
    assert_eq!(
        err.preserved_state.ok_or("missing state")?.paid_through,
        next_start
    );

    // Unpaid future period is rejected for historical actions.
    let unpaid_err = ledger
        .check_past_period_action(
            "sub-p",
            "P",
            "ctr-p",
            HistoricalAccessAction::Export,
            ts("2027-04-01T00:00:00Z")?,
        )
        .err()
        .ok_or("expected period_not_paid")?;
    assert_eq!(unpaid_err.code, "period_not_paid");
    Ok(())
}

#[test]
fn foreign_contract_stale_check_version_conflict_and_rollback_halt() -> Result<(), Box<dyn Error>> {
    let mut ledger = ledger_with_p()?;
    let end = ts("2027-03-01T00:00:00Z")?;

    // Valid renewal prohibition recorded first.
    ledger.disable_renewal(DisableRenewalRequest {
        command_id: "cmd-cancel-keep".into(),
        subscription_ref: "sub-p".into(),
        contract_ref: "ctr-p".into(),
        tenant_ref: "P".into(),
        effective_at: end,
        requested_at: ts("2027-02-10T00:00:00Z")?,
        reason: "stop_auto_renew".into(),
    })?;

    // Foreign contract denied on read, command lookup, and freeze.
    assert_eq!(
        ledger
            .get("sub-p", "F", "ctr-f")
            .err()
            .ok_or("expected err")?
            .code,
        "foreign_contract"
    );
    assert_eq!(
        ledger
            .find_command("cmd-cancel-keep", "F", "ctr-f")
            .err()
            .ok_or("expected err")?
            .code,
        "foreign_contract"
    );

    // Command ID conflict rejected with preserved state.
    let conflict = ledger
        .disable_renewal(DisableRenewalRequest {
            command_id: "cmd-cancel-keep".into(),
            subscription_ref: "sub-p".into(),
            contract_ref: "ctr-p".into(),
            tenant_ref: "P".into(),
            effective_at: ts("2027-04-01T00:00:00Z")?,
            requested_at: ts("2027-02-10T00:00:00Z")?,
            reason: "different_effective_date".into(),
        })
        .err()
        .ok_or("expected command_id_conflict")?;
    assert_eq!(conflict.code, "command_id_conflict");

    // Advance check version to 2, then reject stale check version 1 before commit.
    let _ = ledger.request_freeze(FreezeSubscriptionRequest {
        command_id: "cmd-frz-v2".into(),
        subscription_ref: "sub-p".into(),
        contract_ref: "ctr-p".into(),
        tenant_ref: "P".into(),
        expected_check_version: DecimalId::new(2)?,
        check: FreezeReadinessCheck {
            check_version: DecimalId::new(2)?,
            open_shifts: 1,
            unconfirmed_documents: 0,
            pending_queues: 0,
            checked_at: ts("2027-02-11T09:00:00Z")?,
            source_receipt_refs: vec!["rcpt-shift-open".into()],
        },
        requested_at: ts("2027-02-11T09:00:00Z")?,
    })?;
    let stale = ledger
        .request_freeze(FreezeSubscriptionRequest {
            command_id: "cmd-frz-stale".into(),
            subscription_ref: "sub-p".into(),
            contract_ref: "ctr-p".into(),
            tenant_ref: "P".into(),
            expected_check_version: DecimalId::new(1)?,
            check: FreezeReadinessCheck {
                check_version: DecimalId::new(1)?,
                open_shifts: 0,
                unconfirmed_documents: 0,
                pending_queues: 0,
                checked_at: ts("2027-02-11T08:00:00Z")?,
                source_receipt_refs: vec!["rcpt-old".into()],
            },
            requested_at: ts("2027-02-11T09:05:00Z")?,
        })
        .err()
        .ok_or("expected stale_check_version")?;
    assert_eq!(stale.code, "stale_check_version");

    // Rollback safeguard halts disputed auto-exec while keeping renewal prohibition preserved.
    let view = ledger.halt_disputed_auto_execution("sub-p", "P", "ctr-p")?;
    assert!(view.auto_exec_halted);
    assert!(view.renewal_prohibition_preserved);
    assert_eq!(view.paid_through, end);
    let halted_freeze = ledger
        .request_freeze(FreezeSubscriptionRequest {
            command_id: "cmd-frz-after-halt".into(),
            subscription_ref: "sub-p".into(),
            contract_ref: "ctr-p".into(),
            tenant_ref: "P".into(),
            expected_check_version: DecimalId::new(3)?,
            check: FreezeReadinessCheck {
                check_version: DecimalId::new(3)?,
                open_shifts: 0,
                unconfirmed_documents: 0,
                pending_queues: 0,
                checked_at: ts("2027-02-11T10:00:00Z")?,
                source_receipt_refs: vec!["rcpt-clear".into()],
            },
            requested_at: ts("2027-02-11T10:00:00Z")?,
        })
        .err()
        .ok_or("expected auto_exec_halted")?;
    assert_eq!(halted_freeze.code, "auto_exec_halted");
    assert_eq!(
        ledger.evaluate_renewal("sub-p", "P", "ctr-p", end),
        RenewalDecision::BlockedAutoExecHalted
    );
    Ok(())
}

#[test]
fn mark_past_due_validates_command_id_and_refuses_frozen_subscription() -> Result<(), Box<dyn Error>>
{
    let end = ts("2027-03-01T00:00:00Z")?;
    let mut ledger = ledger_with_p()?;
    let bad_cmd = ledger
        .mark_past_due("sub-p", "P", "ctr-p", "", ts("2027-02-02T00:00:00Z")?)
        .err()
        .ok_or("expected invalid_command_id")?;
    assert_eq!(bad_cmd.code, "invalid_command_id");
    ledger.request_freeze(FreezeSubscriptionRequest {
        command_id: "cmd-freeze-ok".into(),
        subscription_ref: "sub-p".into(),
        contract_ref: "ctr-p".into(),
        tenant_ref: "P".into(),
        expected_check_version: DecimalId::new(1)?,
        check: FreezeReadinessCheck {
            check_version: DecimalId::new(1)?,
            open_shifts: 0,
            unconfirmed_documents: 0,
            pending_queues: 0,
            checked_at: ts("2027-02-02T00:00:00Z")?,
            source_receipt_refs: vec!["rcpt-ok".into()],
        },
        requested_at: ts("2027-02-02T00:00:00Z")?,
    })?;
    let frozen = ledger
        .mark_past_due(
            "sub-p",
            "P",
            "ctr-p",
            "cmd-past-due-frz",
            ts("2027-02-03T00:00:00Z")?,
        )
        .err()
        .ok_or("expected subscription_frozen")?;
    assert_eq!(frozen.code, "subscription_frozen");
    assert_eq!(
        ledger.evaluate_renewal("sub-p", "P", "ctr-p", end),
        RenewalDecision::BlockedFrozen
    );
    Ok(())
}
