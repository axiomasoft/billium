//! Receivables, invoice lines and account-scoped ledger queries.
#![forbid(unsafe_code)]

mod adapters;
mod application;
mod domain;
mod ports;

pub use adapters::prepare_command;
pub use application::*;
pub use domain::{
    ALLOCATION_DISTRIBUTION_SCHEMA_V1, ALLOCATION_DISTRIBUTION_VERSION_V1, AllocationAssignment,
    AllocationDistributionV1, AllocationLineInput, AllocationLineView, AllocationPaymentInput,
    AllocationPaymentSummary, AllocationReconciliationStatus, AllocationRecord,
    AllocationRecoveryPlan, DistributionEvalInput, DistributionSplitPolicy, DuePolicy,
    InvoiceLineInput, InvoiceTotals, LegacyComparison, PaymentDecision, PaymentObservation,
    PaymentRevision, PaymentStatus, RefundAuthorization, VerifiedPostedAllocation,
    adjusted_balance, evaluate_allocation_distribution, plan_confirmed_allocation_recovery,
    valid_digest, validate_distribution_version,
};
pub use ports::*;
