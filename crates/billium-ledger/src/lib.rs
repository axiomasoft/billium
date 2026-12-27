//! Receivables, invoice lines and account-scoped ledger queries.
#![forbid(unsafe_code)]

mod adapters;
mod application;
mod domain;
mod ports;

pub use adapters::prepare_command;
pub use application::*;
pub use domain::{
    ALLOCATION_DISTRIBUTION_SCHEMA_V1, ALLOCATION_DISTRIBUTION_VERSION_V1,
    AllocationDistributionV1, AllocationLineInput, AllocationLineView, AllocationPaymentInput,
    AllocationPaymentSummary, AllocationReconciliationStatus, DistributionEvalInput,
    DistributionSplitPolicy, DuePolicy, InvoiceLineInput, InvoiceTotals, LegacyComparison,
    PaymentDecision, PaymentObservation, PaymentRevision, PaymentStatus, RefundAuthorization,
    adjusted_balance, evaluate_allocation_distribution, valid_digest,
    validate_distribution_version,
};
pub use ports::*;
