use std::collections::BTreeSet;

use billium_core::{CurrencyCode, ProblemCode, RoundingMode, UtcTimestamp, WireMoney};
use billium_rating::{ProrationFraction, QuoteLine, RevRecPolicy};
use billium_usage::digest;
use jiff::{civil::DateTime, tz::TimeZone};

use super::quote;
use crate::{
    AddonEvaluation, AddonLineInput, AddonLineKind, AddonProrationQuote, AddonProrationRefusal,
    AddonRefusalReason, BoundaryTransition, PeriodQuote, PricedAddonLine, ScheduleTerms,
};

fn refuse(
    problem: ProblemCode,
    reason: AddonRefusalReason,
    active: &PeriodQuote,
    activation_at: UtcTimestamp,
    activation_local: Option<DateTime>,
) -> Box<AddonProrationRefusal> {
    Box::new(AddonProrationRefusal {
        problem,
        reason,
        period_start: active.start_boundary.clone(),
        period_end: active.end_boundary.clone(),
        activation_at,
        activation_local,
        price_acceptance_deferred: true,
    })
}

/// Resolve remaining local calendar days from `activation_at` to the exclusive end of `active`.
///
/// The active [`PeriodQuote`] is borrowed immutably and never modified. On refusal, both
/// pinned boundaries are returned with `price_acceptance_deferred = true`.
pub fn remaining_calendar_days(
    terms: &ScheduleTerms,
    active: &PeriodQuote,
    activation_at: UtcTimestamp,
) -> Result<(DateTime, i64, i64, ProrationFraction), Box<AddonProrationRefusal>> {
    let zone = TimeZone::get(&terms.calendar.timezone).map_err(|_| {
        refuse(
            ProblemCode::ValidationInvalid,
            AddonRefusalReason::InvalidTimezone,
            active,
            activation_at,
            None,
        )
    })?;
    let activation_local = activation_at.inner().to_zoned(zone.clone()).datetime();
    let start_zoned = active.start_boundary.utc.inner().to_zoned(zone.clone());
    let end_zoned = active.end_boundary.utc.inner().to_zoned(zone);

    if active.start_boundary.utc.inner() >= active.end_boundary.utc.inner()
        || start_zoned.date() != active.start_boundary.resolved_local.date()
        || end_zoned.date() != active.end_boundary.resolved_local.date()
    {
        return Err(refuse(
            ProblemCode::ValidationInvalid,
            AddonRefusalReason::InvalidPeriod,
            active,
            activation_at,
            Some(activation_local),
        ));
    }

    if activation_at.inner() < active.start_boundary.utc.inner() {
        return Err(refuse(
            ProblemCode::ValidationInvalid,
            AddonRefusalReason::OutsideActivePeriod,
            active,
            activation_at,
            Some(activation_local),
        ));
    }
    if activation_at.inner() >= active.end_boundary.utc.inner() {
        return Err(refuse(
            ProblemCode::QuoteStale,
            AddonRefusalReason::OnOrAfterPeriodEnd,
            active,
            activation_at,
            Some(activation_local),
        ));
    }

    let start_date = start_zoned.date();
    let end_date = end_zoned.date();
    let activation_date = activation_local.date();
    let total_days = start_date.duration_until(end_date).as_secs() / 86_400;
    let remaining_days = activation_date.duration_until(end_date).as_secs() / 86_400;

    let fraction =
        ProrationFraction::from_ratio(remaining_days, total_days).map_err(|problem| {
            refuse(
                problem,
                AddonRefusalReason::InvalidPeriod,
                active,
                activation_at,
                Some(activation_local),
            )
        })?;
    if remaining_days <= 0 {
        return Err(refuse(
            ProblemCode::QuoteStale,
            AddonRefusalReason::OnOrAfterPeriodEnd,
            active,
            activation_at,
            Some(activation_local),
        ));
    }
    Ok((activation_local, remaining_days, total_days, fraction))
}

