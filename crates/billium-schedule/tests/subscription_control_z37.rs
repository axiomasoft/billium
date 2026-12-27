//! E34b / Z37 tests: separate renewal cancellation, freeze gating (shifts/docs/queues), and sibling independence.

use std::error::Error;

use billium_core::{DecimalId, UtcTimestamp};
use billium_schedule::{
    ControlOutcome, DisableRenewalRequest, FreezeBlocker, FreezeReadinessCheck,
    FreezeSubscriptionRequest, HistoricalAccessAction, RenewalDecision, RenewalDirective,
    SubscriptionControlInit, SubscriptionControlLedger, SubscriptionLifecycleState,
};

fn ts(raw: &str) -> Result<UtcTimestamp, Box<dyn Error>> {
    Ok(raw.parse()?)
}

fn setup_z37_subscriptions() -> Result<SubscriptionControlLedger, Box<dyn Error>> {
    let mut ledger = SubscriptionControlLedger::new();
    let start = ts("2027-02-01T00:00:00Z")?;
    let end = ts("2027-03-01T00:00:00Z")?;
    for (sub, ctr, tenant, prod) in [
        ("sub-p-aifina", "ctr-p", "P", "aifina"),
        ("sub-airesto-p", "ctr-airesto", "P", "airesto"),
        ("sub-f-aifina", "ctr-f", "F", "aifina"),
    ] {
        ledger.register_subscription(SubscriptionControlInit {
            subscription_ref: sub.into(),
            contract_ref: ctr.into(),
            tenant_ref: tenant.into(),
            product_code: prod.into(),
            current_period_start: start,
            paid_through: end,
            next_period_start: end,
        })?;
    }
    Ok(ledger)
}

