use std::collections::BTreeSet;

use billium_core::{PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_execution::{
    AttemptState, DispatchExternalRefund, ExternalRefundRequest, PaymentAction, PaymentAttempt,
    ProviderCapacity, ProviderOperation, RefundTarget, Reservation, WriterLease, verify_lease,
};
use billium_ledger::{RefundPolicyTerms, RefundTargetSupport};
use billium_platform::{
    AppliedCommand, BusinessRefusal, CommandReceipt, FinancialCommand, FinancialOperation,
    JsonObject, OperationClass, ReceiptResult,
};
use billium_ports::{CommandBus, PortFuture, SemanticQuery};

use super::{
    ExecutionContext, PgExecution, applied,
    external_refund_settle::{FinishRefund, StartedRefund, parse_outcome},
    prepare, problem,
    provider::lock_capacity,
    refund_hold_query::{canonicalize_target, find_hold, load_original_lines, lock_payment_graph},
    with_prefix,
};
use crate::{PgFinancialRunner, PgStore, TenantTx, adapters::collection::egress};

pub(super) const MODULES: &[&str] = &["platform", "ledger", "execution"];

impl ExecutionContext {
    /// Borrow the underlying scoped financial context.
    pub fn financial(&self) -> &crate::FinancialContext {
        &self.financial
    }
}

impl PgExecution {
    /// Pin the E51d-approved refund policy version enforced before external refund dispatch.
    pub fn with_approved_refund_policy(
        mut self,
        policy_version: &str,
    ) -> Result<Self, ProblemCode> {
        let terms = RefundPolicyTerms::for_version(policy_version)?;
        self.approved_refund_policy = terms.policy_version;
        Ok(self)
    }

    /// Disable new outbound refund dispatches during rollback while keeping reads and reconciliation.
    pub fn with_refund_dispatch_enabled(mut self, enabled: bool) -> Self {
        self.refund_dispatch_enabled = enabled;
        self
    }

    /// Active E51d refund policy version configured on this execution service.
    pub fn approved_refund_policy(&self) -> &str {
        &self.approved_refund_policy
    }

    /// Borrow the underlying scoped PG store for read-only capacity queries.
    pub fn store(&self) -> &PgStore {
        &self.store
    }
}

struct StartRefund<'a> {
    ctx: &'a ExecutionContext,
    reservation: Result<Reservation, ProblemCode>,
    lease: Result<WriterLease, ProblemCode>,
    driver: Option<&'a dyn billium_execution::PaymentDriver<crate::FinancialContext>>,
    approved_policy: &'a str,
    dispatch_enabled: bool,
    at: UtcTimestamp,
}

