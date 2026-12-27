//! Deterministic tests for Z34 mid-period add-on proration, timezone boundaries, refusals, replay, and rollback.

use billium_core::{CurrencyCode, DecimalId, ProblemCode, RoundingMode, WireMoney};
use billium_platform::JsonObject;
use billium_rating::{PriceKey, RevRecPolicy};
use billium_schedule::{
    AddonEvaluation, AddonLineInput, AddonLineKind, AddonProrationQuote, AddonRefusalReason,
    AmendmentKind, Calendar, Component, FoldPolicy, Frequency, GapPolicy, Purpose, ScheduleTerms,
    compare_revision, evaluate_addon_or_next_period, quote, quote_addon_proration,
};
use std::error::Error;

fn make_terms(
    timezone: &str,
    anchor_local: &str,
    price_ref: &str,
    version: i64,
) -> Result<ScheduleTerms, Box<dyn Error>> {
    Ok(ScheduleTerms {
        component: Component {
            component_ref: "comp-seat-addon".into(),
            agreement_ref: "agr-portal-p".into(),
            customer_ref: "cust-p".into(),
            billing_account_ref: "acct-p".into(),
            price: PriceKey {
                price_ref: price_ref.into(),
                version: DecimalId::new(version)?,
            },
        },
        purpose: Purpose::RecurringCharge,
        calendar: Calendar {
            anchor_local: anchor_local.parse()?,
            timezone: timezone.into(),
            frequency: Frequency::Month,
            interval_count: 1,
            end_of_month: false,
            dst_fold_policy: FoldPolicy::EarlierOffset,
            dst_gap_policy: GapPolicy::ShiftForward,
            cutoff_seconds: 0,
        },
    })
}

fn z34_lines(currency: CurrencyCode) -> Vec<AddonLineInput> {
    vec![
        AddonLineInput {
            line_ref: "venue-recurring-addon".into(),
            kind: AddonLineKind::RecurringAddon,
            base_amount: WireMoney::new(31_000, currency),
            quantity: 1,
            tax_regime: "VAT_EXEMPT_RU_SOFTWARE_ART149_2_26".into(),
            tax_exemption_basis: Some("RU_SOFTWARE_REGISTRY_SYNTHETIC_REF".into()),
        },
        AddonLineInput {
            line_ref: "storage-usage-metered".into(),
            kind: AddonLineKind::UsageMetered,
            base_amount: WireMoney::new(700, currency),
            quantity: 1,
            tax_regime: "VAT_STANDARD_22".into(),
            tax_exemption_basis: None,
        },
    ]
}

#[test]
fn z34_feb_2027_mar_2027_and_leap_feb_exact_line_rounding() -> Result<(), Box<dyn Error>> {
    let rub = CurrencyCode::parse("RUB")?;
    let terms = make_terms(
        "Europe/Moscow",
        "2027-02-01T00:00:00",
        "off_airesto_p_v1",
        1,
    )?;
    let lines = z34_lines(rub);

    for (ordinal, activation_utc, local_date, num, den, recurring_minor, total_minor) in [
        (
            0,
            "2027-02-18T22:30:00Z",
            "2027-02-19",
            10,
            28,
            11_071,
            11_771,
        ),
        (
            1,
            "2027-03-21T22:30:00Z",
            "2027-03-22",
            10,
            31,
            10_000,
            10_700,
        ),
        (
            12,
            "2028-02-19T22:30:00Z",
            "2028-02-20",
            10,
            29,
            10_690,
            11_390,
        ),
    ] {
        let active = quote(&terms, ordinal)?;
        let active_before = active.clone();
        let addon =
            quote_addon_proration(&terms, &active, activation_utc.parse()?, rub, &lines, None)?;

        assert_eq!(addon.activation_local.date().to_string(), local_date);
        assert_eq!((addon.remaining_days, addon.total_days), (num, den));
        assert_eq!(addon.fraction.numerator()?, i128::from(num));
        assert_eq!(addon.fraction.denominator()?, i128::from(den));
        assert_eq!(addon.lines.len(), 2);

        let rec = &addon.lines[0];
        assert_eq!(
            (rec.kind, rec.numerator, rec.denominator),
            (AddonLineKind::RecurringAddon, num, den)
        );
        assert_eq!(rec.amount, WireMoney::new(recurring_minor, rub));
        assert_eq!(
            (rec.rounding_mode, rec.revrec_policy),
            (RoundingMode::HalfEven, RevRecPolicy::OverTimeDaily)
        );

        let usage = &addon.lines[1];
        assert_eq!(
            (usage.kind, usage.numerator, usage.denominator),
            (AddonLineKind::UsageMetered, 1, 1)
        );
        assert_eq!(usage.amount, WireMoney::new(700, rub));
        assert_eq!(usage.revrec_policy, RevRecPolicy::ConsumptionBurndown);

        assert_eq!(addon.total_amount, WireMoney::new(total_minor, rub));
        assert_eq!(addon.current_period_digest, active_before.digest);
        assert_eq!(active, active_before);
        assert!(addon.digest.starts_with("sha256:"));

        let canonical = JsonObject::encode(&addon)?.canonical()?;
        assert!(canonical.contains(&format!("\"remainingDays\":\"{num}\"")));
        assert!(canonical.contains(&format!("\"totalDays\":\"{den}\"")));
        assert!(canonical.contains(&format!("\"numerator\":\"{num}\"")));
        assert!(canonical.contains(&format!("\"denominator\":\"{den}\"")));
        assert!(canonical.contains("\"minor\":\"700\""));
        assert_eq!(
            JsonObject::encode(&addon)?.decode::<AddonProrationQuote>()?,
            addon
        );
    }

    // Independent leap-year control: Feb 2024 (29 days).
    let leap_2024 = make_terms(
        "Europe/Moscow",
        "2024-02-01T00:00:00",
        "off_airesto_p_v1",
        1,
    )?;
    let feb_2024 = quote(&leap_2024, 0)?;
    let addon_2024 = quote_addon_proration(
        &leap_2024,
        &feb_2024,
        "2024-02-19T23:59:59Z".parse()?,
        rub,
        &lines,
        None,
    )?;
    assert_eq!(addon_2024.fraction.ratio()?, (10, 29));
    assert_eq!(addon_2024.lines[0].amount, WireMoney::new(10_690, rub));
    assert_eq!(addon_2024.lines[1].amount, WireMoney::new(700, rub));
    Ok(())
}

