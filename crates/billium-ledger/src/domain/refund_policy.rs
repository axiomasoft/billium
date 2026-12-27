use std::collections::BTreeSet;

use billium_core::ProblemCode;
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

use crate::ReallocationMode;

/// Currently active executor policy releasing allocations LIFO by `posted_seq DESC`.
pub const REFUND_POLICY_LEGACY_V1: &str = "refund/1";

/// Proposed L09 policy allocating refunds proportionally over remaining line capacities.
pub const REFUND_POLICY_L09_PROPORTIONAL_V1: &str = "l09_proportional_remaining/1";

/// Order in which confirmed allocations are released during a refund.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefundReleaseOrder {
    /// Release active placements in reverse posting order (`posted_seq DESC`).
    LifoPostedSeqDesc,
    /// Allocate across remaining E48 line capacities via Hamilton largest-remainder,
    /// ordered by ascending UTF-8 `obligation_ref`.
    ProportionalRemainingByStableRef,
}

/// How unallocated (free) payment funds are treated during a refund.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefundUnallocatedHandling {
    /// Only `excess = allocated - (captured - refunded)` is released; free funds stay spendable.
    ExcessOnlyFreeCashIntact,
    /// Refund capacity is tracked strictly over confirmed E48 line allocations.
    LineCapacityOnly,
}

/// Whether a refund policy supports restricting release to specific target lines.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefundTargetSupport {
    /// Payment-wide release only; targeted line selection is rejected before dispatch.
    Unsupported,
    /// Caller may restrict release to an explicit non-empty set of `obligation_ref`s.
    SelectedLines,
}

/// Governance status of a refund policy relative to the live executor.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefundApprovalStatus {
    /// Approved for execution on legacy and compatible payments.
    ApprovedExecutor,
    /// Awaiting joint commercial and Billium approval before automatic execution.
    AwaitingDecision,
}

/// Machine-readable payment terms describing a refund allocation policy.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RefundPolicyTerms {
    /// Canonical policy version (`refund/1` or `l09_proportional_remaining/1`).
    pub policy_version: String,
    /// Whether this policy is approved for automatic execution by the ledger.
    pub approval_status: RefundApprovalStatus,
    /// Allocation release ordering rule.
    pub release_order: RefundReleaseOrder,
    /// Treatment of unallocated (free) cash on the payment.
    pub unallocated_handling: RefundUnallocatedHandling,
    /// Whether explicit target-line selection is supported.
    pub target_support: RefundTargetSupport,
    /// Canonical linkage fields retained between payment, allocation, and refund reversal.
    pub source_linkage: Vec<String>,
    /// Allowed dispositions for debt reopened by a confirmed refund.
    pub reopened_debt_modes: Vec<ReallocationMode>,
    /// True when `ReallocationMode::CreditNote` requires every released line to be on an issued invoice.
    pub credit_note_requires_issued_invoice: bool,
    /// True only when the executor is approved to guarantee customer-promised per-line shares.
    pub supports_automatic_promised_split: bool,
}

impl RefundPolicyTerms {
    /// Live `refund/1` contract terms matching `billium-store-pg` (`ORDER BY posted_seq DESC`).
    pub fn legacy_refund_v1() -> Self {
        Self {
            policy_version: REFUND_POLICY_LEGACY_V1.into(),
            approval_status: RefundApprovalStatus::ApprovedExecutor,
            release_order: RefundReleaseOrder::LifoPostedSeqDesc,
            unallocated_handling: RefundUnallocatedHandling::ExcessOnlyFreeCashIntact,
            target_support: RefundTargetSupport::Unsupported,
            source_linkage: vec![
                "sourceAuthority".into(),
                "paymentRef".into(),
                "refundedMinor".into(),
                "entryRef".into(),
                "reversesId".into(),
                "obligationRef".into(),
                "basisRef".into(),
                "postedSeq".into(),
            ],
            reopened_debt_modes: vec![ReallocationMode::Reversal, ReallocationMode::CreditNote],
            credit_note_requires_issued_invoice: true,
            supports_automatic_promised_split: false,
        }
    }

