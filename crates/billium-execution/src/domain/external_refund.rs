use billium_core::{Money, PrefixedUlid, ProblemCode};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

use crate::{
    AttemptState, ExecutionCommand, ProviderOutcome, RefundAllocationPlan, RefundHoldRecord,
    RefundTarget,
};

/// Command payload to execute or reconcile a single external refund bound to an E51b hold
/// and the original payment's frozen reservation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExternalRefundRequest {
    /// Original payment's frozen reservation (original payment method, merchant, credentials).
    pub reservation_ref: PrefixedUlid,
    /// Trusted source authority owning the observed payment and E51b hold.
    pub source_authority: String,
    /// Original observed payment reference (must match reservation's root operation).
    pub payment_ref: String,
    /// Stable refund operation / idempotency key (must match the E51b hold).
    pub operation_ref: String,
    /// Canonical E51d refund policy version (`refund/1` or `l09_proportional_remaining/1`).
    pub policy_version: String,
    /// Positive refund amount matching the E51b hold.
    pub amount: Money,
    /// Canonical target scope matching the E51b hold.
    #[serde(default)]
    pub target: RefundTarget,
    /// Optional pin to the exact E51b hold identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_hold_id: Option<PrefixedUlid>,
}

impl ExternalRefundRequest {
    /// Validate wire fields before acquiring locks or contacting any provider.
    pub fn validate(&self) -> Result<(), ProblemCode> {
        if self.reservation_ref.prefix() != "exe"
            || self.amount.minor <= 0
            || ![
                self.source_authority.as_str(),
                self.payment_ref.as_str(),
                self.operation_ref.as_str(),
            ]
            .into_iter()
            .all(valid_reference)
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        if let Some(hold_id) = &self.expected_hold_id
            && hold_id.prefix() != "rhd"
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(())
    }
}

/// Dispatch or reconcile a single external refund using distinct start and outcome command IDs.
pub struct DispatchExternalRefund {
    /// Command starting or locating the single provider refund attempt.
    pub command: ExecutionCommand<ExternalRefundRequest>,
    /// Distinct command identity for durably recording the provider outcome and settling the hold.
    pub outcome_id: PrefixedUlid,
}

/// Read-only query for an external refund's hold, provider attempt, and unallocated balance status.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadExternalRefund {
    /// Trusted source authority owning the observed payment.
    pub source_authority: String,
    /// Original observed payment reference.
    pub payment_ref: String,
    /// Stable refund operation / idempotency key.
    pub operation_ref: String,
}

impl ReadExternalRefund {
    /// Validate query identifiers before opening a read transaction.
    pub fn validate(&self) -> Result<(), ProblemCode> {
        if ![
            self.source_authority.as_str(),
            self.payment_ref.as_str(),
            self.operation_ref.as_str(),
        ]
        .into_iter()
        .all(valid_reference)
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(())
    }
}

/// Definitive single result of an external refund attempt after durable persistence.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalRefundOutcome {
    /// Single provider idempotency key bound to the original reservation.
    pub attempt_ref: PrefixedUlid,
    /// Linked E51b refund hold identifier.
    pub hold_id: PrefixedUlid,
    /// Original payment reservation identifier.
    pub reservation_ref: PrefixedUlid,
    /// Trusted source authority owning the observed payment.
    pub source_authority: String,
    /// Original observed payment reference.
    pub payment_ref: String,
    /// Stable refund operation key.
    pub operation_ref: String,
    /// Canonical E51d refund policy version enforced at dispatch.
    pub policy_version: String,
    /// Requested refund amount.
    pub amount: Money,
    /// Definitive provider outcome (`confirmed` or `declined`).
    pub outcome: ProviderOutcome,
    /// Settled E51b hold state matching `outcome`.
    pub hold_state: AttemptState,
    /// Frozen per-line breakdown from the E51b hold.
    pub plan: RefundAllocationPlan,
    /// True when the payment has no line allocations (Z62 unallocated payment series).
    pub unallocated_payment: bool,
    /// Remaining free refundable payment balance after this outcome.
    pub free_remaining_after: Money,
    /// True when this result was obtained via executor lookup (`find`) rather than fresh `perform`.
    pub reconciled_via_lookup: bool,
}

/// Read-only view of a refund hold and its external provider attempt.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalRefundView {
    /// Linked E51b refund hold record.
    pub hold: RefundHoldRecord,
    /// Single provider attempt key if dispatch was started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_ref: Option<PrefixedUlid>,
    /// Recorded provider outcome if definitively settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_outcome: Option<ProviderOutcome>,
    /// True when the payment has no line allocations (Z62 unallocated payment series).
    pub unallocated_payment: bool,
    /// True when at least one obligation allocation exists on this payment.
    pub has_issuance: bool,
    /// Remaining free refundable payment balance.
    pub free_remaining: Money,
    /// True when an in-flight attempt can be reconciled via executor lookup (`find`).
    pub can_reconcile: bool,
    /// False when rollback mode has disabled new outbound refund dispatches.
    pub new_dispatch_enabled: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use billium_platform::JsonObject;

    fn rub(minor: i64) -> Money {
        Money::new(minor, "RUB".parse().expect("RUB"))
    }

    #[test]
    fn external_refund_request_validates_prefixes_and_denies_unknown_fields() {
        let exe = PrefixedUlid::from_parts("exe", 0, 0, 1).expect("exe");
        let rhd = PrefixedUlid::from_parts("rhd", 0, 0, 2).expect("rhd");
        let req = ExternalRefundRequest {
            reservation_ref: exe.clone(),
            source_authority: "exec-1".into(),
            payment_ref: "op-q8".into(),
            operation_ref: "ref-1".into(),
            policy_version: "refund/1".into(),
            amount: rub(10_500),
            target: RefundTarget::AllEligible,
            expected_hold_id: Some(rhd),
        };
        assert_eq!(req.validate(), Ok(()));

        let encoded = JsonObject::encode(&req).expect("encode");
        let decoded: ExternalRefundRequest = encoded.decode().expect("decode");
        assert_eq!(decoded, req);

        let raw = encoded.canonical().expect("canonical");
        let with_extra = format!("{},\"extra\":1}}", &raw[..raw.len() - 1]);
        let obj = JsonObject::parse(with_extra.as_bytes()).expect("parse");
        assert!(obj.decode::<ExternalRefundRequest>().is_err());

        let bad_prefix = ExternalRefundRequest {
            reservation_ref: PrefixedUlid::from_parts("cmd", 0, 0, 3).expect("cmd"),
            ..req.clone()
        };
        assert_eq!(bad_prefix.validate(), Err(ProblemCode::ValidationInvalid));

        let bad_hold = ExternalRefundRequest {
            expected_hold_id: Some(exe),
            ..req.clone()
        };
        assert_eq!(bad_hold.validate(), Err(ProblemCode::ValidationInvalid));

        let zero = ExternalRefundRequest {
            amount: rub(0),
            ..req
        };
        assert_eq!(zero.validate(), Err(ProblemCode::ValidationInvalid));
    }

    #[test]
    fn read_external_refund_validates_references() {
        let q = ReadExternalRefund {
            source_authority: "exec-1".into(),
            payment_ref: "op-q8".into(),
            operation_ref: "ref-1".into(),
        };
        assert_eq!(q.validate(), Ok(()));

        let empty = ReadExternalRefund {
            operation_ref: String::new(),
            ..q
        };
        assert_eq!(empty.validate(), Err(ProblemCode::ValidationInvalid));
    }
}
