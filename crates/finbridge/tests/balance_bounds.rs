#![cfg(test)]

//! H12 J17 boundary diagnostics: sign flips across all 11 `FactType` variants,
//! `i64` negation/addition overflow, invalid wire money/cursors, and currency isolation.
use billium_core::{CurrencyCode, Money, MoneyError, MoneyWire, ProblemCode};
use billium_finbridge::{BalanceAmounts, FactProjector, FactType, ReadBalance};

#[path = "support/balance_fixtures.rs"]
mod fx;

use fx::{assert_snap, b3_scope, ccy, draft_for, fold, project};

#[test]
fn j17_sign_flip_and_i64_overflow_guards() {
    for (kind, (ar, cash, exp)) in [
        (FactType::PaymentCaptured, (0, 100, 0)),
        (FactType::RefundSucceeded, (0, -100, 0)),
        (FactType::InvoiceIssued, (100, 0, 0)),
        (FactType::CreditNoteIssued, (-100, 0, 0)),
        (FactType::WriteOffRecorded, (-100, 0, 0)),
        (FactType::WriteOffReversed, (100, 0, 0)),
        (FactType::AllocationApplied, (-100, -100, 0)),
        (FactType::AllocationReversed, (100, 100, 0)),
        (FactType::ExposureOverRefund, (0, 0, 100)),
        (FactType::ExposureOverCapture, (0, 0, 100)),
        (FactType::ExposureDiscrepancy, (0, 0, 100)),
    ] {
        assert_eq!(
            BalanceAmounts::movement(kind, 100).unwrap(),
            BalanceAmounts::new(ar, cash, exp)
        );
        // Diagnostic observation: movement() takes signed i64 and flips sign on negative input.
        assert_eq!(
            BalanceAmounts::movement(kind, -100).unwrap(),
            BalanceAmounts::new(-ar, -cash, -exp)
        );
    }

    for neg in [
        FactType::RefundSucceeded,
        FactType::CreditNoteIssued,
        FactType::WriteOffRecorded,
        FactType::AllocationApplied,
    ] {
        assert_eq!(
            BalanceAmounts::movement(neg, i64::MIN),
            Err(ProblemCode::ValidationInvalid)
        );
    }
    for pos in [
        FactType::PaymentCaptured,
        FactType::InvoiceIssued,
        FactType::AllocationReversed,
        FactType::ExposureOverRefund,
        FactType::ExposureOverCapture,
        FactType::ExposureDiscrepancy,
    ] {
        assert!(BalanceAmounts::movement(pos, i64::MIN).is_ok());
    }

    for (base, delta) in [
        (
            BalanceAmounts::new(i64::MAX, 0, 0),
            BalanceAmounts::new(1, 0, 0),
        ),
        (
            BalanceAmounts::new(0, i64::MAX, 0),
            BalanceAmounts::new(0, 1, 0),
        ),
        (
            BalanceAmounts::new(0, 0, i64::MAX),
            BalanceAmounts::new(0, 0, 1),
        ),
        (
            BalanceAmounts::new(i64::MIN, 0, 0),
            BalanceAmounts::new(-1, 0, 0),
        ),
        (
            BalanceAmounts::new(0, i64::MIN, 0),
            BalanceAmounts::new(0, -1, 0),
        ),
        (
            BalanceAmounts::new(0, 0, i64::MIN),
            BalanceAmounts::new(0, 0, -1),
        ),
    ] {
        assert_eq!(base.checked_add(delta), Err(ProblemCode::ValidationInvalid));
    }

    let at_max = BalanceAmounts::new(0, i64::MAX - 5, 0)
        .checked_add(BalanceAmounts::new(0, 5, 0))
        .unwrap();
    assert_eq!(
        at_max.checked_add(BalanceAmounts::new(0, 1, 0)),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(at_max.unapplied_cash_minor, i64::MAX);
}

#[test]
fn j17_currency_isolation_and_invalid_money_or_cursor_rejection() {
    let (p, rub, eur) = (
        FactProjector::new().expect("projector"),
        ccy("RUB"),
        ccy("EUR"),
    );
    assert!(matches!(
        Money::new(100, rub).checked_add(Money::new(200, eur)),
        Err(MoneyError::CurrencyMismatch(_, _))
    ));
    assert!("ZZZ".parse::<CurrencyCode>().is_err());
    for bad_cur in [-1, 99] {
        assert_eq!(
            ReadBalance {
                at_cursor_seq: bad_cur,
                currency: rub,
            }
            .validate_committed(&[1, 2]),
            Err(ProblemCode::ValidationInvalid)
        );
    }
    for bad in [
        br#"{"amount":"10.001","currency":"RUB"}"#.as_slice(),
        br#"{"amount":"-0.00","currency":"RUB"}"#.as_slice(),
        br#"{"amount":10.5,"currency":"RUB"}"#.as_slice(),
    ] {
        assert!(MoneyWire::parse_finbridge(bad).is_err());
    }

    let rub_pay = project(
        &p,
        &draft_for("payment.captured", 1, 10_000, "RUB", "mx_rub", None),
    );
    let eur_pay = project(
        &p,
        &draft_for("payment.captured", 2, 500, "EUR", "mx_eur", None),
    );
    let (rub_tot, _) = fold(BalanceAmounts::default(), rub_pay.canonical_bytes(), rub).unwrap();
    let (rub_tot, skipped) = fold(rub_tot, eur_pay.canonical_bytes(), rub).unwrap();
    assert!(skipped.is_none());
    assert_snap(2, rub, rub_tot, (0, 10_000, 0));
    let eur_tot = fold(BalanceAmounts::default(), eur_pay.canonical_bytes(), eur)
        .unwrap()
        .0;
    assert_snap(2, eur, eur_tot, (0, 500, 0));

    let scope = b3_scope();
    let sliced = scope
        .slice_by_currency(
            &scope.coordinates,
            &scope.recipient,
            &[
                rub_pay.canonical_bytes().to_vec(),
                eur_pay.canonical_bytes().to_vec(),
            ],
            rub,
        )
        .unwrap();
    assert_eq!(sliced, [rub_pay.canonical_bytes()]);
}
