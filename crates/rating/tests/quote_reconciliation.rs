//! Reconciliation checks for quote line HalfEven rounding (Z27) and
//! revision digest invariance across lifecycle states (Z28).

use std::error::Error;

use billium_core::{
    CurrencyCode, DecimalId, PrefixedUlid, ProblemCode, RoundingMode, WireMoney, scan_json_strict,
    sha256_digest,
};
use billium_rating::{DraftQuoteInput, QuoteLine, QuoteSnapshot, QuoteState, RevRecPolicy};

fn rub(minor: i64) -> Result<WireMoney, Box<dyn Error>> {
    Ok(WireMoney::new(minor, CurrencyCode::parse("RUB")?))
}

fn line(
    line_ref: &str,
    base_minor: i64,
    num: i64,
    den: i64,
    mode: RoundingMode,
) -> Result<QuoteLine, Box<dyn Error>> {
    Ok(QuoteLine {
        line_ref: line_ref.into(),
        base_amount: rub(base_minor)?,
        quantity: 1,
        numerator: num,
        denominator: den,
        rounding_mode: mode,
        amount: None,
        tax_regime: "STANDARD_TAXABLE".into(),
        tax_exemption_basis: None,
        revrec_policy: RevRecPolicy::PointInTime,
    })
}

fn draft(source_revision: &str, lines: Vec<QuoteLine>) -> Result<QuoteSnapshot, Box<dyn Error>> {
    let input = DraftQuoteInput {
        billing_account_ref: "acct-network-p".into(),
        source_revision: source_revision.into(),
        currency: CurrencyCode::parse("RUB")?,
        period_start: "2026-12-01T00:00:00Z".parse()?,
        period_end: "2027-01-01T00:00:00Z".parse()?,
        lines,
        ttl_seconds: Some(DecimalId::new(60)?),
    };
    let snap = QuoteSnapshot::draft(
        PrefixedUlid::from_parts("qte", 1_700_000_000_000, 0, 1)?,
        "seller-1".into(),
        "test".into(),
        "2026-12-01T00:00:00Z".parse()?,
        input,
    )
    .map_err(|code| format!("{code:?}"))?;
    Ok(snap)
}

#[test]
fn half_even_ties_and_tamper_detection_match_z27() -> Result<(), Box<dyn Error>> {
    let lines = vec![
        line("half-five", 5, 1, 2, RoundingMode::HalfEven)?,
        line("half-seven", 7, 1, 2, RoundingMode::HalfEven)?,
        line("neg-half-five", -5, 1, 2, RoundingMode::HalfEven)?,
        line("neg-half-seven", -7, 1, 2, RoundingMode::HalfEven)?,
    ];
    let snap = draft("purpose-7", lines)?;
    assert_eq!(snap.lines[0].amount, Some(rub(2)?));
    assert_eq!(snap.lines[1].amount, Some(rub(4)?));
    assert_eq!(snap.lines[2].amount, Some(rub(-2)?));
    assert_eq!(snap.lines[3].amount, Some(rub(-4)?));
    assert_eq!(snap.total_amount, rub(0)?);
    snap.verify_integrity().map_err(|c| format!("{c:?}"))?;

    // A 1-minor-unit drift on either a line or the total must fail integrity verification.
    let mut tampered_line = snap.clone();
    tampered_line.lines[0].amount = Some(rub(3)?);
    assert_eq!(
        tampered_line.verify_integrity(),
        Err(ProblemCode::QuoteStale)
    );

    let mut tampered_total = snap;
    tampered_total.total_amount = rub(1)?;
    assert_eq!(
        tampered_total.verify_integrity(),
        Err(ProblemCode::QuoteStale)
    );

    for mode in [
        RoundingMode::HalfUp,
        RoundingMode::Floor,
        RoundingMode::Ceil,
        RoundingMode::WholeUnitHalfUp,
    ] {
        let err = draft("purpose-7", vec![line("bad-mode", 5, 1, 2, mode)?]).err();
        assert!(err.is_some(), "mode {mode:?} must be rejected");
    }
    Ok(())
}

#[test]
fn revision_digest_ignores_lifecycle_fields_and_pins_source_revision_z28()
-> Result<(), Box<dyn Error>> {
    let base_lines = vec![
        line("half-five", 5, 1, 2, RoundingMode::HalfEven)?,
        line("half-seven", 7, 1, 2, RoundingMode::HalfEven)?,
    ];
    let d = draft("purpose-7", base_lines.clone())?;
    assert_eq!(d.total_amount, rub(6)?);
    let expected_exp: billium_core::UtcTimestamp = "2026-12-01T00:01:00.000000Z".parse()?;
    assert_eq!(d.expires_at, expected_exp);
    assert_eq!(d.expires_at.to_string(), "2026-12-01T00:01:00.000000Z");

    let mut accepted = d.clone();
    accepted.state = QuoteState::Accepted;
    accepted.accepted_at = Some("2026-12-01T00:00:30Z".parse()?);
    assert_eq!(
        accepted
            .compute_revision_digest()
            .map_err(|c| format!("{c:?}"))?,
        d.revision_digest
    );
    accepted.verify_integrity().map_err(|c| format!("{c:?}"))?;

    let mut booked = accepted.clone();
    booked.state = QuoteState::Booked;
    booked.booked_at = Some("2026-12-01T00:00:45Z".parse()?);
    booked.charge_id = Some(PrefixedUlid::from_parts("chg", 1_700_000_000_000, 0, 2)?);
    assert_eq!(
        booked
            .compute_revision_digest()
            .map_err(|c| format!("{c:?}"))?,
        d.revision_digest
    );

    // Full-document JCS digest (including state, quote_id, timestamps) must differ.
    let full_bytes = scan_json_strict(&serde_json::to_vec(&d)?)?.canonical_bytes()?;
    let full_digest = sha256_digest(&full_bytes);
    assert_ne!(full_digest, d.revision_digest);

    // Changing purpose/source_revision (7 -> 8) yields a different revision digest.
    let purpose_8 = draft("purpose-8", base_lines)?;
    assert_ne!(purpose_8.revision_digest, d.revision_digest);
    Ok(())
}

