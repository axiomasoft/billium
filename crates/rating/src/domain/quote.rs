use std::collections::BTreeSet;

use billium_core::{
    AllocationError, CurrencyCode, DecimalId, Money, MoneyAllocation, PrefixedUlid, ProblemCode,
    RoundingMode, UtcTimestamp, WireMoney, decimal_i64, div_rounded, scan_json_strict,
};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

const MAX_TTL_SECONDS: i64 = 86_400;

/// Revenue recognition policy tag carried per quote line.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RevRecPolicy {
    /// Immediate recognition.
    PointInTime,
    /// Daily ratable recognition.
    OverTimeDaily,
    /// Usage or prepaid burndown recognition.
    ConsumptionBurndown,
}

/// Lifecycle state of a persisted [`QuoteSnapshot`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum QuoteState {
    /// Priced draft awaiting explicit acceptance.
    Draft,
    /// Accepted against its verified `revision_digest`.
    Accepted,
    /// Booked into an immutable charge.
    Booked,
}

/// Commercial quote line (`amount` omitted on draft input, computed in `i128` on snapshot).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteLine {
    /// Unique line identifier within the quote.
    pub line_ref: String,
    /// Base unit amount in exact minor units.
    pub base_amount: WireMoney,
    /// Positive integer quantity applied before line-level rounding.
    #[serde(with = "decimal_i64")]
    pub quantity: i64,
    /// Non-negative proration numerator.
    #[serde(with = "decimal_i64")]
    pub numerator: i64,
    /// Strictly positive proration denominator.
    #[serde(with = "decimal_i64")]
    pub denominator: i64,
    /// Explicit rounding policy (must be [`RoundingMode::HalfEven`]).
    pub rounding_mode: RoundingMode,
    /// Computed exact line amount rounded via `i128` arithmetic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<WireMoney>,
    /// Opaque catalog tax regime token.
    pub tax_regime: String,
    /// Optional opaque exemption basis token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tax_exemption_basis: Option<String>,
    /// Revenue recognition policy for this separate line.
    pub revrec_policy: RevRecPolicy,
}

impl QuoteLine {
    /// Computes the exact line amount in `i128` using line-level `div_rounded`.
    pub fn compute_amount(&self, currency: CurrencyCode) -> Result<WireMoney, ProblemCode> {
        let inv = ProblemCode::ValidationInvalid;
        let basis_ok = self
            .tax_exemption_basis
            .as_deref()
            .is_none_or(valid_reference);
        let ok = valid_reference(&self.line_ref) && valid_reference(&self.tax_regime) && basis_ok;
        if !ok
            || self.quantity <= 0
            || self.numerator < 0
            || self.denominator <= 0
            || self.rounding_mode != RoundingMode::HalfEven
        {
            return Err(inv);
        }
        if self.base_amount.currency != currency {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }
        let exact = i128::from(self.base_amount.minor)
            .checked_mul(i128::from(self.quantity))
            .and_then(|v| v.checked_mul(i128::from(self.numerator)))
            .ok_or(inv)?;
        let rounded = div_rounded(exact, i128::from(self.denominator), RoundingMode::HalfEven)
            .map_err(|_| inv)?;
        let minor = i64::try_from(rounded).map_err(|_| inv)?;
        Ok(WireMoney::new(minor, currency))
    }
}

/// Request payload for drafting a quote snapshot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftQuoteInput {
    /// Billing account owning the quote.
    pub billing_account_ref: String,
    /// Opaque commercial source revision pinned by this snapshot.
    pub source_revision: String,
    /// Settlement currency shared across all quote lines.
    pub currency: CurrencyCode,
    /// Inclusive period start (UTC `Z`).
    pub period_start: UtcTimestamp,
    /// Exclusive period end (UTC `Z`).
    pub period_end: UtcTimestamp,
    /// Separate priced lines (`amount` must be omitted on draft input).
    pub lines: Vec<QuoteLine>,
    /// Optional snapshot TTL in seconds (`1..=86400`; default 24h).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<DecimalId>,
}

/// Immutable commercial quote snapshot across `Draft -> Accepted -> Booked`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteSnapshot {
    /// Prefixed quote ULID (`qte_...`).
    pub quote_id: PrefixedUlid,
    /// Seller owning this quote.
    pub seller_ref: String,
    /// Environment scope.
    pub environment: String,
    /// Billing account receiving the charge.
    pub billing_account_ref: String,
    /// Pinned source revision; drift invalidates acceptance regardless of TTL.
    pub source_revision: String,
    /// Current lifecycle state.
    pub state: QuoteState,
    /// Settlement currency.
    pub currency: CurrencyCode,
    /// Inclusive period start.
    pub period_start: UtcTimestamp,
    /// Exclusive period end.
    pub period_end: UtcTimestamp,
    /// Creation timestamp.
    pub created_at: UtcTimestamp,
    /// Expiry timestamp (max 24h from creation).
    pub expires_at: UtcTimestamp,
    /// Acceptance timestamp once `Accepted` or `Booked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_at: Option<UtcTimestamp>,
    /// Booking timestamp once `Booked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub booked_at: Option<UtcTimestamp>,
    /// Immutable booked charge identifier (`chg_...`) once `Booked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charge_id: Option<PrefixedUlid>,
    /// Separate priced lines.
    pub lines: Vec<QuoteLine>,
    /// Exact sum of all line amounts.
    pub total_amount: WireMoney,
    /// Immutable RFC 8785 JCS SHA-256 digest of the commercial basis.
    pub revision_digest: String,
}