/// Calculate a mid-period add-on quote against an unchanged active [`PeriodQuote`].
///
/// Recurring add-on lines are prorated by `remaining_days / total_days` with line-level
/// `i128` [`RoundingMode::HalfEven`] via [`QuoteLine::compute_amount`]. Metered usage lines
/// keep `1/1` with zero proration. Any proposed negative delta against the next period is
/// rejected with both boundaries and deferred price acceptance.
pub fn quote_addon_proration(
    terms: &ScheduleTerms,
    active: &PeriodQuote,
    activation_at: UtcTimestamp,
    currency: CurrencyCode,
    lines: &[AddonLineInput],
    proposed_next_period_delta: Option<i64>,
) -> Result<AddonProrationQuote, Box<AddonProrationRefusal>> {
    let resolved = quote(terms, active.ordinal).map_err(|problem| {
        refuse(
            problem,
            AddonRefusalReason::InvalidTerms,
            active,
            activation_at,
            None,
        )
    })?;
    let (activation_local, remaining_days, total_days, fraction) =
        remaining_calendar_days(terms, active, activation_at)?;
    if resolved.service_period != active.service_period
        || resolved.start_boundary != active.start_boundary
        || resolved.end_boundary != active.end_boundary
    {
        return Err(refuse(
            ProblemCode::QuoteStale,
            AddonRefusalReason::ActivePeriodChanged,
            active,
            activation_at,
            Some(activation_local),
        ));
    }
    if proposed_next_period_delta.is_some_and(|delta| delta < 0) {
        return Err(refuse(
            ProblemCode::ValidationInvalid,
            AddonRefusalReason::NextPeriodReductionExcluded,
            active,
            activation_at,
            Some(activation_local),
        ));
    }
    if lines.is_empty() {
        return Err(refuse(
            ProblemCode::ValidationInvalid,
            AddonRefusalReason::InvalidTerms,
            active,
            activation_at,
            Some(activation_local),
        ));
    }

    let mut seen = BTreeSet::new();
    let mut priced = Vec::with_capacity(lines.len());
    let mut total = WireMoney::new(0, currency);
    for line in lines {
        if !seen.insert(line.line_ref.clone()) {
            return Err(refuse(
                ProblemCode::ValidationInvalid,
                AddonRefusalReason::InvalidTerms,
                active,
                activation_at,
                Some(activation_local),
            ));
        }
        let (numerator, denominator, revrec_policy) = match line.kind {
            AddonLineKind::RecurringAddon => {
                (remaining_days, total_days, RevRecPolicy::OverTimeDaily)
            }
            AddonLineKind::UsageMetered => (1, 1, RevRecPolicy::ConsumptionBurndown),
        };
        let quote_line = QuoteLine {
            line_ref: line.line_ref.clone(),
            base_amount: line.base_amount,
            quantity: line.quantity,
            numerator,
            denominator,
            rounding_mode: RoundingMode::HalfEven,
            amount: None,
            tax_regime: line.tax_regime.clone(),
            tax_exemption_basis: line.tax_exemption_basis.clone(),
            revrec_policy,
        };
        let amount = quote_line.compute_amount(currency).map_err(|problem| {
            refuse(
                problem,
                AddonRefusalReason::InvalidTerms,
                active,
                activation_at,
                Some(activation_local),
            )
        })?;
        total = total.checked_add(amount).map_err(|_| {
            refuse(
                ProblemCode::ValidationInvalid,
                AddonRefusalReason::InvalidTerms,
                active,
                activation_at,
                Some(activation_local),
            )
        })?;
        priced.push(PricedAddonLine {
            line_ref: line.line_ref.clone(),
            kind: line.kind,
            numerator,
            denominator,
            base_amount: line.base_amount,
            amount,
            rounding_mode: RoundingMode::HalfEven,
            revrec_policy,
        });
    }

    let mut out = AddonProrationQuote {
        component_ref: terms.component.component_ref.clone(),
        price_ref: terms.component.price.price_ref.clone(),
        price_version: terms.component.price.version,
        timezone: terms.calendar.timezone.clone(),
        activation_at,
        activation_local,
        period_start: active.start_boundary.clone(),
        period_end: active.end_boundary.clone(),
        remaining_days,
        total_days,
        fraction,
        lines: priced,
        total_amount: total,
        current_period_digest: active.digest.clone(),
        digest: String::new(),
    };
    out.digest = digest(&(terms, active.ordinal, &out), "digest").map_err(|problem| {
        refuse(
            problem,
            AddonRefusalReason::InvalidTerms,
            active,
            activation_at,
            Some(activation_local),
        )
    })?;
    Ok(out)
}

/// Evaluate an add-on strictly inside `active`, or refuse the closed period and re-read
/// the next period strictly from `next_terms` when `activation_at >= active.end_boundary.utc`.
pub fn evaluate_addon_or_next_period(
    terms: &ScheduleTerms,
    next_terms: &ScheduleTerms,
    active: &PeriodQuote,
    activation_at: UtcTimestamp,
    currency: CurrencyCode,
    lines: &[AddonLineInput],
) -> Result<AddonEvaluation, Box<AddonProrationRefusal>> {
    match quote_addon_proration(terms, active, activation_at, currency, lines, None) {
        Ok(proration) => Ok(AddonEvaluation::CurrentPeriodProration(proration)),
        Err(refused) if refused.reason == AddonRefusalReason::OnOrAfterPeriodEnd => {
            let next_ordinal = active.ordinal.checked_add(1).ok_or_else(|| {
                refuse(
                    ProblemCode::ValidationInvalid,
                    AddonRefusalReason::InvalidPeriod,
                    active,
                    activation_at,
                    refused.activation_local,
                )
            })?;
            let next_period = quote(next_terms, next_ordinal).map_err(|problem| {
                refuse(
                    problem,
                    AddonRefusalReason::InvalidTerms,
                    active,
                    activation_at,
                    refused.activation_local,
                )
            })?;
            Ok(AddonEvaluation::NextPeriodRequired(BoundaryTransition {
                refused: *refused,
                next_period,
            }))
        }
        Err(err) => Err(err),
    }
}
