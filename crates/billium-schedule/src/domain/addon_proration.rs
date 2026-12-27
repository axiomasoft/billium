use std::fmt;

use billium_core::{DecimalId, ProblemCode, RoundingMode, UtcTimestamp, WireMoney};
use billium_rating::{ProrationFraction, RevRecPolicy};
use jiff::civil::DateTime;
use serde::{Deserialize, Serialize};

use super::{Boundary, PeriodQuote};

/// Machine-readable reason why a mid-period add-on calculation was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddonRefusalReason {
    /// Activation instant precedes the pinned active period start.
    OutsideActivePeriod,
    /// Activation instant is on or after the exclusive period end; re-read the next period.
    OnOrAfterPeriodEnd,
    /// Terms no longer match the pinned active period boundaries or component.
    ActivePeriodChanged,
    /// Contract timezone is not a valid IANA identifier.
    InvalidTimezone,
    /// Period boundaries are inconsistent or non-positive.
    InvalidPeriod,
    /// Next-period reduction is excluded from mid-period add-on quotes.
    NextPeriodReductionExcluded,
    /// Commercial line or terms validation failed.
    InvalidTerms,
}

/// Refusal preserving both pinned boundaries and explicitly deferring new price acceptance.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddonProrationRefusal {
    /// Billium problem code.
    pub problem: ProblemCode,
    /// Specific refusal reason.
    pub reason: AddonRefusalReason,
    /// Pinned inclusive start boundary of the active period.
    pub period_start: Boundary,
    /// Pinned exclusive end boundary of the active period.
    pub period_end: Boundary,
    /// Requested activation instant in UTC.
    pub activation_at: UtcTimestamp,
    /// Requested activation mapped to contract local time when the timezone is valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_local: Option<DateTime>,
    /// Always `true`: acceptance of any new price is deferred until boundaries are reconciled.
    pub price_acceptance_deferred: bool,
}

impl fmt::Display for AddonProrationRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} [{}, {}) at {} (price_acceptance_deferred={})",
            self.reason,
            self.period_start.utc,
            self.period_end.utc,
            self.activation_at,
            self.price_acceptance_deferred,
        )
    }
}

impl std::error::Error for AddonProrationRefusal {}

/// Commercial classification controlling whether an add-on line is prorated.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddonLineKind {
    /// Recurring seat/module charge prorated by remaining local calendar days.
    RecurringAddon,
    /// Metered usage charge excluded from proration (`1/1`).
    UsageMetered,
}

/// Input line for mid-period add-on proration without mutating the current period.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddonLineInput {
    /// Unique line identifier within the add-on quote.
    pub line_ref: String,
    /// Recurring add-on (prorated) or metered usage (unprorated).
    pub kind: AddonLineKind,
    /// Base unit amount in exact minor units.
    pub base_amount: WireMoney,
    /// Positive integer quantity applied before line-level rounding.
    #[serde(with = "billium_core::decimal_i64")]
    pub quantity: i64,
    /// Opaque catalog tax regime token.
    pub tax_regime: String,
    /// Optional opaque exemption basis token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tax_exemption_basis: Option<String>,
}

/// Priced add-on line exposing the exact rational numerator and denominator.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PricedAddonLine {
    /// Unique line identifier within the add-on quote.
    pub line_ref: String,
    /// Line classification.
    pub kind: AddonLineKind,
    /// Exact numerator (`remaining_days` for recurring, `1` for usage).
    #[serde(with = "billium_core::decimal_i64")]
    pub numerator: i64,
    /// Exact positive denominator (`total_days` for recurring, `1` for usage).
    #[serde(with = "billium_core::decimal_i64")]
    pub denominator: i64,
    /// Base unit amount in minor units.
    pub base_amount: WireMoney,
    /// Exact line-rounded amount computed via `i128` arithmetic.
    pub amount: WireMoney,
    /// Explicit rounding policy applied to this line.
    pub rounding_mode: RoundingMode,
    /// Revenue recognition policy carried by this line.
    pub revrec_policy: RevRecPolicy,
}

/// Immutable result of computing remaining days for a mid-period add-on.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddonProrationQuote {
    /// Commercial component identity.
    pub component_ref: String,
    /// Pinned price reference from the active schedule terms.
    pub price_ref: String,
    /// Pinned price edition from the active schedule terms.
    pub price_version: DecimalId,
    /// Contract IANA time zone.
    pub timezone: String,
    /// Requested activation instant (UTC `Z`).
    pub activation_at: UtcTimestamp,
    /// Activation mapped into the contract time zone.
    pub activation_local: DateTime,
    /// Unchanged inclusive start boundary of the active period.
    pub period_start: Boundary,
    /// Unchanged exclusive end boundary of the active period.
    pub period_end: Boundary,
    /// Remaining local calendar days from activation date to exclusive end date.
    #[serde(with = "billium_core::decimal_i64")]
    pub remaining_days: i64,
    /// Total local calendar days in the active period.
    #[serde(with = "billium_core::decimal_i64")]
    pub total_days: i64,
    /// Exact rational fraction (`remaining_days / total_days`).
    pub fraction: ProrationFraction,
    /// Separate priced lines (recurring prorated, usage unprorated).
    pub lines: Vec<PricedAddonLine>,
    /// Exact sum of all priced line amounts.
    pub total_amount: WireMoney,
    /// Unchanged canonical digest of the active [`PeriodQuote`].
    pub current_period_digest: String,
    /// Canonical RFC 8785 JCS SHA-256 digest of this add-on quote.
    pub digest: String,
}

/// Outcome when activation falls on or after the exclusive end of the active period.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoundaryTransition {
    /// Refusal for the closed period carrying both boundaries and deferred price acceptance.
    pub refused: AddonProrationRefusal,
    /// Next period quote freshly resolved from the next-period terms.
    pub next_period: PeriodQuote,
}

/// Result of evaluating an add-on against the current period or crossing into the next period.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "outcome",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum AddonEvaluation {
    /// Activation lies strictly inside the active period.
    CurrentPeriodProration(AddonProrationQuote),
    /// Activation reached the boundary; old price is deferred and next period is re-read.
    NextPeriodRequired(BoundaryTransition),
}