    /// Candidate L09 contract terms matching pure-domain E51a (`billium-execution`).
    pub fn l09_proportional_remaining_v1() -> Self {
        Self {
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            approval_status: RefundApprovalStatus::AwaitingDecision,
            release_order: RefundReleaseOrder::ProportionalRemainingByStableRef,
            unallocated_handling: RefundUnallocatedHandling::LineCapacityOnly,
            target_support: RefundTargetSupport::SelectedLines,
            source_linkage: vec![
                "operationRef".into(),
                "obligationRef".into(),
                "originalDistribution".into(),
                "refundAdjustment".into(),
            ],
            reopened_debt_modes: vec![ReallocationMode::Reversal, ReallocationMode::CreditNote],
            credit_note_requires_issued_invoice: true,
            supports_automatic_promised_split: false,
        }
    }

    /// Look up known policy terms by canonical version string.
    pub fn for_version(version: &str) -> Result<Self, ProblemCode> {
        match version {
            REFUND_POLICY_LEGACY_V1 => Ok(Self::legacy_refund_v1()),
            REFUND_POLICY_L09_PROPORTIONAL_V1 => Ok(Self::l09_proportional_remaining_v1()),
            _ => Err(ProblemCode::PolicyUnknown),
        }
    }

    /// True iff this policy preserves legacy single-rule payment reading without migration.
    pub fn allows_legacy_read(&self) -> bool {
        self.policy_version == REFUND_POLICY_LEGACY_V1
    }
}

/// Validate a refund reallocation request against the active ledger executor (`refund/1`).
///
/// Fails closed without silent fallback:
/// - Any policy other than `refund/1` (including `l09_proportional_remaining/1`) returns `PolicyUnknown`.
/// - Any targeted line selection is rejected with `ValidationInvalid` because `refund/1` is payment-wide LIFO.
pub fn validate_executor_refund_policy(
    policy_version: &str,
    target_obligation_refs: Option<&[String]>,
) -> Result<(), ProblemCode> {
    if policy_version != REFUND_POLICY_LEGACY_V1 {
        return Err(ProblemCode::PolicyUnknown);
    }
    if target_obligation_refs.is_some() {
        return Err(ProblemCode::ValidationInvalid);
    }
    Ok(())
}