impl QuoteSnapshot {
    /// Validates and prices a new draft quote snapshot deterministically.
    pub fn draft(
        quote_id: PrefixedUlid,
        seller_ref: String,
        environment: String,
        created_at: UtcTimestamp,
        input: DraftQuoteInput,
    ) -> Result<Self, ProblemCode> {
        let inv = ProblemCode::ValidationInvalid;
        let ttl = input.ttl_seconds.map_or(MAX_TTL_SECONDS, DecimalId::get);
        let refs_ok = valid_reference(&seller_ref)
            && valid_reference(&environment)
            && valid_reference(&input.billing_account_ref)
            && valid_reference(&input.source_revision);
        if quote_id.prefix() != "qte"
            || !refs_ok
            || input.lines.is_empty()
            || input.period_start.inner() >= input.period_end.inner()
            || !(1..=MAX_TTL_SECONDS).contains(&ttl)
        {
            return Err(inv);
        }
        let secs = u64::try_from(ttl).map_err(|_| inv)?;
        let dur = std::time::Duration::from_secs(secs);
        let exp = created_at.inner().checked_add(dur).map_err(|_| inv)?;
        let expires_at = format!("{exp:.6}").parse().map_err(|_| inv)?;
        let (mut seen, mut lines) = (BTreeSet::new(), Vec::new());
        let mut total = WireMoney::new(0, input.currency);
        for mut line in input.lines {
            if line.amount.is_some() || !seen.insert(line.line_ref.clone()) {
                return Err(inv);
            }
            let amount = line.compute_amount(input.currency)?;
            total = total.checked_add(amount).map_err(|_| inv)?;
            line.amount = Some(amount);
            lines.push(line);
        }
        let mut snap = Self {
            quote_id,
            seller_ref,
            environment,
            billing_account_ref: input.billing_account_ref,
            source_revision: input.source_revision,
            state: QuoteState::Draft,
            currency: input.currency,
            period_start: input.period_start,
            period_end: input.period_end,
            created_at,
            expires_at,
            accepted_at: None,
            booked_at: None,
            charge_id: None,
            lines,
            total_amount: total,
            revision_digest: String::new(),
        };
        snap.revision_digest = snap.compute_revision_digest()?;
        Ok(snap)
    }

    /// Computes the canonical RFC 8785 JCS SHA-256 digest of the immutable quote basis.
    pub fn compute_revision_digest(&self) -> Result<String, ProblemCode> {
        let inv = ProblemCode::ValidationInvalid;
        let mut val = serde_json::to_value(self).map_err(|_| inv)?;
        if let Some(o) = val.as_object_mut() {
            for k in "quote_id state created_at accepted_at booked_at charge_id revision_digest"
                .split_whitespace()
            {
                o.remove(k);
            }
        }
        let bytes = serde_json::to_vec(&val).map_err(|_| inv)?;
        scan_json_strict(&bytes)
            .and_then(|d| d.envelope_digest("revision_digest"))
            .map_err(|_| inv)
    }

    /// Recomputes every line in `i128` and verifies the immutable `revision_digest`.
    pub fn verify_integrity(&self) -> Result<(), ProblemCode> {
        let stale = ProblemCode::QuoteStale;
        let mut total = WireMoney::new(0, self.currency);
        for line in &self.lines {
            let expected = line.compute_amount(self.currency)?;
            if line.amount != Some(expected) {
                return Err(stale);
            }
            total = total.checked_add(expected).map_err(|_| stale)?;
        }
        if total != self.total_amount || self.compute_revision_digest()? != self.revision_digest {
            return Err(stale);
        }
        Ok(())
    }

    /// Allocates a nonnegative discount across eligible positive quote lines
    /// independently of display order using [`MoneyAllocation::allocate_by_ref`].
    ///
    /// Lines absent from `eligible_refs` or with non-positive amounts receive
    /// zero. Duplicate references, currency mismatches, tampered line amounts,
    /// negative discounts, and totals exceeding eligible capacity are rejected.
    /// Returned shares preserve `self.lines` order and leave `self` unchanged.
    pub fn allocate_discount(
        &self,
        discount: WireMoney,
        eligible_refs: &BTreeSet<String>,
    ) -> Result<Vec<(String, WireMoney)>, ProblemCode> {
        if discount.currency != self.currency {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }
        if self.lines.is_empty() {
            return Err(ProblemCode::ValidationInvalid);
        }
        self.verify_integrity()?;
        let zero = Money::new(0, self.currency);
        let mut buckets = Vec::with_capacity(self.lines.len());
        for line in &self.lines {
            let computed = line.amount.ok_or(ProblemCode::QuoteStale)?;
            let capacity = if eligible_refs.contains(&line.line_ref) && computed.minor > 0 {
                Money::new(computed.minor, self.currency)
            } else {
                zero
            };
            buckets.push((line.line_ref.as_str(), capacity));
        }
        let shares = MoneyAllocation::allocate_by_ref(
            Money::new(discount.minor, discount.currency),
            &buckets,
        )
        .map_err(|err| match err {
            AllocationError::CurrencyMismatch => ProblemCode::MoneyCurrencyMismatch,
            _ => ProblemCode::ValidationInvalid,
        })?;
        Ok(shares
            .into_iter()
            .map(|(line_ref, share)| {
                (
                    line_ref.to_owned(),
                    WireMoney::new(share.minor, share.currency),
                )
            })
            .collect())
    }
}
