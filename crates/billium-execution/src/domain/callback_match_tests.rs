use super::*;
use crate::{
    MerchantRevision, PartialLineBasis, Reservation, SplitFulfillmentPolicy, VerifiedMaterial,
    WriterLease, evaluate_partial_settlement,
};
use billium_platform::ExecutionRoute;

fn rub(minor: i64) -> Money {
    Money::new(minor, "RUB".parse().expect("RUB"))
}

fn usd(minor: i64) -> Money {
    Money::new(minor, "USD".parse().expect("USD"))
}

fn ts(raw: &str) -> UtcTimestamp {
    raw.parse().expect("timestamp")
}

fn attempt() -> PaymentAttempt {
    let merchant = MerchantRevision {
        account_ref: "account-p".into(),
        revision_ref: "merchant-p".into(),
        route: ExecutionRoute {
            executor_ref: "remote-billium".into(),
            routing_epoch: DecimalId::new(1).expect("epoch"),
        },
        credential_revision_ref: "cred-1".into(),
        credential_ref: "secret://vault/merchant-p".into(),
        driver_ref: "card".into(),
        qualification_evidence_ref: "qual-p".into(),
    };
    let lease = WriterLease {
        lease_ref: "lease-1".into(),
        owner_session_ref: "owner-1".into(),
        authority_epoch: DecimalId::new(1).expect("epoch"),
        expires_at: ts("2099-01-01T00:00:00Z"),
        merchant,
    };
    let reservation = Reservation {
        reservation_ref: PrefixedUlid::from_parts("exe", 0, 0, 1).expect("exe"),
        intent: crate::PaymentIntent {
            source_context: "checkout".into(),
            intent_ref: "order-q8".into(),
            operation_ref: "op-q8".into(),
            merchant_revision_ref: "merchant-p".into(),
            money: rub(31_500),
        },
        admission: lease,
    };
    PaymentAttempt {
        attempt_ref: PrefixedUlid::from_parts("att", 0, 0, 1).expect("att"),
        reservation,
        operation: crate::ProviderOperation {
            reservation_ref: PrefixedUlid::from_parts("exe", 0, 0, 1).expect("exe"),
            operation_ref: "op-q8".into(),
            action: PaymentAction::Execute,
            money: rub(31_500),
        },
    }
}

fn expected(allow_partial_settlement: bool) -> VerifiedCallbackExpectation {
    VerifiedCallbackExpectation {
        environment: "test".into(),
        seller_ref: "seller-p".into(),
        payer_ref: Some("payer-p".into()),
        invoice_ref: Some("inv-q8".into()),
        allow_partial_settlement,
        require_invoice_coordinates: true,
    }
}

fn valid_evidence() -> ArchivedCallback {
    ArchivedCallback {
        merchant_revision_ref: "merchant-p".into(),
        secure_payload_ref: "arc-1".into(),
        payload_digest: format!("sha256:{}", "a".repeat(64)),
        provider_event_id: "evt-1".into(),
    }
}

fn valid_charge(minor: i64) -> VerifiedCharge {
    VerifiedCharge {
        provider_event_id: "evt-1".into(),
        stable_effect_id: "eff-q8".into(),
        operation_ref: "op-q8".into(),
        merchant_account_ref: "account-p".into(),
        environment: Some("test".into()),
        seller_ref: Some("seller-p".into()),
        payer_ref: Some("payer-p".into()),
        order_ref: Some("order-q8".into()),
        invoice_ref: Some("inv-q8".into()),
        attempt_ref: Some(PrefixedUlid::from_parts("att", 0, 0, 1).expect("att")),
        money: rub(minor),
        observed_at: ts("2026-12-27T10:00:00Z"),
        material: VerifiedMaterial {
            state: CallbackState::Succeeded,
            action: PaymentAction::Execute,
            provider_revision: DecimalId::new(1).expect("rev"),
            authorized_total: rub(minor),
            captured_total: rub(minor),
            refunded_total: rub(0),
            voided_total: rub(0),
        },
    }
}