#[test]
fn z37_cancel_renewal_p_freeze_airesto_with_queue_guard_and_past_due_f()
-> Result<(), Box<dyn Error>> {
    let mut ledger = setup_z37_subscriptions()?;
    let end = ts("2027-03-01T00:00:00Z")?;

    // 1. Disable renewal for Aifina P: visible immediately, paid term preserved, no next renewal.
    let (cancel_out, cancel_receipt) = ledger.disable_renewal(DisableRenewalRequest {
        command_id: "cmd-cancel-p-1".into(),
        subscription_ref: "sub-p-aifina".into(),
        contract_ref: "ctr-p".into(),
        tenant_ref: "P".into(),
        effective_at: end,
        requested_at: ts("2027-02-10T09:00:00Z")?,
        reason: "customer_requested_stop_renewal".into(),
    })?;
    assert_eq!(cancel_out, ControlOutcome::Updated);
    assert_eq!(cancel_receipt.state_snapshot.paid_through, end);
    assert_eq!(
        cancel_receipt.state_snapshot.lifecycle,
        SubscriptionLifecycleState::Active
    );
    assert!(matches!(
        cancel_receipt.state_snapshot.auto_renew,
        RenewalDirective::Disabled { effective_at, .. } if effective_at == end
    ));
    assert_eq!(
        ledger.evaluate_renewal("sub-p-aifina", "P", "ctr-p", end),
        RenewalDecision::SkipCancelled
    );

    // Lost-response recovery finds the exact prior command receipt.
    let recovered = ledger
        .find_command("cmd-cancel-p-1", "P", "ctr-p")?
        .ok_or("expected recovered receipt")?;
    assert_eq!(recovered.command_digest, cancel_receipt.command_digest);
    assert_eq!(
        recovered.resulting_revision,
        cancel_receipt.resulting_revision
    );

    // 2. Request freeze on Airesto with open shift AND unconfirmed document.
    let (f1_out, f1_rcpt) = ledger.request_freeze(FreezeSubscriptionRequest {
        command_id: "cmd-freeze-air-1".into(),
        subscription_ref: "sub-airesto-p".into(),
        contract_ref: "ctr-airesto".into(),
        tenant_ref: "P".into(),
        expected_check_version: DecimalId::new(1)?,
        check: FreezeReadinessCheck {
            check_version: DecimalId::new(1)?,
            open_shifts: 1,
            unconfirmed_documents: 1,
            pending_queues: 0,
            checked_at: ts("2027-02-11T10:00:00Z")?,
            source_receipt_refs: vec!["rcpt-shift-1".into(), "rcpt-doc-1".into()],
        },
        requested_at: ts("2027-02-11T10:00:00Z")?,
    })?;
    assert_eq!(f1_out, ControlOutcome::HeldWaitingReceipts);
    assert_eq!(
        f1_rcpt.state_snapshot.lifecycle,
        SubscriptionLifecycleState::FreezePending
    );
    assert_eq!(
        f1_rcpt.state_snapshot.waiting_blockers,
        vec![FreezeBlocker::OpenShift, FreezeBlocker::UnconfirmedDocument]
    );
    assert_eq!(f1_rcpt.state_snapshot.paid_through, end);
    assert_eq!(ledger.freeze_transition_count("sub-airesto-p"), 0);

    // 3. Closed shift and confirmed document, BUT pending queue > 0 -> freeze MUST remain blocked.
    let (f2_out, f2_rcpt) = ledger.request_freeze(FreezeSubscriptionRequest {
        command_id: "cmd-freeze-air-2".into(),
        subscription_ref: "sub-airesto-p".into(),
        contract_ref: "ctr-airesto".into(),
        tenant_ref: "P".into(),
        expected_check_version: DecimalId::new(2)?,
        check: FreezeReadinessCheck {
            check_version: DecimalId::new(2)?,
            open_shifts: 0,
            unconfirmed_documents: 0,
            pending_queues: 1,
            checked_at: ts("2027-02-11T11:00:00Z")?,
            source_receipt_refs: vec!["rcpt-shift-closed".into(), "rcpt-queue-pending".into()],
        },
        requested_at: ts("2027-02-11T11:00:00Z")?,
    })?;
    assert_eq!(f2_out, ControlOutcome::HeldWaitingReceipts);
    assert_eq!(
        f2_rcpt.state_snapshot.lifecycle,
        SubscriptionLifecycleState::FreezePending
    );
    assert_eq!(
        f2_rcpt.state_snapshot.waiting_blockers,
        vec![FreezeBlocker::PendingQueue]
    );
    assert_eq!(ledger.freeze_transition_count("sub-airesto-p"), 0);

    // 4. All three receipts clear at fresh check_version 3 -> single transition to Frozen.
    let freeze_ok_req = FreezeSubscriptionRequest {
        command_id: "cmd-freeze-air-3".into(),
        subscription_ref: "sub-airesto-p".into(),
        contract_ref: "ctr-airesto".into(),
        tenant_ref: "P".into(),
        expected_check_version: DecimalId::new(3)?,
        check: FreezeReadinessCheck {
            check_version: DecimalId::new(3)?,
            open_shifts: 0,
            unconfirmed_documents: 0,
            pending_queues: 0,
            checked_at: ts("2027-02-11T12:00:00Z")?,
            source_receipt_refs: vec!["rcpt-all-clear".into()],
        },
        requested_at: ts("2027-02-11T12:00:00Z")?,
    };
    let (f3_out, f3_rcpt) = ledger.request_freeze(freeze_ok_req.clone())?;
    assert_eq!(f3_out, ControlOutcome::Updated);
    assert_eq!(
        f3_rcpt.state_snapshot.lifecycle,
        SubscriptionLifecycleState::Frozen
    );
    assert_eq!(ledger.freeze_transition_count("sub-airesto-p"), 1);

    // Repeat identical freeze command -> Replayed, transition count stays 1.
    let (rep_out, rep_rcpt) = ledger.request_freeze(freeze_ok_req)?;
    assert_eq!(rep_out, ControlOutcome::Replayed);
    assert_eq!(rep_rcpt.resulting_revision, f3_rcpt.resulting_revision);
    assert_eq!(ledger.freeze_transition_count("sub-airesto-p"), 1);

    // 5. Mark F as PastDue -> P and Airesto remain completely independent.
    let (pd_out, pd_rcpt) = ledger.mark_past_due(
        "sub-f-aifina",
        "F",
        "ctr-f",
        "cmd-past-due-f",
        ts("2027-02-12T08:00:00Z")?,
    )?;
    assert_eq!(pd_out, ControlOutcome::Updated);
    assert_eq!(
        pd_rcpt.state_snapshot.lifecycle,
        SubscriptionLifecycleState::PastDue
    );
    let p_state = ledger.get("sub-p-aifina", "P", "ctr-p")?;
    assert_eq!(p_state.lifecycle, SubscriptionLifecycleState::Active);
    assert_eq!(p_state.paid_through, end);
    let air_state = ledger.get("sub-airesto-p", "P", "ctr-airesto")?;
    assert_eq!(air_state.lifecycle, SubscriptionLifecycleState::Frozen);

    // Past-period actions stay allowed on cancelled, frozen, and past-due subscriptions.
    for action in [
        HistoricalAccessAction::ReadArchive,
        HistoricalAccessAction::PrintTrialBalance,
        HistoricalAccessAction::Export,
        HistoricalAccessAction::ClosePaidPeriod,
    ] {
        ledger.check_past_period_action("sub-p-aifina", "P", "ctr-p", action, end)?;
        ledger.check_past_period_action("sub-airesto-p", "P", "ctr-airesto", action, end)?;
        ledger.check_past_period_action("sub-f-aifina", "F", "ctr-f", action, end)?;
    }
    Ok(())
}
