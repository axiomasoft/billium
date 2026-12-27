//! Public API smoke and parity checks. Billium a3910f4, BC-MW-15/16,
//! fixtures/vectors/money/allocation/{one-minor-three-equal,negative-three-equal}.
//! MoneyAllocation::allocate_indexed preserves the original position on ties.

use billium_core::{AllocationError, Money, MoneyAllocation};

#[test]
fn one_minor_three_equal() {
    let total: Money = serde_json::from_str(r#"{"currency":"USD","minor":"1"}"#).unwrap();
    let parts = MoneyAllocation::allocate_indexed(total, &[1, 1, 1]).unwrap();
    assert_eq!(
        serde_json::to_string(&parts).unwrap(),
        r#"[{"currency":"USD","minor":"1"},{"currency":"USD","minor":"0"},{"currency":"USD","minor":"0"}]"#
    );
}

#[test]
fn negative_three_equal() {
    let usd = "USD".parse().unwrap();
    let parts = MoneyAllocation::allocate_indexed(Money::new(-100, usd), &[1, 1, 1]).unwrap();
    assert_eq!(parts, [-34, -33, -33].map(|n| Money::new(n, usd)));
}

#[test]
fn smaller_index_wins_equal_nonzero_remainders_even_with_different_weights() {
    let rub = "RUB".parse().unwrap();
    for sign in [-1, 1] {
        let total = Money::new(sign * 2, rub);
        // Quotas 0, 0.5, 1.5. Both nonzero remainders are equal.
        let parts = MoneyAllocation::allocate_indexed(total, &[0, 1, 3]).unwrap();
        assert_eq!(parts, [0, sign, sign].map(|n| Money::new(n, rub)));
    }
}

#[test]
fn shares_conserve_money_and_reverse_exactly() {
    let kwd = "KWD".parse().unwrap();
    for minor in 0..=50 {
        for weights in [[1, 1, 1], [0, 7, 2], [5, 3, 5]] {
            let parts =
                |n| MoneyAllocation::allocate_indexed(Money::new(n, kwd), &weights).unwrap();
            let credits = parts(minor);
            assert_eq!(credits.iter().map(|p| p.minor).sum::<i64>(), minor);
            for (credit, refund) in credits.iter().zip(parts(-minor)) {
                assert!(credit.minor >= 0);
                assert_eq!(credit.currency, kwd);
                assert_eq!(refund, Money::new(-credit.minor, kwd));
            }
        }
    }
}

#[test]
fn invalid_weights_rejected_even_for_zero_money() {
    let zero = Money::new(0, "USD".parse().unwrap());
    for (weights, err) in [
        (&[][..], AllocationError::EmptyBuckets),
        (&[0, 0], AllocationError::ZeroTotalWeight),
        (&[-1, 2], AllocationError::NegativeWeight),
    ] {
        assert_eq!(MoneyAllocation::allocate_indexed(zero, weights), Err(err));
    }
}

#[test]
fn allocate_by_ref_is_order_independent_and_preserves_display_order() {
    use std::collections::BTreeMap;

    let rub = "RUB".parse().unwrap();
    let m = |minor| Money::new(minor, rub);
    let permutations = [
        [("A", m(100)), ("B", m(100)), ("C", m(100))],
        [("A", m(100)), ("C", m(100)), ("B", m(100))],
        [("B", m(100)), ("A", m(100)), ("C", m(100))],
        [("B", m(100)), ("C", m(100)), ("A", m(100))],
        [("C", m(100)), ("A", m(100)), ("B", m(100))],
        [("C", m(100)), ("B", m(100)), ("A", m(100))],
    ];
    let expected: BTreeMap<&str, Money> = [("A", m(1)), ("B", m(1)), ("C", m(0))].into();
    for buckets in permutations {
        let out = MoneyAllocation::allocate_by_ref(m(2), &buckets).unwrap();
        let got_order: Vec<&str> = out.iter().map(|&(r, _)| r).collect();
        let in_order: Vec<&str> = buckets.iter().map(|&(r, _)| r).collect();
        assert_eq!(got_order, in_order);
        let got_map: BTreeMap<&str, Money> = out.into_iter().collect();
        assert_eq!(got_map, expected);
    }

    // Excluding B (zero remainder) splits 2 across A and C; negative lines stay zero.
    let without_b = [("C", m(100)), ("neg", m(-50)), ("B", m(0)), ("A", m(100))];
    let out = MoneyAllocation::allocate_by_ref(m(2), &without_b).unwrap();
    assert_eq!(
        out,
        vec![("C", m(1)), ("neg", m(0)), ("B", m(0)), ("A", m(1))]
    );

    // Full-capacity discount consumes every positive remainder exactly.
    let full = MoneyAllocation::allocate_by_ref(m(300), &permutations[5]).unwrap();
    assert_eq!(full, vec![("C", m(100)), ("B", m(100)), ("A", m(100))]);

    // Zero discount succeeds even when eligible capacity is zero.
    let zero_out = MoneyAllocation::allocate_by_ref(m(0), &[("A", m(0)), ("B", m(-10))]).unwrap();
    assert_eq!(zero_out, vec![("A", m(0)), ("B", m(0))]);
}

#[test]
fn allocate_by_ref_rejects_invalid_buckets_and_capacity_overflow() {
    let rub = "RUB".parse().unwrap();
    let usd = "USD".parse().unwrap();
    let cases = [
        (Money::new(0, rub), vec![], AllocationError::EmptyBuckets),
        (
            Money::new(-1, rub),
            vec![("A", Money::new(100, rub))],
            AllocationError::NegativeTotal,
        ),
        (
            Money::new(0, rub),
            vec![("", Money::new(100, rub))],
            AllocationError::InvalidReference,
        ),
        (
            Money::new(0, rub),
            vec![("A", Money::new(100, rub)), ("A", Money::new(0, rub))],
            AllocationError::DuplicateReference,
        ),
        (
            Money::new(0, rub),
            vec![("A", Money::new(0, usd))],
            AllocationError::CurrencyMismatch,
        ),
        (
            Money::new(301, rub),
            vec![
                ("A", Money::new(100, rub)),
                ("B", Money::new(100, rub)),
                ("C", Money::new(100, rub)),
            ],
            AllocationError::ExceedsCapacity,
        ),
        (
            Money::new(1, rub),
            vec![("A", Money::new(0, rub)), ("B", Money::new(-5, rub))],
            AllocationError::ExceedsCapacity,
        ),
    ];
    for (total, buckets, expected) in cases {
        assert_eq!(
            MoneyAllocation::allocate_by_ref(total, &buckets),
            Err(expected)
        );
    }
}

#[test]
fn allocate_by_ref_handles_sequential_remaining_capacity_last_kopeck_and_i64_max() {
    let rub = "RUB".parse().unwrap();
    let m = |minor| Money::new(minor, rub);

    // Z58 two-step sequential remaining weights: 12000/19500 -> 10500, then 8000/13000 -> 7000.
    let step1 =
        MoneyAllocation::allocate_by_ref(m(10_500), &[("A", m(12_000)), ("B", m(19_500))]).unwrap();
    assert_eq!(step1, vec![("A", m(4_000)), ("B", m(6_500))]);
    let step2 =
        MoneyAllocation::allocate_by_ref(m(7_000), &[("A", m(8_000)), ("B", m(13_000))]).unwrap();
    assert_eq!(step2, vec![("A", m(2_667)), ("B", m(4_333))]);
    let step3 =
        MoneyAllocation::allocate_by_ref(m(14_000), &[("A", m(5_333)), ("B", m(8_667))]).unwrap();
    assert_eq!(step3, vec![("A", m(5_333)), ("B", m(8_667))]);

    // Z59 last kopeck tie-break by stable reference order across reversed display order.
    let z59_1 =
        MoneyAllocation::allocate_by_ref(m(5), &[("C", m(100)), ("B", m(450)), ("A", m(450))])
            .unwrap();
    assert_eq!(z59_1, vec![("C", m(1)), ("B", m(2)), ("A", m(2))]);
    let z59_2 =
        MoneyAllocation::allocate_by_ref(m(1), &[("C", m(99)), ("B", m(448)), ("A", m(448))])
            .unwrap();
    assert_eq!(z59_2, vec![("C", m(0)), ("B", m(0)), ("A", m(1))]);

    // Overflow safety at i64::MAX buckets: widened i128 arithmetic conserves total without panic.
    let max_split =
        MoneyAllocation::allocate_by_ref(m(i64::MAX), &[("B", m(i64::MAX)), ("A", m(i64::MAX))])
            .unwrap();
    assert_eq!(
        max_split,
        vec![("B", m(i64::MAX / 2)), ("A", m(i64::MAX / 2 + 1))]
    );
    assert_eq!(
        max_split.iter().map(|(_, v)| v.minor).sum::<i64>(),
        i64::MAX
    );
}
