use billium_core::{Money, ProblemCode, RationalRate, RoundingMode, apply_rational_rate};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

/// Commercial rounding policy for launch-delay compensation (Z66 / B4 vs L05).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelayCompensationPolicy {
    /// B4 decision is absent; automatic compensation adjustment is strictly closed.
    #[default]
    Undecided,
    /// Airesto B4 pricing rule: banker's rounding (`HalfEven`).
    PriceHalfEven,
    /// L05 managed onboarding rule: round compensation upward (`Ceil`).
    CompensationCeil,
}

impl DelayCompensationPolicy {
    /// Explicit rounding mode when a policy has been chosen; `None` while undecided.
    pub const fn rounding_mode(self) -> Option<RoundingMode> {
        match self {
            Self::Undecided => None,
            Self::PriceHalfEven => Some(RoundingMode::HalfEven),
            Self::CompensationCeil => Some(RoundingMode::Ceil),
        }
    }
}

/// Disposition chosen for an approved launch delay compensation (Z66).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelayCompensationResolution {
    /// Standalone monetary compensation without invoking the payment refund chain.
    MonetaryCredit,
    /// Service period shift; precludes any second monetary compensation.
    PeriodShift,
}

/// Input parameters for deterministic launch-delay compensation calculation (Z66).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DelayCompensationInput {
    /// Monthly/period base amount in minor units (no floats).
    pub base_amount: Money,
    /// Number of delayed days (`0 <= delayed_days <= period_days`).
    pub delayed_days: i64,
    /// Length of the billing period in days (`> 0`).
    pub period_days: i64,
    /// Explicit policy governing rounding; `Undecided` blocks automatic adjustment.
    pub policy: DelayCompensationPolicy,
    /// Whether this delay is resolved by standalone credit or period shift.
    pub resolution: DelayCompensationResolution,
    /// Contract/terms version anchor pinned with the calculation.
    pub terms_version: String,
    /// Existing period-shift reference; when set, blocks issuing a second monetary compensation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_period_shift_ref: Option<String>,
}

/// Deterministic compensation quote with explicit refund-chain decoupling.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DelayCompensationQuote {
    /// Exact compensation amount (`0` when settled by period shift).
    pub compensation: Money,
    /// Applied policy.
    pub policy: DelayCompensationPolicy,
    /// Applied rounding mode (`None` for period shift).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounding_mode: Option<RoundingMode>,
    /// Selected resolution.
    pub resolution: DelayCompensationResolution,
    /// Pinned terms version.
    pub terms_version: String,
    /// Always `false`: standalone delay compensation does not require the payment refund chain.
    pub requires_refund_chain: bool,
}

fn validate_window(
    base_amount: Money,
    delayed_days: i64,
    period_days: i64,
) -> Result<(), ProblemCode> {
    if base_amount.minor <= 0 || delayed_days < 0 || period_days <= 0 || delayed_days > period_days
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    Ok(())
}

/// Compare the two candidate rounding outcomes (`HalfEven` vs `Ceil`) without authorizing
/// automatic adjustment. Used for Z66 governance review before B4 is approved.
pub fn compare_delay_compensation_rules(
    base_amount: Money,
    delayed_days: i64,
    period_days: i64,
) -> Result<(Money, Money), ProblemCode> {
    validate_window(base_amount, delayed_days, period_days)?;
    let rate =
        RationalRate::new(delayed_days, period_days).map_err(|_| ProblemCode::ValidationInvalid)?;
    let half_even = apply_rational_rate(base_amount.minor, rate, RoundingMode::HalfEven)
        .map_err(|_| ProblemCode::ValidationInvalid)?;
    let ceil = apply_rational_rate(base_amount.minor, rate, RoundingMode::Ceil)
        .map_err(|_| ProblemCode::ValidationInvalid)?;
    Ok((
        Money::new(half_even, base_amount.currency),
        Money::new(ceil, base_amount.currency),
    ))
}