/// Verify that a contract's promised refund policy matches the executor's approved rule.
///
/// Prevents silent transitions between `refund/1` and `l09_proportional_remaining/1`,
/// blocks unapproved policies before dispatch, and rejects unsupported target scopes.
pub fn verify_refund_policy_compatibility(
    contract_policy_version: &str,
    executor_policy_version: &str,
    target_obligation_refs: Option<&[String]>,
) -> Result<RefundPolicyTerms, ProblemCode> {
    let contract = RefundPolicyTerms::for_version(contract_policy_version)?;
    let executor = RefundPolicyTerms::for_version(executor_policy_version)?;
    if contract.policy_version != executor.policy_version
        || executor.approval_status != RefundApprovalStatus::ApprovedExecutor
    {
        return Err(ProblemCode::PolicyUnknown);
    }
    if let Some(refs) = target_obligation_refs {
        if executor.target_support == RefundTargetSupport::Unsupported {
            return Err(ProblemCode::ValidationInvalid);
        }
        if refs.is_empty() {
            return Err(ProblemCode::ValidationInvalid);
        }
        let mut seen = BTreeSet::new();
        for obl in refs {
            if !valid_reference(obl) || !seen.insert(obl.as_str()) {
                return Err(ProblemCode::ValidationInvalid);
            }
        }
    }
    Ok(executor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_and_l09_terms_capture_divergent_rules_and_approval_gate() {
        let legacy = RefundPolicyTerms::for_version(REFUND_POLICY_LEGACY_V1).expect("refund/1");
        assert_eq!(
            legacy.approval_status,
            RefundApprovalStatus::ApprovedExecutor
        );
        assert_eq!(legacy.release_order, RefundReleaseOrder::LifoPostedSeqDesc);
        assert_eq!(
            legacy.unallocated_handling,
            RefundUnallocatedHandling::ExcessOnlyFreeCashIntact
        );
        assert_eq!(legacy.target_support, RefundTargetSupport::Unsupported);
        assert!(legacy.allows_legacy_read());
        assert!(legacy.credit_note_requires_issued_invoice);
        assert!(!legacy.supports_automatic_promised_split);
        assert_eq!(
            legacy.reopened_debt_modes,
            vec![ReallocationMode::Reversal, ReallocationMode::CreditNote]
        );

        let l09 = RefundPolicyTerms::for_version(REFUND_POLICY_L09_PROPORTIONAL_V1).expect("l09");
        assert_eq!(l09.approval_status, RefundApprovalStatus::AwaitingDecision);
        assert_eq!(
            l09.release_order,
            RefundReleaseOrder::ProportionalRemainingByStableRef
        );
        assert_eq!(
            l09.unallocated_handling,
            RefundUnallocatedHandling::LineCapacityOnly
        );
        assert_eq!(l09.target_support, RefundTargetSupport::SelectedLines);
        assert!(!l09.allows_legacy_read());
        assert!(!l09.supports_automatic_promised_split);

        for unknown in ["", "refund/9", "pro_rata_open/1"] {
            assert_eq!(
                RefundPolicyTerms::for_version(unknown),
                Err(ProblemCode::PolicyUnknown)
            );
        }
    }

    #[test]
    fn guards_block_silent_fallback_unapproved_policy_and_targeted_refund_on_legacy() {
        let target_b = vec!["obl-b".to_owned()];
        assert_eq!(
            validate_executor_refund_policy(REFUND_POLICY_LEGACY_V1, None),
            Ok(())
        );
        assert_eq!(
            validate_executor_refund_policy(REFUND_POLICY_L09_PROPORTIONAL_V1, None),
            Err(ProblemCode::PolicyUnknown)
        );
        assert_eq!(
            validate_executor_refund_policy("refund/9", None),
            Err(ProblemCode::PolicyUnknown)
        );
        assert_eq!(
            validate_executor_refund_policy(REFUND_POLICY_LEGACY_V1, Some(&target_b)),
            Err(ProblemCode::ValidationInvalid)
        );
        assert_eq!(
            validate_executor_refund_policy(REFUND_POLICY_LEGACY_V1, Some(&[])),
            Err(ProblemCode::ValidationInvalid)
        );

        // Matching approved legacy pair passes.
        let matched = verify_refund_policy_compatibility(
            REFUND_POLICY_LEGACY_V1,
            REFUND_POLICY_LEGACY_V1,
            None,
        )
        .expect("compatible");
        assert_eq!(matched.policy_version, REFUND_POLICY_LEGACY_V1);

        // Any mismatch or awaiting-decision policy fails closed with no fallback.
        for (contract, executor) in [
            (REFUND_POLICY_L09_PROPORTIONAL_V1, REFUND_POLICY_LEGACY_V1),
            (REFUND_POLICY_LEGACY_V1, REFUND_POLICY_L09_PROPORTIONAL_V1),
            (
                REFUND_POLICY_L09_PROPORTIONAL_V1,
                REFUND_POLICY_L09_PROPORTIONAL_V1,
            ),
            ("refund/2", REFUND_POLICY_LEGACY_V1),
        ] {
            assert_eq!(
                verify_refund_policy_compatibility(contract, executor, None),
                Err(ProblemCode::PolicyUnknown)
            );
        }
        assert_eq!(
            verify_refund_policy_compatibility(
                REFUND_POLICY_LEGACY_V1,
                REFUND_POLICY_LEGACY_V1,
                Some(&target_b),
            ),
            Err(ProblemCode::ValidationInvalid)
        );
    }

    #[test]
    fn policy_terms_json_roundtrip_is_strict() {
        let terms = RefundPolicyTerms::legacy_refund_v1();
        let json = serde_json::to_string(&terms).expect("serialize");
        let decoded: RefundPolicyTerms = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, terms);

        let with_extra = format!("{},\"extra\":true}}", &json[..json.len() - 1]);
        assert!(serde_json::from_str::<RefundPolicyTerms>(&with_extra).is_err());
    }
}