#[test]
fn matches_exact_attempt_and_isolates_every_tampered_field() {
    let att = attempt();
    let ev = valid_evidence();
    let exp = expected(false);
    let ok = valid_charge(31_500);
    assert_eq!(
        match_verified_callback(&ev, &ok, &att, &exp),
        Ok(CallbackMatchOutcome::FullConfirmed)
    );

    let mut short = valid_charge(31_499);
    assert_eq!(
        match_verified_callback(&ev, &short, &att, &exp),
        Err(CallbackMismatchReason::AmountMismatch)
    );
    short.money = rub(31_501);
    short.material.authorized_total = rub(31_501);
    short.material.captured_total = rub(31_501);
    assert_eq!(
        match_verified_callback(&ev, &short, &att, &exp),
        Err(CallbackMismatchReason::AmountExceedsAttempt)
    );

    type MutateCase = (
        fn(&mut ArchivedCallback, &mut VerifiedCharge),
        CallbackMismatchReason,
    );
    let cases: Vec<MutateCase> = vec![
        (
            |_, c| c.provider_event_id = "evt-other".into(),
            CallbackMismatchReason::EventIdMismatch,
        ),
        (
            |_, c| c.environment = Some("prod".into()),
            CallbackMismatchReason::EnvironmentMismatch,
        ),
        (
            |_, c| c.environment = None,
            CallbackMismatchReason::EnvironmentMismatch,
        ),
        (
            |_, c| c.seller_ref = Some("seller-f".into()),
            CallbackMismatchReason::SellerMismatch,
        ),
        (
            |_, c| c.seller_ref = None,
            CallbackMismatchReason::SellerMismatch,
        ),
        (
            |_, c| c.merchant_account_ref = "account-f".into(),
            CallbackMismatchReason::MerchantMismatch,
        ),
        (
            |e, _| e.merchant_revision_ref = "merchant-f".into(),
            CallbackMismatchReason::MerchantMismatch,
        ),
        (
            |_, c| c.payer_ref = Some("payer-f".into()),
            CallbackMismatchReason::PayerMismatch,
        ),
        (
            |_, c| c.payer_ref = None,
            CallbackMismatchReason::PayerMismatch,
        ),
        (
            |_, c| c.order_ref = Some("order-other".into()),
            CallbackMismatchReason::OrderMismatch,
        ),
        (
            |_, c| c.invoice_ref = Some("inv-other".into()),
            CallbackMismatchReason::InvoiceMismatch,
        ),
        (
            |_, c| c.attempt_ref = Some(PrefixedUlid::from_parts("att", 0, 0, 2).expect("att")),
            CallbackMismatchReason::AttemptMismatch,
        ),
        (
            |_, c| c.operation_ref = "op-other".into(),
            CallbackMismatchReason::OperationMismatch,
        ),
        (
            |_, c| c.material.action = PaymentAction::Authorize,
            CallbackMismatchReason::ActionMismatch,
        ),
        (
            |_, c| {
                c.money = usd(31_500);
                c.material.authorized_total = usd(31_500);
                c.material.captured_total = usd(31_500);
                c.material.refunded_total = usd(0);
                c.material.voided_total = usd(0);
            },
            CallbackMismatchReason::CurrencyMismatch,
        ),
        (
            |_, c| c.material.captured_total = rub(0),
            CallbackMismatchReason::CaptureRequired,
        ),
        (
            |_, c| c.stable_effect_id.clear(),
            CallbackMismatchReason::InvalidEffectIdentity,
        ),
    ];
    for (mutate, want) in cases {
        let mut e = valid_evidence();
        let mut c = valid_charge(31_500);
        mutate(&mut e, &mut c);
        assert_eq!(match_verified_callback(&e, &c, &att, &exp), Err(want));
    }
}

#[test]
fn distinguishes_authorization_from_capture_and_partial_from_mismatch() {
    let mut att = attempt();
    let ev = valid_evidence();
    let exp_strict = expected(false);
    let exp_partial = expected(true);

    // Partial payment 12000 on 31500: rejected as discrepancy if disallowed, accepted if allowed.
    let partial = valid_charge(12_000);
    assert_eq!(
        match_verified_callback(&ev, &partial, &att, &exp_strict),
        Err(CallbackMismatchReason::AmountMismatch)
    );
    assert_eq!(
        match_verified_callback(&ev, &partial, &att, &exp_partial),
        Ok(CallbackMatchOutcome::PartialPaymentAccepted)
    );

    // Authorization only is NEVER treated as capture/confirmation of funds.
    att.operation.action = PaymentAction::Authorize;
    let mut auth = valid_charge(31_500);
    auth.material.action = PaymentAction::Authorize;
    auth.material.captured_total = rub(0);
    assert_eq!(
        match_verified_callback(&ev, &auth, &att, &exp_strict),
        Ok(CallbackMatchOutcome::AuthorizedOnly)
    );
}

#[test]
fn partial_settlement_enforces_explicit_allocation_and_split_policy() {
    let unallocated = vec![
        PartialLineBasis {
            obligation_ref: "obl-a".into(),
            total: rub(12_000),
            allocated: rub(0),
        },
        PartialLineBasis {
            obligation_ref: "obl-b".into(),
            total: rub(19_500),
            allocated: rub(0),
        },
    ];
    let v0 = evaluate_partial_settlement(
        rub(12_000),
        rub(31_500),
        &unallocated,
        SplitFulfillmentPolicy::AllowPerLine,
    )
    .expect("unallocated");
    assert!(!v0.issuance_allowed);
    assert!(v0.eligible_lines.is_empty());
    assert_eq!(v0.unallocated, rub(12_000));
    assert_eq!(v0.reason.as_deref(), Some("missing_allocation_basis"));

    let allocated_a = vec![
        PartialLineBasis {
            obligation_ref: "obl-a".into(),
            total: rub(12_000),
            allocated: rub(12_000),
        },
        PartialLineBasis {
            obligation_ref: "obl-b".into(),
            total: rub(19_500),
            allocated: rub(0),
        },
    ];
    let split = evaluate_partial_settlement(
        rub(12_000),
        rub(31_500),
        &allocated_a,
        SplitFulfillmentPolicy::AllowPerLine,
    )
    .expect("split allowed");
    assert!(split.issuance_allowed);
    assert_eq!(split.eligible_lines, vec!["obl-a"]);
    assert_eq!(split.waiting_lines, vec!["obl-b"]);
    assert_eq!(split.invoice_remaining, rub(19_500));
    assert_eq!(split.lines[1].remaining, rub(19_500));
    assert!(split.reason.is_none());

    let full_req = evaluate_partial_settlement(
        rub(12_000),
        rub(31_500),
        &allocated_a,
        SplitFulfillmentPolicy::RequireFullInvoice,
    )
    .expect("full required");
    assert!(!full_req.issuance_allowed);
    assert!(full_req.eligible_lines.is_empty());
    assert_eq!(full_req.waiting_lines, vec!["obl-a", "obl-b"]);
    assert_eq!(full_req.invoice_remaining, rub(19_500));
    assert_eq!(full_req.reason.as_deref(), Some("full_payment_required"));
}