impl FinancialOperation<TenantTx> for StartRefund<'_> {
    const KIND: &'static str = "execution.external_refund.start.v1";
    const MODULES: &'static [&'static str] = MODULES;
    const CLASS: OperationClass = OperationClass::OriginalOwnerRefund;

    async fn apply(
        &self,
        tx: &mut TenantTx,
        cmd: &FinancialCommand,
    ) -> Result<AppliedCommand, BusinessRefusal> {
        let req: ExternalRefundRequest = cmd.input().decode()?;
        req.validate()?;

        // 1. E51d policy gate: stop before locking or dispatching unsupported splits.
        let terms = RefundPolicyTerms::for_version(&req.policy_version)?;
        if terms.policy_version != self.approved_policy {
            return Err(ProblemCode::PolicyUnknown.into());
        }
        if matches!(req.target, RefundTarget::SelectedLines { .. })
            && terms.target_support == RefundTargetSupport::Unsupported
        {
            return Err(ProblemCode::ValidationInvalid.into());
        }

        // 2. Verify binding to the original payment reservation (original payment method).
        let root = self.reservation.as_ref().map_err(|p| *p)?;
        if req.payment_ref != root.intent.operation_ref
            || req.source_authority != root.admission.merchant.route.executor_ref
            || req.amount.currency != root.intent.money.currency
        {
            return Err(ProblemCode::ValidationInvalid.into());
        }

        // 3. Canonical lock order: payment graph -> refund hold -> execution capacity.
        let payment_id = lock_payment_graph(tx, &req.source_authority, &req.payment_ref).await?;
        let hold = find_hold(tx, &payment_id, &req.operation_ref, true)
            .await?
            .ok_or(ProblemCode::ReferenceUnknown)?;
        let namespace = &self.ctx.namespace;
        lock_capacity(tx, namespace).await?;

        let orig_rows = load_original_lines(tx, &payment_id).await?;
        let known: BTreeSet<&str> = orig_rows
            .iter()
            .map(|r| r.obligation_ref.as_str())
            .collect();
        let canonical_target = canonicalize_target(&req.target, &known)?;

        if req
            .expected_hold_id
            .as_ref()
            .is_some_and(|id| id != &hold.hold_id)
            || hold.policy_version != req.policy_version
            || hold.requested != req.amount
            || hold.target != canonical_target
        {
            return Err(ProblemCode::IdempotencyConflict.into());
        }

        let op = ProviderOperation {
            reservation_ref: req.reservation_ref.clone(),
            operation_ref: req.operation_ref.clone(),
            action: PaymentAction::Refund,
            money: req.amount,
        };

        let existing: Option<(String, String, String, i64)> = sqlx::query_as(
            "SELECT id, reservation_ref, action, requested_minor
             FROM billium_execution_attempt
             WHERE namespace = $1 AND operation_ref = $2",
        )
        .bind(namespace)
        .bind(&op.operation_ref)
        .fetch_optional(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?;

        let created = existing.is_none();
        let attempt_ref = if let Some((id, reservation, stored_action, minor)) = existing {
            if reservation != op.reservation_ref.as_str()
                || stored_action != "refund"
                || minor != op.money.minor
            {
                return Err(ProblemCode::IdempotencyConflict.into());
            }
            PrefixedUlid::parse(&id).map_err(|_| ProblemCode::LookupUnavailable)?
        } else {
            if !self.dispatch_enabled {
                return Err(ProblemCode::CapabilityUnsupported.into());
            }
            if hold.state != AttemptState::Pending {
                return Err(ProblemCode::IdempotencyConflict.into());
            }
            let now: String = sqlx::query_scalar(
                "SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
                 FROM billium_execution_capacity WHERE namespace = $1 AND NOT financial_hold",
            )
            .bind(namespace)
            .fetch_optional(tx.conn())
            .await
            .map_err(|e| tx.unavailable(e))?
            .ok_or(ProblemCode::RecoveryRequired)?;
            let session = self
                .ctx
                .financial
                .session
                .as_ref()
                .ok_or(ProblemCode::RecoveryRequired)?;
            let lease = self.lease.as_ref().map_err(|p| *p)?;
            verify_lease(
                lease,
                &root.admission.merchant,
                &root.intent,
                &session.owner_session_ref,
                session.authority_epoch,
                now.parse().map_err(|_| ProblemCode::LookupUnavailable)?,
            )?;
            if !self.driver.is_some_and(|driver| {
                driver.supports(&root.admission.merchant, PaymentAction::Refund)
            }) {
                return Err(ProblemCode::CapabilityUnsupported.into());
            }
            let (capturable, refundable): (i64, i64) = sqlx::query_as(
                "SELECT coalesce(sum(CASE WHEN action='authorize' AND outcome='confirmed' THEN coalesce(actual_minor,requested_minor)
                    WHEN action IN ('capture','void') THEN -coalesce(actual_minor,requested_minor) ELSE 0 END),0)::bigint,
                 coalesce(sum(CASE WHEN action IN ('execute','capture') AND outcome='confirmed' THEN coalesce(actual_minor,requested_minor)
                    WHEN action='refund' THEN -coalesce(actual_minor,requested_minor) ELSE 0 END),0)::bigint
                 FROM billium_execution_attempt WHERE reservation_ref=$1 AND outcome IS DISTINCT FROM 'declined'",
            )
            .bind(op.reservation_ref.as_str())
            .fetch_one(tx.conn())
            .await
            .map_err(|e| tx.unavailable(e))?;
            op.validate(
                root,
                ProviderCapacity {
                    capturable,
                    refundable,
                },
            )?;
            let id = with_prefix(cmd.id(), "att")?;
            let inserted = sqlx::query(
                "INSERT INTO billium_execution_attempt
                 (id, namespace, reservation_ref, operation_ref, action, requested_minor, started_at, request_deadline)
                 SELECT $1, $2, $3, $4, 'refund', $5, $6::text::timestamptz, $7::text::timestamptz
                 WHERE NOT EXISTS (SELECT FROM billium_execution_reservation
                   WHERE namespace = $2 AND operation_ref = $4 AND id <> $3)",
            )
            .bind(id.as_str())
            .bind(namespace)
            .bind(op.reservation_ref.as_str())
            .bind(&op.operation_ref)
            .bind(op.money.minor)
            .bind(&now)
            .bind(lease.expires_at.to_string())
            .execute(tx.conn())
            .await
            .map_err(|e| tx.unavailable(e))?
            .rows_affected();
            if inserted != 1 {
                return Err(ProblemCode::IdempotencyConflict.into());
            }
            id
        };

        let started = StartedRefund {
            attempt: PaymentAttempt {
                attempt_ref,
                reservation: root.clone(),
                operation: op,
            },
            hold_id: hold.hold_id,
            source_authority: req.source_authority,
            payment_ref: req.payment_ref,
            policy_version: req.policy_version,
            unallocated_payment: orig_rows.is_empty(),
        };
        Ok(applied(
            cmd,
            "execution.external_refund.started.v1",
            JsonObject::encode(&started)?,
            self.at,
            created,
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

impl CommandBus<DispatchExternalRefund> for PgExecution {
    type Context = ExecutionContext;
    type Receipt = CommandReceipt;

    fn dispatch<'a>(
        &'a self,
        ctx: &'a ExecutionContext,
        key: &'a str,
        request: DispatchExternalRefund,
    ) -> PortFuture<'a, CommandReceipt> {
        Box::pin(async move {
            let command = request.command;
            if request.outcome_id.prefix() != "cmd" || command.id == request.outcome_id {
                return Err(ProblemCode::ValidationInvalid.into());
            }
            let scope = [&ctx.financial.scope.installation[..], &ctx.namespace];
            let (cmd, key) = prepare(command.id, &scope, key, &command.input)?;
            let reservation = self
                .execute(ctx, command.input.reservation_ref.clone())
                .await
                .map_err(|p| p.code());
            let lease = match (
                &self.driver,
                &self.writer,
                &ctx.financial.session,
                &reservation,
            ) {
                (Some(_), Some(writer), Some(_), Ok(reservation)) => writer
                    .verify(&ctx.financial, &ctx.namespace, &reservation.intent)
                    .await
                    .map_err(|p| p.code()),
                _ => Err(ProblemCode::RecoveryRequired),
            };
            let expires_at = lease.as_ref().map(|l| l.expires_at).ok();
            let candidate = with_prefix(cmd.id(), "att")?;
            let start = StartRefund {
                ctx,
                reservation,
                lease,
                driver: self.driver.as_deref(),
                approved_policy: &self.approved_refund_policy,
                dispatch_enabled: self.refund_dispatch_enabled,
                at: command.at,
            };
            let receipt = PgFinancialRunner::new(self.store.clone(), start)
                .dispatch(&ctx.financial, &key, cmd)
                .await?;
            let ReceiptResult::Accepted { body, .. } = &receipt.result else {
                return Ok(receipt);
            };
            let started: StartedRefund = body.decode()?;
            let fresh = !receipt.replayed && started.attempt.attempt_ref == candidate;
            let (outcome, reconciled_via_lookup) = if fresh {
                egress::verify_egress(
                    &self.store,
                    self.collection_guard.as_deref(),
                    ctx,
                    &started.attempt,
                    expires_at,
                )
                .await?;
                super::reconciliation::check_egress(
                    &self.store,
                    ctx,
                    &started.attempt.attempt_ref,
                    PaymentAction::Refund,
                    None,
                )
                .await?;
                let res = self
                    .driver
                    .as_ref()
                    .ok_or(ProblemCode::RecoveryRequired)?
                    .perform(&ctx.financial, &ctx.namespace, &started.attempt)
                    .await?;
                (res, false)
            } else {
                let mut tx = self
                    .store
                    .begin_read(&ctx.financial.scope)
                    .await
                    .map_err(problem)?;
                let (stored, due): (Option<String>, bool) = sqlx::query_as(
                    "SELECT outcome, retry_at IS NULL OR retry_at <= clock_timestamp()
                     FROM billium_execution_attempt WHERE id = $1 AND namespace = $2",
                )
                .bind(started.attempt.attempt_ref.as_str())
                .bind(&ctx.namespace)
                .fetch_one(tx.conn())
                .await
                .map_err(|e| tx.unavailable(e))?;
                tx.commit().await.map_err(problem)?;
                match stored.as_deref() {
                    Some(raw) => (parse_outcome(raw)?, false),
                    None if !due => return Err(ProblemCode::RecoveryRequired.into()),
                    None => {
                        let mut tx = self
                            .store
                            .begin_write(&ctx.financial.scope)
                            .await
                            .map_err(problem)?;
                        crate::adapters::financial_runner::admit(
                            &mut tx,
                            &ctx.financial,
                            MODULES,
                            OperationClass::UnknownResolution,
                        )
                        .await?;
                        tx.commit().await.map_err(problem)?;
                        let res = self
                            .driver
                            .as_ref()
                            .ok_or(ProblemCode::RecoveryRequired)?
                            .find(&ctx.financial, &ctx.namespace, &started.attempt)
                            .await?;
                        (res, true)
                    }
                }
            };
            let (cmd, key) = prepare(
                request.outcome_id,
                &scope,
                started.attempt.attempt_ref.as_str(),
                &started.attempt,
            )?;
            PgFinancialRunner::new(
                self.store.clone(),
                FinishRefund {
                    namespace: &ctx.namespace,
                    started: &started,
                    outcome,
                    reconciled_via_lookup,
                    at: command.at,
                },
            )
            .dispatch(&ctx.financial, &key, cmd)
            .await
        })
    }
}