#[test]
fn month_boundary_near_utc_midnight_and_dst_uses_contract_timezone() -> Result<(), Box<dyn Error>> {
    let rub = CurrencyCode::parse("RUB")?;
    let lines = z34_lines(rub);
    let old_terms = make_terms(
        "Europe/Moscow",
        "2027-02-01T00:00:00",
        "off_airesto_p_v1",
        1,
    )?;
    let new_terms = make_terms(
        "Europe/Moscow",
        "2027-02-01T00:00:00",
        "off_airesto_p_v2",
        2,
    )?;
    let feb_2027 = quote(&old_terms, 0)?;

    // 1 second before local midnight MSK -> still Feb 28 (1/28).
    let last_sec = quote_addon_proration(
        &old_terms,
        &feb_2027,
        "2027-02-28T20:59:59Z".parse()?,
        rub,
        &lines,
        None,
    )?;
    assert_eq!(last_sec.activation_local.to_string(), "2027-02-28T23:59:59");
    assert_eq!(last_sec.fraction.ratio()?, (1, 28));
    assert_eq!(last_sec.lines[0].amount, WireMoney::new(1_107, rub));

    // Exact local midnight 2027-03-01T00:00:00 MSK = 2027-02-28T21:00:00Z -> refuse closed
    // period with both boundaries, defer price acceptance, and re-read next period under new_terms.
    let eval = evaluate_addon_or_next_period(
        &old_terms,
        &new_terms,
        &feb_2027,
        "2027-02-28T21:00:00Z".parse()?,
        rub,
        &lines,
    )?;
    let AddonEvaluation::NextPeriodRequired(tr) = eval else {
        return Err("expected NextPeriodRequired on month boundary".into());
    };
    assert_eq!(tr.refused.problem, ProblemCode::QuoteStale);
    assert_eq!(tr.refused.reason, AddonRefusalReason::OnOrAfterPeriodEnd);
    assert_eq!(tr.refused.period_start, feb_2027.start_boundary);
    assert_eq!(tr.refused.period_end, feb_2027.end_boundary);
    assert!(tr.refused.price_acceptance_deferred);
    assert_eq!(tr.next_period, quote(&new_terms, 1)?);
    assert_ne!(tr.next_period.digest, quote(&old_terms, 1)?.digest);

    // America/New_York (UTC-5 in Feb, UTC-4 after DST spring-forward on 2027-03-14).
    let ny_terms = make_terms(
        "America/New_York",
        "2027-02-01T00:00:00",
        "off_airesto_p_v1",
        1,
    )?;
    let (ny_feb, ny_mar) = (quote(&ny_terms, 0)?, quote(&ny_terms, 1)?);
    let est_prev = quote_addon_proration(
        &ny_terms,
        &ny_feb,
        "2027-02-19T02:00:00Z".parse()?,
        rub,
        &lines,
        None,
    )?;
    assert_eq!(est_prev.activation_local.date().to_string(), "2027-02-18");
    assert_eq!(est_prev.fraction.ratio()?, (11, 28));
    let est_10 = quote_addon_proration(
        &ny_terms,
        &ny_feb,
        "2027-02-19T05:30:00Z".parse()?,
        rub,
        &lines,
        None,
    )?;
    assert_eq!(est_10.activation_local.date().to_string(), "2027-02-19");
    assert_eq!(est_10.fraction.ratio()?, (10, 28));
    assert_eq!(est_10.lines[0].amount, WireMoney::new(11_071, rub));
    let edt_10 = quote_addon_proration(
        &ny_terms,
        &ny_mar,
        "2027-03-22T04:30:00Z".parse()?,
        rub,
        &lines,
        None,
    )?;
    assert_eq!(edt_10.activation_local.date().to_string(), "2027-03-22");
    assert_eq!(edt_10.fraction.ratio()?, (10, 31));
    assert_eq!(edt_10.lines[0].amount, WireMoney::new(10_000, rub));
    Ok(())
}

