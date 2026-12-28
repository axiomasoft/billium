use super::*;

fn rub(minor: i64) -> Money {
    Money::new(minor, "RUB".parse().expect("RUB"))
}

fn ts(raw: &str) -> UtcTimestamp {
    raw.parse().expect("timestamp")
}

fn request(intent: &str, op: &str, minor: i64) -> InvoicePaymentRequest {
    InvoicePaymentRequest {
        source_context: "checkout".into(),
        intent_ref: intent.into(),
        operation_ref: op.into(),
        merchant_revision_ref: "merchant-a".into(),
        billing_account_ref: "acct-p".into(),
        invoice_ref: "inv-q8".into(),
        payment_method: "card".into(),
        money: rub(minor),
        deadline: ts("2026-12-28T00:00:00Z"),
        late_policy: LateConfirmationPolicy::SettlementReview,
        allow_partial_settlement: false,
    }
}

fn basis(status: &str, open: i64, due_at: Option<&str>) -> InvoiceBasisSnapshot {
    InvoiceBasisSnapshot {
        status: status.into(),
        open: rub(open),
        due_at: due_at.map(ts),
    }
}

fn prior(state: AttemptState, intent: &str, op: &str) -> PriorInvoiceAttempt {
    PriorInvoiceAttempt {
        reservation_ref: PrefixedUlid::from_parts("exe", 0, 0, 1).expect("ulid"),
        source_context: "checkout".into(),
        intent_ref: intent.into(),
        operation_ref: op.into(),
        merchant_revision_ref: "merchant-a".into(),
        billing_account_ref: "acct-p".into(),
        invoice_ref: "inv-q8".into(),
        payment_method: "card".into(),
        money: rub(31500),
        deadline: ts("2026-12-28T00:00:00Z"),
        late_policy: LateConfirmationPolicy::SettlementReview,
        allow_partial_settlement: false,
        state,
        started_at: Some(ts("2026-12-27T12:00:00Z")),
    }
}

#[test]
fn guards_balance_method_status_deadline_and_prior_state() {
    let now = ts("2026-12-27T12:00:00Z");
    let open = basis("issued", 31500, Some("2026-12-28T00:00:00Z"));
    let req = request("int-1", "op-1", 31500);
    assert_eq!(
        evaluate_invoice_attempt(&req, &open, None, &["card"], now),
        Ok(ReserveDecision::CreateNew)
    );
    for (bad_minor, expected) in [
        (0, ProblemCode::ValidationInvalid),
        (31499, ProblemCode::ValidationInvalid),
        (31501, ProblemCode::AllocationExceedsOpen),
    ] {
        assert_eq!(
            evaluate_invoice_attempt(
                &request("int-1", "op-1", bad_minor),
                &open,
                None,
                &["card"],
                now
            ),
            Err(expected)
        );
    }
    assert_eq!(
        evaluate_invoice_attempt(&req, &open, None, &["sbp"], now),
        Err(ProblemCode::CapabilityUnsupported)
    );
    assert_eq!(
        evaluate_invoice_attempt(&req, &basis("draft", 31500, None), None, &["card"], now),
        Err(ProblemCode::InvoiceTransitionInvalid)
    );
    assert_eq!(
        evaluate_invoice_attempt(&req, &basis("paid", 0, None), None, &["card"], now),
        Err(ProblemCode::InvoiceFrozen)
    );
    assert_eq!(
        evaluate_invoice_attempt(&req, &open, None, &["card"], ts("2026-12-28T00:00:00Z")),
        Err(ProblemCode::KeyExpired)
    );
    let mut usd = req.clone();
    usd.money = Money::new(31500, "USD".parse().expect("USD"));
    assert_eq!(
        evaluate_invoice_attempt(&usd, &open, None, &["card"], now),
        Err(ProblemCode::MoneyCurrencyMismatch)
    );
    let pending = prior(AttemptState::Pending, "int-1", "op-1");
    assert_eq!(
        evaluate_invoice_attempt(&req, &open, Some(&pending), &["card"], now),
        Ok(ReserveDecision::ReplayExisting)
    );
    assert_eq!(
        evaluate_invoice_attempt(
            &request("int-2", "op-2", 31500),
            &open,
            Some(&pending),
            &["card"],
            now
        ),
        Err(ProblemCode::RecoveryRequired)
    );
    assert_eq!(
        evaluate_invoice_attempt(
            &request("int-1", "op-1", 31499),
            &open,
            Some(&pending),
            &["card"],
            now
        ),
        Err(ProblemCode::IdempotencyConflict)
    );
    let confirmed = prior(AttemptState::Confirmed, "int-1", "op-1");
    assert_eq!(
        evaluate_invoice_attempt(
            &request("int-2", "op-2", 31500),
            &open,
            Some(&confirmed),
            &["card"],
            now
        ),
        Err(ProblemCode::IdempotencyConflict)
    );
    let mut changed_ctx = req.clone();
    changed_ctx.source_context = "portal".into();
    assert_eq!(
        evaluate_invoice_attempt(&changed_ctx, &open, Some(&pending), &["card"], now),
        Err(ProblemCode::IdempotencyConflict)
    );
    let mut changed_merchant = req.clone();
    changed_merchant.merchant_revision_ref = "merchant-b".into();
    assert_eq!(
        evaluate_invoice_attempt(&changed_merchant, &open, Some(&pending), &["card"], now),
        Err(ProblemCode::IdempotencyConflict)
    );
    let declined = prior(AttemptState::Declined, "int-1", "op-1");
    assert_eq!(
        evaluate_invoice_attempt(
            &request("int-2", "op-2", 31500),
            &open,
            Some(&declined),
            &["card"],
            now
        ),
        Ok(ReserveDecision::CreateNew)
    );
    assert_eq!(
        evaluate_invoice_attempt(&req, &open, Some(&declined), &["card"], now),
        Ok(ReserveDecision::ReplayExisting)
    );
}