/// Evaluate a launch-delay compensation request under the Z66 / B4 gate:
/// - Period shift produces zero monetary compensation and blocks any second credit.
/// - Missing B4 policy (`Undecided`) fails closed with [`ProblemCode::PolicyUnknown`].
/// - Standalone compensation does not require the payment refund / reallocation chain.
pub fn evaluate_delay_compensation(
    input: &DelayCompensationInput,
) -> Result<DelayCompensationQuote, ProblemCode> {
    validate_window(input.base_amount, input.delayed_days, input.period_days)?;
    if !valid_reference(&input.terms_version) {
        return Err(ProblemCode::ValidationInvalid);
    }
    if let Some(shift_ref) = &input.existing_period_shift_ref
        && !valid_reference(shift_ref)
    {
        return Err(ProblemCode::ValidationInvalid);
    }

    match input.resolution {
        DelayCompensationResolution::PeriodShift => Ok(DelayCompensationQuote {
            compensation: Money::new(0, input.base_amount.currency),
            policy: input.policy,
            rounding_mode: None,
            resolution: DelayCompensationResolution::PeriodShift,
            terms_version: input.terms_version.clone(),
            requires_refund_chain: false,
        }),
        DelayCompensationResolution::MonetaryCredit => {
            if input.existing_period_shift_ref.is_some() {
                return Err(ProblemCode::IdempotencyConflict);
            }
            let mode = input
                .policy
                .rounding_mode()
                .ok_or(ProblemCode::PolicyUnknown)?;
            let rate = RationalRate::new(input.delayed_days, input.period_days)
                .map_err(|_| ProblemCode::ValidationInvalid)?;
            let minor = apply_rational_rate(input.base_amount.minor, rate, mode)
                .map_err(|_| ProblemCode::ValidationInvalid)?;
            Ok(DelayCompensationQuote {
                compensation: Money::new(minor, input.base_amount.currency),
                policy: input.policy,
                rounding_mode: Some(mode),
                resolution: DelayCompensationResolution::MonetaryCredit,
                terms_version: input.terms_version.clone(),
                requires_refund_chain: false,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use billium_core::CurrencyCode;

    #[test]
    fn delay_compensation_z66_compares_rules_gates_b4_and_blocks_double_credit_on_shift() {
        let rub = CurrencyCode::parse("RUB").expect("RUB");
        let base = Money::new(1_290_000, rub);

        let (half_even, ceil) =
            compare_delay_compensation_rules(base, 7, 31).expect("compare 7/31 of 1290000");
        assert_eq!(half_even, Money::new(291_290, rub));
        assert_eq!(ceil, Money::new(291_291, rub));

        // B4 undecided -> automatic monetary compensation closed.
        let undecided = DelayCompensationInput {
            base_amount: base,
            delayed_days: 7,
            period_days: 31,
            policy: DelayCompensationPolicy::Undecided,
            resolution: DelayCompensationResolution::MonetaryCredit,
            terms_version: "terms-b4-pending".into(),
            existing_period_shift_ref: None,
        };
        assert_eq!(
            evaluate_delay_compensation(&undecided),
            Err(ProblemCode::PolicyUnknown)
        );

        // Explicit HalfEven and Ceil rules succeed without invoking refund chain.
        let q_he = evaluate_delay_compensation(&DelayCompensationInput {
            policy: DelayCompensationPolicy::PriceHalfEven,
            terms_version: "terms-b4-half-even".into(),
            ..undecided.clone()
        })
        .expect("half even");
        assert_eq!(q_he.compensation, Money::new(291_290, rub));
        assert_eq!(q_he.rounding_mode, Some(RoundingMode::HalfEven));
        assert!(!q_he.requires_refund_chain);

        let q_ceil = evaluate_delay_compensation(&DelayCompensationInput {
            policy: DelayCompensationPolicy::CompensationCeil,
            terms_version: "terms-l05-ceil".into(),
            ..undecided.clone()
        })
        .expect("ceil");
        assert_eq!(q_ceil.compensation, Money::new(291_291, rub));
        assert_eq!(q_ceil.rounding_mode, Some(RoundingMode::Ceil));
        assert!(!q_ceil.requires_refund_chain);

        // Period shift gives 0 monetary compensation; subsequent monetary credit is blocked.
        let shifted = evaluate_delay_compensation(&DelayCompensationInput {
            policy: DelayCompensationPolicy::CompensationCeil,
            resolution: DelayCompensationResolution::PeriodShift,
            terms_version: "terms-shift-1".into(),
            existing_period_shift_ref: None,
            ..undecided.clone()
        })
        .expect("period shift");
        assert_eq!(shifted.compensation, Money::new(0, rub));
        assert_eq!(shifted.rounding_mode, None);
        assert!(!shifted.requires_refund_chain);

        assert_eq!(
            evaluate_delay_compensation(&DelayCompensationInput {
                policy: DelayCompensationPolicy::CompensationCeil,
                resolution: DelayCompensationResolution::MonetaryCredit,
                terms_version: "terms-shift-1".into(),
                existing_period_shift_ref: Some("shift-b-1".into()),
                ..undecided
            }),
            Err(ProblemCode::IdempotencyConflict)
        );
    }
}
