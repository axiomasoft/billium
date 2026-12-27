use billium_core::{ProblemCode, UtcTimestamp, decimal_i64};
use billium_ledger::{
    REFUND_POLICY_LEGACY_V1, ReallocationMode, RefundPolicyTerms, validate_executor_refund_policy,
};
use billium_platform::{
    AppliedCommand, BusinessRefusal, FinancialCommand, FinancialOperation, ReceiptResult,
    valid_reference,
};
use billium_ports::{PortFuture, SemanticQuery};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{project_invoice_issue, reallocations::execute_reallocation, unavailable};
use crate::{ObservationContext, PgStore, TenantTx, adapters::query::problem};

/// Reallocate a payment using the seller ledger's current refund basis and the approved release policy.
pub struct PaymentReallocation {
    source: String,
    approved_policy: String,
    at: UtcTimestamp,
}

impl PaymentReallocation {
    /// Bind the executor from a trusted host grant with the default E51d-approved `refund/1` policy.
    pub fn new(source: String, at: UtcTimestamp) -> Self {
        Self {
            source,
            approved_policy: REFUND_POLICY_LEGACY_V1.to_owned(),
            at,
        }
    }

    /// Bind the executor with an explicitly approved canonical E51d policy version
    /// (for example `l09_proportional_remaining/1` after separate commercial+Billium approval).
    pub fn with_approved_policy(
        source: String,
        at: UtcTimestamp,
        policy_version: &str,
    ) -> Result<Self, ProblemCode> {
        let terms = RefundPolicyTerms::for_version(policy_version)?;
        Ok(Self {
            source,
            approved_policy: terms.policy_version,
            at,
        })
    }
}

#[derive(Deserialize)]
struct DecimalI64(#[serde(with = "decimal_i64")] i64);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    payment_ref: String,
    policy_version: String,
    mode: ReallocationMode,
    #[serde(default)]
    expected_refunded_minor: Option<DecimalI64>,
}

const UNSUPPORTED_SPLIT_KEYS: &[&str] = &[
    "target",
    "targetObligationRefs",
    "obligationRefs",
    "refundTarget",
    "lineShares",
    "splitPolicy",
    "shares",
    "refundPolicy",
    "allocationPolicy",
    "promisedSplit",
    "expectedShares",
];

fn reject_unsupported_split_fields(command: &FinancialCommand) -> Result<(), ProblemCode> {
    let raw: Map<String, Value> = command.input().decode()?;
    if raw
        .keys()
        .any(|key| UNSUPPORTED_SPLIT_KEYS.contains(&key.as_str()))
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    Ok(())
}

impl FinancialOperation<TenantTx> for PaymentReallocation {
    const KIND: &'static str = "allocation.reallocate.v1";
    const MODULES: &'static [&'static str] = &["platform", "ledger"];

    async fn apply(
        &self,
        tx: &mut TenantTx,
        command: &FinancialCommand,
    ) -> Result<AppliedCommand, BusinessRefusal> {
        reject_unsupported_split_fields(command)?;
        let input: Input = command.input().decode()?;
        // Fail closed before reading balances or writing any ledger rows.
        if self.approved_policy == REFUND_POLICY_LEGACY_V1 {
            validate_executor_refund_policy(&input.policy_version, None)?;
        } else if input.policy_version != self.approved_policy {
            return Err(ProblemCode::PolicyUnknown.into());
        }
        if !valid_reference(&input.payment_ref) {
            return Err(ProblemCode::ValidationInvalid.into());
        }
        let expected_refunded = input.expected_refunded_minor.map(|v| v.0);
        Ok(execute_reallocation(
            tx,
            command,
            &self.source,
            &input.payment_ref,
            expected_refunded,
            &input.policy_version,
            &self.approved_policy,
            input.mode,
            self.at,
            true,
        )
        .await?)
    }
    async fn project(
        &self,
        tx: &mut TenantTx,
        command: &FinancialCommand,
        applied: &AppliedCommand,
    ) -> Result<(), ProblemCode> {
        project_invoice_issue(tx, command, &applied.events).await
    }
}

/// Find an immutable reallocation receipt under its original executor and seller.
pub struct ReadReallocationReceipt(pub String);

impl SemanticQuery<ReadReallocationReceipt> for PgStore {
    type Context = ObservationContext;
    type Output = Option<ReceiptResult>;

    fn execute<'a>(
        &'a self,
        ctx: &'a Self::Context,
        query: ReadReallocationReceipt,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            if !valid_reference(&query.0) {
                return Err(ProblemCode::ValidationInvalid.into());
            }
            let mut tx = self
                .begin_read(&ctx.financial.scope)
                .await
                .map_err(problem)?;
            let raw: Option<String> = sqlx::query_scalar(
                "SELECT r.result FROM billium_ledger_origin o
                 JOIN billium_idempotency_receipt r ON r.id=o.id
                 WHERE o.receipt_ref=$1 AND r.outcome='accepted'
                   AND r.result::jsonb->>'class'='ledger.reallocation'
                   AND r.result::jsonb#>>'{body,source_authority}'=$2",
            )
            .bind(query.0)
            .bind(&ctx.grant.source)
            .fetch_optional(tx.conn())
            .await
            .map_err(unavailable)?;
            tx.commit().await.map_err(problem)?;
            Ok(raw
                .map(|raw| ReceiptResult::from_stored(raw.as_bytes()))
                .transpose()?)
        })
    }
}