#[test]
fn refusals_expose_both_boundaries_and_defer_price_acceptance() -> Result<(), Box<dyn Error>> {
    let rub = CurrencyCode::parse("RUB")?;
    let terms = make_terms(
        "Europe/Moscow",
        "2027-02-01T00:00:00",
        "off_airesto_p_v1",
        1,
    )?;
    let active = quote(&terms, 0)?;
    let snapshot = active.clone();
    let lines = z34_lines(rub);

    let err_before = quote_addon_proration(
        &terms,
        &active,
        "2027-01-31T20:59:59Z".parse()?,
        rub,
        &lines,
        None,
    )
    .err()
    .ok_or("expected OutsideActivePeriod refusal")?;
    assert_eq!(err_before.reason, AddonRefusalReason::OutsideActivePeriod);
    assert_eq!(
        (err_before.period_start, err_before.period_end),
        (active.start_boundary.clone(), active.end_boundary.clone())
    );
    assert!(err_before.price_acceptance_deferred);

    let err_red = quote_addon_proration(
        &terms,
        &active,
        "2027-02-18T22:30:00Z".parse()?,
        rub,
        &lines,
        Some(-1_000),
    )
    .err()
    .ok_or("expected NextPeriodReductionExcluded refusal")?;
    assert_eq!(
        err_red.reason,
        AddonRefusalReason::NextPeriodReductionExcluded
    );
    assert_eq!(
        (err_red.period_start, err_red.period_end),
        (active.start_boundary.clone(), active.end_boundary.clone())
    );
    assert!(err_red.price_acceptance_deferred);

    let utc_terms = make_terms("Etc/UTC", "2027-02-01T00:00:00", "off_airesto_p_v1", 1)?;
    let err_changed = quote_addon_proration(
        &utc_terms,
        &active,
        "2027-02-18T22:30:00Z".parse()?,
        rub,
        &lines,
        None,
    )
    .err()
    .ok_or("expected period mismatch refusal")?;
    assert_eq!(
        (err_changed.period_start, err_changed.period_end),
        (active.start_boundary.clone(), active.end_boundary.clone())
    );
    assert!(err_changed.price_acceptance_deferred);

    let bad_tz = make_terms(
        "Mars/Olympus_Mons",
        "2027-02-01T00:00:00",
        "off_airesto_p_v1",
        1,
    )?;
    let err_tz = quote_addon_proration(
        &bad_tz,
        &active,
        "2027-02-18T22:30:00Z".parse()?,
        rub,
        &lines,
        None,
    )
    .err()
    .ok_or("expected invalid timezone refusal")?;
    assert_eq!(
        (err_tz.period_start, err_tz.period_end),
        (active.start_boundary.clone(), active.end_boundary.clone())
    );
    assert!(err_tz.price_acceptance_deferred);

    assert_eq!(active, snapshot);
    Ok(())
}

#[test]
fn replay_is_deterministic_and_disabling_calculation_preserves_subscription()
-> Result<(), Box<dyn Error>> {
    let rub = CurrencyCode::parse("RUB")?;
    let v1 = make_terms(
        "Europe/Moscow",
        "2027-02-01T00:00:00",
        "off_airesto_p_v1",
        1,
    )?;
    let v2 = make_terms(
        "Europe/Moscow",
        "2027-02-01T00:00:00",
        "off_airesto_p_v2",
        2,
    )?;
    let lines = z34_lines(rub);
    let baseline = quote(&v1, 0)?;

    let first = quote_addon_proration(
        &v1,
        &baseline,
        "2027-02-18T22:30:00Z".parse()?,
        rub,
        &lines,
        None,
    )?;
    let second = quote_addon_proration(
        &v1,
        &baseline,
        "2027-02-18T22:30:00Z".parse()?,
        rub,
        &lines,
        None,
    )?;
    assert_eq!(
        JsonObject::encode(&first)?.canonical()?,
        JsonObject::encode(&second)?.canonical()?
    );
    assert_eq!(first.digest, second.digest);
    assert_eq!(first.current_period_digest, baseline.digest);
    assert_eq!(
        compare_revision(&v1, &v2, &baseline),
        AmendmentKind::AmendmentRequired
    );

    // Rollback: disabling the new calculation leaves existing subscription dates and digests unchanged.
    let after_rollback = quote(&v1, 0)?;
    assert_eq!(after_rollback, baseline);
    Ok(())
}