#[test]
fn classifies_closed_invoice_and_late_confirmation_cases() {
    let closed = classify_payment_arrival(
        "paid",
        rub(0),
        rub(31500),
        Some(ts("2026-12-27T12:00:00Z")),
        ts("2026-12-27T12:05:00Z"),
        Some(ts("2026-12-28T00:00:00Z")),
        Some(rub(33000)),
        LateConfirmationPolicy::SettlementReview,
    )
    .expect("closed classification");
    assert_eq!(
        closed,
        PaymentArrivalDisposition::ClosedBasisHeld {
            reason: "closed_invoice_payment".into(),
            received: rub(31500),
            supplementary_due: Some(rub(1500)),
            auto_charge: false,
            auto_issue: false,
            options: vec![
                SettlementOption::Refund,
                SettlementOption::SupplementaryAgreement,
            ],
        }
    );
    let late_held = classify_payment_arrival(
        "issued",
        rub(31500),
        rub(31500),
        Some(ts("2026-12-27T23:59:59Z")),
        ts("2026-12-28T00:00:01Z"),
        Some(ts("2026-12-28T00:00:00Z")),
        None,
        LateConfirmationPolicy::SettlementReview,
    )
    .expect("late held");
    assert_eq!(
        late_held,
        PaymentArrivalDisposition::LateAfterDeadlineHeld {
            reason: LATE_CONFIRMATION_REASON.into(),
            received: rub(31500),
            auto_charge: false,
            auto_issue: false,
        }
    );
    let late_allowed = classify_payment_arrival(
        "issued",
        rub(31500),
        rub(31500),
        Some(ts("2026-12-27T23:59:59Z")),
        ts("2026-12-28T00:00:01Z"),
        Some(ts("2026-12-28T00:00:00Z")),
        None,
        LateConfirmationPolicy::AllowStartedBeforeDeadline,
    )
    .expect("late allowed");
    assert_eq!(late_allowed, PaymentArrivalDisposition::SettleEligible);
    // Fail-closed: started at/after deadline or missing start time must hold under both policies.
    for (started, policy) in [
        (
            Some(ts("2026-12-28T00:00:00Z")),
            LateConfirmationPolicy::SettlementReview,
        ),
        (
            Some(ts("2026-12-28T00:00:00Z")),
            LateConfirmationPolicy::AllowStartedBeforeDeadline,
        ),
        (None, LateConfirmationPolicy::SettlementReview),
        (None, LateConfirmationPolicy::AllowStartedBeforeDeadline),
    ] {
        let held = classify_payment_arrival(
            "issued",
            rub(31500),
            rub(31500),
            started,
            ts("2026-12-28T00:00:01Z"),
            Some(ts("2026-12-28T00:00:00Z")),
            None,
            policy,
        )
        .expect("late fail-closed");
        assert!(
            matches!(
                held,
                PaymentArrivalDisposition::LateAfterDeadlineHeld { .. }
            ),
            "expected hold for started={started:?} policy={policy:?}, got {held:?}"
        );
    }
}
