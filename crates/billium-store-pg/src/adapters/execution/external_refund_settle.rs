use billium_core::{Money, PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_execution::{
    AttemptState, ExternalRefundOutcome, ExternalRefundView, PaymentAttempt, ProviderOutcome,
    ReadExternalRefund,
};
use billium_platform::{
    AppliedCommand, BusinessRefusal, FinancialCommand, FinancialOperation, JsonObject,
    OperationClass,
};
use billium_ports::{PortFuture, SemanticQuery};
use serde::{Deserialize, Serialize};

use super::{
    ExecutionContext, PgExecution, applied,
    external_refund::MODULES,
    problem,
    provider::lock_capacity,
    refund_hold_query::{
        find_hold, load_holds, load_original_lines, lock_payment_graph, parse_currency,
        summarize_holds,
    },
    unavailable,
};
use crate::TenantTx;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StartedRefund {
    pub(super) attempt: PaymentAttempt,
    pub(super) hold_id: PrefixedUlid,
    pub(super) source_authority: String,
    pub(super) payment_ref: String,
    pub(super) policy_version: String,
    pub(super) unallocated_payment: bool,
}

pub(super) fn parse_outcome(raw: &str) -> Result<ProviderOutcome, ProblemCode> {
    match raw {
        "confirmed" => Ok(ProviderOutcome::Confirmed),
        "declined" => Ok(ProviderOutcome::Declined),
        _ => Err(ProblemCode::LookupUnavailable),
    }
}

pub(super) async fn load_payment_free_remaining(
    tx: &mut TenantTx,
    payment_id: &str,
) -> Result<Money, ProblemCode> {
    let (currency_raw, captured, refunded): (String, i64, i64) = sqlx::query_as(
        "SELECT p.currency,
                coalesce(r.captured_minor, 0)::bigint AS captured,
                coalesce(r.refunded_minor, 0)::bigint AS refunded
         FROM billium_observed_payment p
         LEFT JOIN billium_payment_revision r
           ON r.payment_id = p.id AND r.revision = p.applied_revision
         WHERE p.id = $1",
    )
    .bind(payment_id)
    .fetch_one(tx.conn())
    .await
    .map_err(unavailable)?;
    let currency = parse_currency(&currency_raw)?;
    let holds = load_holds(tx, payment_id).await?;
    let (pending_total, confirmed_total) = summarize_holds(&holds)?;
    let effective_refunded = refunded.max(confirmed_total);
    let free = captured
        .checked_sub(effective_refunded)
        .and_then(|v| v.checked_sub(pending_total))
        .ok_or(ProblemCode::ValidationInvalid)?
        .max(0);
    Ok(Money::new(free, currency))
}

pub(super) struct FinishRefund<'a> {
    pub(super) namespace: &'a str,
    pub(super) started: &'a StartedRefund,
    pub(super) outcome: ProviderOutcome,
    pub(super) reconciled_via_lookup: bool,
    pub(super) at: UtcTimestamp,
}

