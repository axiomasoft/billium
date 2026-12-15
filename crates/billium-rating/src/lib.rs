//! Versioned commercial pricing rules and CQRS request types.
#![forbid(unsafe_code)]

mod application;
mod domain;
mod ports;

pub use application::StrategyRegistry;
pub use domain::{
    Commitment, CommitmentBasis, CommitmentScope, Decimal, IncrementMode, PriceKey, PriceQuote,
    PriceTerms, PriceVersion, PricingInput, QuantityRules, StrategyId, Tier,
};
pub use domain::{DraftQuoteInput, QuoteLine, QuoteSnapshot, QuoteState, RevRecPolicy};
pub use domain::{PublishTaxPolicyInput, TaxCorrectionPolicy, TaxPolicyHead, TaxPolicyPin};
pub use ports::{PublishPrice, QuoteCommand, QuoteOp, QuotePrice, ReadPrice, ReadQuote};
pub use ports::{PublishTaxPolicy, ReadTaxPolicy};

pub use application::{RatingEngine, rerate_usage, rerate_usage_with_tax};
pub use domain::{
    FrozenBasis, FrozenComponent, FrozenUsage, ProrationFraction, ProrationPolicy, RatedLine,
    RatedMoney, RatedResult, RatingComponent, RatingOccurrence, RatingPeriod, RatingRun,
    RoundingStage, TaxMode, TaxSnapshot, UsageRevision,
};
pub use ports::{BookRating, BookRatingInput, ReplayRating};