#[test]
fn quote_discount_allocation_is_order_independent_and_preserves_saved_shares()
-> Result<(), Box<dyn Error>> {
    use std::collections::{BTreeMap, BTreeSet};

    let all_eligible: BTreeSet<String> = ["A", "B", "C"].into_iter().map(str::to_owned).collect();
    let without_b: BTreeSet<String> = ["A", "C"].into_iter().map(str::to_owned).collect();
    let expected_all: BTreeMap<String, WireMoney> = [
        ("A".into(), rub(1)?),
        ("B".into(), rub(1)?),
        ("C".into(), rub(0)?),
    ]
    .into();
    let orders = [
        ["A", "B", "C"],
        ["A", "C", "B"],
        ["B", "A", "C"],
        ["B", "C", "A"],
        ["C", "A", "B"],
        ["C", "B", "A"],
    ];

    let mut saved_shares: Option<BTreeMap<String, WireMoney>> = None;
    for order in orders {
        let mut lines = Vec::new();
        for r in order {
            lines.push(line(r, 100, 1, 1, RoundingMode::HalfEven)?);
        }
        let snap = draft("purpose-7", lines)?;
        let before = snap.clone();
        let shares = snap
            .allocate_discount(rub(2)?, &all_eligible)
            .map_err(|c| format!("{c:?}"))?;
        // Output preserves input display order, and snapshot itself is untouched.
        let out_order: Vec<&str> = shares.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(out_order, order);
        assert_eq!(snap, before);
        let mapped: BTreeMap<String, WireMoney> = shares.into_iter().collect();
        assert_eq!(mapped, expected_all);
        if let Some(prev) = &saved_shares {
            assert_eq!(prev, &mapped);
        } else {
            saved_shares = Some(mapped);
        }
    }

    // Saved shares reproduce exact discounted total (300 - 2 = 298) on rollback.
    let saved = saved_shares.ok_or("missing saved shares")?;
    let saved_sum: i64 = saved.values().map(|m| m.minor).sum();
    assert_eq!(saved_sum, 2);
    assert_eq!(300 - saved_sum, 298);

    // Excluding B and adding a negative trade-in credit allocates only to A and C.
    let snap = draft(
        "purpose-7",
        vec![
            line("C", 100, 1, 1, RoundingMode::HalfEven)?,
            line("credit", -50, 1, 1, RoundingMode::HalfEven)?,
            line("B", 100, 1, 1, RoundingMode::HalfEven)?,
            line("A", 100, 1, 1, RoundingMode::HalfEven)?,
        ],
    )?;
    let excl = snap
        .allocate_discount(rub(2)?, &without_b)
        .map_err(|c| format!("{c:?}"))?;
    assert_eq!(
        excl,
        vec![
            ("C".into(), rub(1)?),
            ("credit".into(), rub(0)?),
            ("B".into(), rub(0)?),
            ("A".into(), rub(1)?),
        ]
    );

    // Full-amount discount across eligible lines (300 minor units) zeroes every remainder.
    let abc = draft(
        "purpose-7",
        vec![
            line("C", 100, 1, 1, RoundingMode::HalfEven)?,
            line("A", 100, 1, 1, RoundingMode::HalfEven)?,
            line("B", 100, 1, 1, RoundingMode::HalfEven)?,
        ],
    )?;
    let full = abc
        .allocate_discount(rub(300)?, &all_eligible)
        .map_err(|c| format!("{c:?}"))?;
    assert_eq!(
        full,
        vec![
            ("C".into(), rub(100)?),
            ("A".into(), rub(100)?),
            ("B".into(), rub(100)?),
        ]
    );

    // Capacity overflow, currency mismatch, and 1-minor-unit tamper must fail.
    assert_eq!(
        abc.allocate_discount(rub(301)?, &all_eligible),
        Err(ProblemCode::ValidationInvalid)
    );
    let usd = WireMoney::new(2, CurrencyCode::parse("USD")?);
    assert_eq!(
        abc.allocate_discount(usd, &all_eligible),
        Err(ProblemCode::MoneyCurrencyMismatch)
    );
    let mut tampered = abc.clone();
    tampered.lines[0].amount = Some(rub(101)?);
    assert_eq!(
        tampered.allocate_discount(rub(2)?, &all_eligible),
        Err(ProblemCode::QuoteStale)
    );
    let mut dup = abc;
    dup.lines.push(dup.lines[0].clone());
    dup.total_amount = rub(400)?;
    dup.revision_digest = dup
        .compute_revision_digest()
        .map_err(|c| format!("{c:?}"))?;
    assert_eq!(
        dup.allocate_discount(rub(2)?, &all_eligible),
        Err(ProblemCode::ValidationInvalid)
    );
    Ok(())
}
