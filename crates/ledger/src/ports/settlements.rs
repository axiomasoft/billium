use billium_core::Money;
use serde::{Deserialize, Serialize};

use crate::DistributionSplitPolicy;

/// Query the versioned allocation distribution for an invoice and its payment basis.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadAllocationDistribution {
    /// Required contract version (`"v1"`). Unknown versions are rejected.
    pub contract_version: String,
    /// Billing account owning the invoice.
    pub billing_account_ref: String,
    /// Invoice business reference.
    pub invoice_ref: String,
    /// Optional executor authority filter when disambiguating multiple payments.
    pub source_authority: Option<String>,
    /// Optional external operation filter when disambiguating multiple payments.
    pub operation_ref: Option<String>,
    /// Optional split policy override (never loosens the stored contract binding).
    pub split_policy: Option<DistributionSplitPolicy>,
}

/// Query a charge by its immutable executor binding.
pub struct ReadPaymentStatus {
    /// Source executor.
    pub source_authority: String,
    /// Original payment operation.
    pub operation_ref: String,
}

/// Read original business receipts for one observed operation.
pub struct AllocationByOperation(pub ReadPaymentStatus);

/// Verify a single stored allocation entry by its `allocation_ref` or canonical `entry_ref`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadAllocationByRef {
    /// Billing account owning the allocation.
    pub billing_account_ref: String,
    /// Raw `allocation_ref` or canonical `allocation:<allocation_ref>` entry reference.
    pub allocation_ref: String,
}

/// Evaluate a refund on the same snapshot used for payment status.
pub struct ReadRefundAuthorization {
    /// Bound charge.
    pub payment: ReadPaymentStatus,
    /// None evaluates refunding all normal capacity.
    pub requested: Option<Money>,
}

/// The collection owner's participant in a no-effect closure. Implementations lock the step,
/// verify its authorization, revision and evidence, and reject a committed permit or any
/// pending, unknown or sent effect. The lock is held by the ledger's financial root until commit.
pub trait NoEffectVerifier<Tx>: Send + Sync {
    /// Attest the exact requested proof while borrowing the active root transaction.
    fn verify<'a>(
        &'a self,
        tx: &'a mut Tx,
        root: &'a billium_core::PrefixedUlid,
        closure: &'a crate::CloseSettlementIntent,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), billium_core::ProblemCode>> + Send + 'a>,
    >;
}