impl FinancialOperation<TenantTx> for FinishRefund<'_> {
    const KIND: &'static str = "execution.external_refund.finish.v1";
    const MODULES: &'static [&'static str] = MODULES;
    const CLASS: OperationClass = OperationClass::ObservedFactRecording;

    async fn apply(
        &self,
        tx: &mut TenantTx,
        cmd: &FinancialCommand,
    ) -> Result<AppliedCommand, BusinessRefusal> {
        let attempt = &self.started.attempt;
        let payment_id = lock_payment_graph(
            tx,
            &self.started.source_authority,
            &self.started.payment_ref,
        )
        .await?;
        let mut hold = find_hold(tx, &payment_id, &attempt.operation.operation_ref, true)
            .await?
            .ok_or(ProblemCode::ReferenceUnknown)?;
        lock_capacity(tx, self.namespace).await?;

        let outcome_str = match self.outcome {
            ProviderOutcome::Confirmed => "confirmed",
            ProviderOutcome::Declined => "declined",
        };
        let target_state = match self.outcome {
            ProviderOutcome::Confirmed => AttemptState::Confirmed,
            ProviderOutcome::Declined => AttemptState::Declined,
        };

        let att_changed = sqlx::query(
            "UPDATE billium_execution_attempt SET outcome = $1 WHERE id = $2 AND outcome IS NULL",
        )
        .bind(outcome_str)
        .bind(attempt.attempt_ref.as_str())
        .execute(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?
        .rows_affected();
        if att_changed != 1 {
            let stored: Option<String> =
                sqlx::query_scalar("SELECT outcome FROM billium_execution_attempt WHERE id = $1")
                    .bind(attempt.attempt_ref.as_str())
                    .fetch_one(tx.conn())
                    .await
                    .map_err(|e| tx.unavailable(e))?;
            if stored.as_deref() != Some(outcome_str) {
                return Err(ProblemCode::RecoveryRequired.into());
            }
        }

        let hold_changed = match hold.state {
            AttemptState::Pending => {
                let evidence = format!("att:{}", attempt.attempt_ref);
                sqlx::query(
                    "UPDATE billium_refund_hold
                     SET state = $1, evidence_ref = $2, settled_at = $3::text::timestamptz
                     WHERE id = $4 AND state = 'pending'",
                )
                .bind(outcome_str)
                .bind(&evidence)
                .bind(self.at.to_string())
                .bind(hold.hold_id.as_str())
                .execute(tx.conn())
                .await
                .map_err(|e| tx.unavailable(e))?;
                hold.state = target_state;
                true
            }
            s if s == target_state => false,
            _ => return Err(ProblemCode::IdempotencyConflict.into()),
        };

        let free_remaining_after = load_payment_free_remaining(tx, &payment_id).await?;
        let result = ExternalRefundOutcome {
            attempt_ref: attempt.attempt_ref.clone(),
            hold_id: hold.hold_id,
            reservation_ref: attempt.operation.reservation_ref.clone(),
            source_authority: self.started.source_authority.clone(),
            payment_ref: self.started.payment_ref.clone(),
            operation_ref: attempt.operation.operation_ref.clone(),
            policy_version: self.started.policy_version.clone(),
            amount: attempt.operation.money,
            outcome: self.outcome,
            hold_state: hold.state,
            plan: hold.plan,
            unallocated_payment: self.started.unallocated_payment,
            free_remaining_after,
            reconciled_via_lookup: self.reconciled_via_lookup,
        };
        let topic = match self.outcome {
            ProviderOutcome::Confirmed => "execution.external_refund.confirmed.v1",
            ProviderOutcome::Declined => "execution.external_refund.declined.v1",
        };
        Ok(applied(
            cmd,
            topic,
            JsonObject::encode(&result)?,
            self.at,
            att_changed == 1 || hold_changed,
        )?)
    }

    async fn project(
        &self,
        _: &mut TenantTx,
        _: &FinancialCommand,
        _: &AppliedCommand,
    ) -> Result<(), ProblemCode> {
        Ok(())
    }
}

impl SemanticQuery<ReadExternalRefund> for PgExecution {
    type Context = ExecutionContext;
    type Output = ExternalRefundView;

    fn execute<'a>(
        &'a self,
        ctx: &'a ExecutionContext,
        query: ReadExternalRefund,
    ) -> PortFuture<'a, ExternalRefundView> {
        Box::pin(async move {
            query.validate()?;
            let mut tx = self
                .store
                .begin_read(&ctx.financial.scope)
                .await
                .map_err(problem)?;
            let payment_id: String = sqlx::query_scalar(
                "SELECT id FROM billium_observed_payment
                 WHERE source_authority = $1 AND operation_ref = $2 AND parent_id IS NULL",
            )
            .bind(&query.source_authority)
            .bind(&query.payment_ref)
            .fetch_optional(tx.conn())
            .await
            .map_err(unavailable)?
            .ok_or(ProblemCode::ReferenceUnknown)?;
            let hold = find_hold(&mut tx, &payment_id, &query.operation_ref, false)
                .await?
                .ok_or(ProblemCode::ReferenceUnknown)?;
            let orig_rows = load_original_lines(&mut tx, &payment_id).await?;
            let free_remaining = load_payment_free_remaining(&mut tx, &payment_id).await?;
            let attempt_row: Option<(String, Option<String>, bool)> = sqlx::query_as(
                "SELECT a.id, a.outcome, a.retry_at IS NULL OR a.retry_at <= clock_timestamp()
                 FROM billium_execution_attempt a
                 JOIN billium_execution_reservation r
                   ON r.id = a.reservation_ref AND r.namespace = a.namespace
                 WHERE a.namespace = $1
                   AND a.operation_ref = $2
                   AND a.action = 'refund'
                   AND r.operation_ref = $3
                   AND r.body::jsonb #>> '{admission,merchant,route,executorRef}' = $4",
            )
            .bind(&ctx.namespace)
            .bind(&query.operation_ref)
            .bind(&query.payment_ref)
            .bind(&query.source_authority)
            .fetch_optional(tx.conn())
            .await
            .map_err(unavailable)?;
            tx.commit().await.map_err(problem)?;

            let (attempt_ref, attempt_outcome, retry_due) = match attempt_row {
                Some((id, out, due)) => (
                    Some(PrefixedUlid::parse(&id).map_err(|_| ProblemCode::LookupUnavailable)?),
                    out.as_deref().map(parse_outcome).transpose()?,
                    due,
                ),
                None => (None, None, false),
            };
            Ok(ExternalRefundView {
                hold,
                can_reconcile: attempt_ref.is_some() && attempt_outcome.is_none() && retry_due,
                attempt_ref,
                attempt_outcome,
                unallocated_payment: orig_rows.is_empty(),
                has_issuance: !orig_rows.is_empty(),
                free_remaining,
                new_dispatch_enabled: self.refund_dispatch_enabled,
            })
        })
    }
}
