use super::{CurrencyCode, Money, MoneyError, RoundingMode, div_rounded};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

/// Errors for positional Hamilton allocation.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AllocationError {
    /// An allocation needs at least one recipient.
    #[error("allocation weights must be nonempty")]
    EmptyBuckets,
    /// Weights must be nonnegative even for refunds.
    #[error("negative allocation weight")]
    NegativeWeight,
    /// A positive weight is required even if the total is zero.
    #[error("sum of weights must be positive")]
    ZeroTotalWeight,
    /// The rounded target cannot be reached by floor and ceiling quotas.
    #[error("rounded target exceeds the allocation quota bounds")]
    UnreachableTarget,
    /// A share cannot be represented in signed minor units.
    #[error(transparent)]
    Money(#[from] MoneyError),
    /// A bucket reference was empty.
    #[error("allocation reference must be nonempty")]
    InvalidReference,
    /// Two buckets shared the same stable reference.
    #[error("duplicate allocation reference")]
    DuplicateReference,
    /// A bucket currency differed from the allocation total currency.
    #[error("allocation bucket currency mismatch")]
    CurrencyMismatch,
    /// Discount totals cannot be negative.
    #[error("allocation total must be nonnegative")]
    NegativeTotal,
    /// The total exceeded the sum of eligible positive remainders.
    #[error("allocation total exceeds eligible capacity")]
    ExceedsCapacity,
}

/// Hamilton largest-remainder allocation (BC-MW-14 through BC-MW-16).
pub struct MoneyAllocation;

impl MoneyAllocation {
    /// Splits the magnitude using floor quotas, awards residual units by
    /// descending remainder then ascending input index, and restores the sign.
    pub fn allocate_indexed(total: Money, weights: &[i64]) -> Result<Vec<Money>, AllocationError> {
        if weights.is_empty() {
            return Err(AllocationError::EmptyBuckets);
        }
        if weights.iter().any(|&weight| weight < 0) {
            return Err(AllocationError::NegativeWeight);
        }
        let denominator: i128 = weights.iter().copied().map(i128::from).sum();
        if denominator == 0 {
            return Err(AllocationError::ZeroTotalWeight);
        }

        let magnitude = i128::from(total.minor).abs();
        Self::allocate(
            total,
            weights.iter().map(|&weight| magnitude * i128::from(weight)),
            denominator,
        )
    }

    /// Rounds the group sum of exact nonnegative minor-unit quotas and
    /// distributes residual units by the original fractional remainders.
    pub fn allocate_quotas(
        currency: CurrencyCode,
        numerators: &[i128],
        denominator: i128,
        rounding: RoundingMode,
    ) -> Result<Vec<Money>, AllocationError> {
        if numerators.is_empty() {
            return Err(AllocationError::EmptyBuckets);
        }
        let sum = numerators.iter().try_fold(0_i128, |sum, &numerator| {
            if numerator < 0 {
                return Err(AllocationError::NegativeWeight);
            }
            sum.checked_add(numerator)
                .ok_or(AllocationError::Money(MoneyError::Overflow))
        })?;
        let minor = i64::try_from(div_rounded(sum, denominator, rounding)?)
            .map_err(|_| MoneyError::Overflow)?;
        Self::allocate(
            Money::new(minor, currency),
            numerators.iter().copied(),
            denominator,
        )
    }

    /// Allocates a nonnegative total across unique positive remainders of the
    /// same currency, breaking equal-remainder ties by ascending UTF-8 byte
    /// order of the stable reference (matching `TEXT COLLATE "C"`).
    ///
    /// Non-positive buckets are excluded and receive zero. Output entries keep
    /// the caller's input order so shares map cleanly back to display rows.
    pub fn allocate_by_ref<'a>(
        total: Money,
        buckets: &[(&'a str, Money)],
    ) -> Result<Vec<(&'a str, Money)>, AllocationError> {
        if buckets.is_empty() {
            return Err(AllocationError::EmptyBuckets);
        }
        if total.minor < 0 {
            return Err(AllocationError::NegativeTotal);
        }
        let mut seen = BTreeSet::new();
        let mut eligible = Vec::with_capacity(buckets.len());
        let mut capacity = 0_i128;
        for &(reference, amount) in buckets {
            if reference.is_empty() {
                return Err(AllocationError::InvalidReference);
            }
            if !seen.insert(reference) {
                return Err(AllocationError::DuplicateReference);
            }
            if amount.currency != total.currency {
                return Err(AllocationError::CurrencyMismatch);
            }
            if amount.minor > 0 {
                capacity = capacity
                    .checked_add(i128::from(amount.minor))
                    .ok_or(AllocationError::Money(MoneyError::Overflow))?;
                eligible.push((reference, amount.minor));
            }
        }
        if i128::from(total.minor) > capacity {
            return Err(AllocationError::ExceedsCapacity);
        }
        let zero = Money::new(0, total.currency);
        if total.minor == 0 {
            return Ok(buckets.iter().map(|&(r, _)| (r, zero)).collect());
        }
        eligible.sort_unstable_by(|a, b| a.0.cmp(b.0));
        let weights: Vec<i64> = eligible.iter().map(|&(_, weight)| weight).collect();
        let allocated = Self::allocate_indexed(total, &weights)?;
        let shares: BTreeMap<&'a str, Money> = eligible
            .into_iter()
            .map(|(reference, _)| reference)
            .zip(allocated)
            .collect();
        Ok(buckets
            .iter()
            .map(|&(reference, _)| (reference, shares.get(reference).copied().unwrap_or(zero)))
            .collect())
    }

    fn allocate(
        total: Money,
        numerators: impl ExactSizeIterator<Item = i128>,
        denominator: i128,
    ) -> Result<Vec<Money>, AllocationError> {
        let mut leftover = i128::from(total.minor).abs();
        let mut shares = Vec::with_capacity(numerators.len());
        let mut remainders = Vec::with_capacity(numerators.len());
        for (index, numerator) in numerators.enumerate() {
            let quota = numerator / denominator;
            shares.push(quota);
            let remainder = numerator % denominator;
            if remainder != 0 {
                remainders.push((Reverse(remainder), index));
            }
            leftover -= quota;
        }
        let count = usize::try_from(leftover).map_err(|_| AllocationError::UnreachableTarget)?;
        if count > remainders.len() {
            return Err(AllocationError::UnreachableTarget);
        }
        if count != 0 {
            remainders.sort_unstable();
            for &(_, index) in remainders.iter().take(count) {
                shares[index] += 1;
            }
        }
        shares
            .into_iter()
            .map(|share| {
                let signed = if total.minor < 0 { -share } else { share };
                let minor = i64::try_from(signed).map_err(|_| MoneyError::Overflow)?;
                Ok(Money::new(minor, total.currency))
            })
            .collect()
    }
}
