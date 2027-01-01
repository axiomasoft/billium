use std::collections::{BTreeMap, BTreeSet};

use billium_core::{Money, ProblemCode, UtcTimestamp};
use billium_execution::{
    AttemptState, ExecutionCommand, RefundAllocationPolicy, RefundAllocationRequest,
    RefundHoldOutcome, RefundHoldRecord, RefundLineBasis, RefundTarget, ReserveRefundHold,
    SettleRefundHold, allocate_refund_over_remaining, plan_legacy_lifo_refund,
};
use billium_ledger::{
    REFUND_POLICY_L09_PROPORTIONAL_V1, REFUND_POLICY_LEGACY_V1, RefundPolicyTerms,
    RefundTargetSupport,
};
use billium_platform::{
    AppliedCommand, BusinessRefusal, CommandReceipt, FinancialCommand, FinancialOperation,
    JsonObject, OperationClass,
};
use billium_ports::{CommandBus, PortFuture};

use super::{
    applied, prepare,
    refund_hold_query::{
        canonicalize_target, find_hold, fold_current_basis, load_holds, load_original_lines,
        lock_payment_graph, parse_currency, summarize_holds,
    },
    unavailable, with_prefix,
};
use crate::{FinancialContext, PgFinancialRunner, PgStore, TenantTx};

const MODULES: &[&str] = &["platform", "ledger", "execution"];

/// Transactional refund capacity reservation and reconciliation service.
///
/// Defaults to the E51d-approved `refund/1` policy; L09 proportional holds require
/// explicit configuration via [`Self::with_approved_policy`].
pub struct PgRefundHold {
    store: PgStore,
    approved_policy: String,
}

impl PgRefundHold {
    /// Bind the store with the default E51d-approved executor policy (`refund/1`).
    pub fn new(store: PgStore) -> Self {
        Self {
            store,
            approved_policy: REFUND_POLICY_LEGACY_V1.to_owned(),
        }
    }

    /// Bind the store with an explicit canonical E51d refund policy version.
    pub fn with_approved_policy(store: PgStore, policy_version: &str) -> Result<Self, ProblemCode> {
        let terms = RefundPolicyTerms::for_version(policy_version)?;
        Ok(Self {
            store,
            approved_policy: terms.policy_version,
        })
    }
}

struct Reserve<'a> {
    approved_policy: &'a str,
    at: UtcTimestamp,
}

impl FinancialOperation<TenantTx> for Reserve<'_> {
    const KIND: &'static str = "execution.refund_hold.reserve.v1";
    const MODULES: &'static [&'static str] = MODULES;
    const CLASS: OperationClass = OperationClass::OriginalOwnerRefund;

    async fn apply(
        &self,
        tx: &mut TenantTx,
        cmd: &FinancialCommand,
    ) -> Result<AppliedCommand, BusinessRefusal> {
        let req: ReserveRefundHold = cmd.input().decode()?;
        req.validate()?;
        // 1. Verify applicable E51d refund policy before locking or mutating any rows.
        let terms = RefundPolicyTerms::for_version(&req.policy_version)?;
        if terms.policy_version != self.approved_policy {
            return Err(ProblemCode::PolicyUnknown.into());
        }
        if matches!(req.target, RefundTarget::SelectedLines { .. })
            && terms.target_support == RefundTargetSupport::Unsupported
        {
            return Err(ProblemCode::ValidationInvalid.into());
        }

        // 2. Serialize against allocations and concurrent refunds in canonical lock order.
        let payment_id = lock_payment_graph(tx, &req.source_authority, &req.payment_ref).await?;

        let orig_rows = load_original_lines(tx, &payment_id).await?;
        let known: BTreeSet<&str> = orig_rows
            .iter()
            .map(|r| r.obligation_ref.as_str())
            .collect();
        let canonical_target = canonicalize_target(&req.target, &known)?;

        // 3. Idempotent replay or conflict detection by stable operation_ref.
        if let Some(existing) = find_hold(tx, &payment_id, &req.operation_ref, false).await? {
            let same = existing.policy_version == req.policy_version
                && existing.requested == req.amount
                && existing.target == canonical_target;
            return if same {
                Ok(applied(
                    cmd,
                    "execution.refund_hold.reserved.v1",
                    JsonObject::encode(&existing)?,
                    self.at,
                    false,
                )?)
            } else {
                Err(ProblemCode::IdempotencyConflict.into())
            };
        }

        // 4. Verify live payment status and aggregate refundable capacity under lock.
        let (currency_raw, applied_ok, held, pending_obs, captured, refunded): (
            String,
            bool,
            bool,
            bool,
            i64,
            i64,
        ) = sqlx::query_as(
            "SELECT p.currency,
                    p.applied_revision IS NOT NULL AS applied,
                    p.held OR EXISTS(SELECT FROM billium_observed_payment d
                                     WHERE d.parent_id = p.id AND d.held) AS held,
                    EXISTS(SELECT FROM billium_pending_payment_observation q
                           WHERE q.source_authority = p.source_authority
                             AND q.operation_ref = p.operation_ref) AS pending_obs,
                    coalesce(r.captured_minor, 0)::bigint AS captured,
                    coalesce(r.refunded_minor, 0)::bigint AS refunded
             FROM billium_observed_payment p
             LEFT JOIN billium_payment_revision r
               ON r.payment_id = p.id AND r.revision = p.applied_revision
             WHERE p.id = $1",
        )
        .bind(&payment_id)
        .fetch_one(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?;

        let currency = parse_currency(&currency_raw)?;
        if req.amount.currency != currency {
            return Err(ProblemCode::MoneyCurrencyMismatch.into());
        }
        if !applied_ok || held || pending_obs {
            return Err(ProblemCode::RecoveryRequired.into());
        }

        let holds = load_holds(tx, &payment_id).await?;
        let (pending_total, confirmed_total) = summarize_holds(&holds)?;
        let effective_refunded = refunded.max(confirmed_total);
        let payment_refundable = captured
            .checked_sub(effective_refunded)
            .and_then(|v| v.checked_sub(pending_total))
            .ok_or(ProblemCode::ValidationInvalid)?;
        if req.amount.minor > payment_refundable {
            return Err(ProblemCode::RefundCapacityExceeded.into());
        }

        // 5. Compute deterministic per-line shares over remaining capacities.
        let zero = Money::new(0, currency);
        let seq_by_obl: BTreeMap<&str, i64> = orig_rows
            .iter()
            .map(|r| (r.obligation_ref.as_str(), r.last_seq))
            .collect();
        let refund_released: Vec<i64> = orig_rows.iter().map(|r| r.refund_released_minor).collect();
        let original_basis: Vec<RefundLineBasis> = orig_rows
            .iter()
            .map(|r| RefundLineBasis {
                obligation_ref: r.obligation_ref.clone(),
                confirmed: Money::new(r.confirmed_minor, currency),
                refunded: zero,
                held: zero,
            })
            .collect();
        let current_basis = fold_current_basis(&original_basis, &refund_released, &holds)?;

        let plan = match req.policy_version.as_str() {
            REFUND_POLICY_L09_PROPORTIONAL_V1 => allocate_refund_over_remaining(
                &current_basis,
                &RefundAllocationRequest {
                    operation_ref: req.operation_ref.clone(),
                    amount: req.amount,
                    policy: RefundAllocationPolicy::ProportionalRemainingL09,
                    target: canonical_target.clone(),
                },
            )?,
            REFUND_POLICY_LEGACY_V1 => {
                let mut lifo = current_basis.clone();
                lifo.sort_by(|a, b| {
                    let sa = seq_by_obl
                        .get(a.obligation_ref.as_str())
                        .copied()
                        .unwrap_or(0);
                    let sb = seq_by_obl
                        .get(b.obligation_ref.as_str())
                        .copied()
                        .unwrap_or(0);
                    sb.cmp(&sa)
                        .then_with(|| a.obligation_ref.cmp(&b.obligation_ref))
                });
                plan_legacy_lifo_refund(
                    &lifo,
                    &req.operation_ref,
                    req.amount,
                    Money::new(payment_refundable, currency),
                )?
            }
            _ => return Err(ProblemCode::PolicyUnknown.into()),
        };

        // 6. Persist hold and frozen breakdown in the same ACID transaction.
        let hold_id = with_prefix(cmd.id(), "rhd")?;
        let target_json = JsonObject::encode(&canonical_target)?.canonical()?;
        let plan_json = JsonObject::encode(&plan)?.canonical()?;
        let request_payload = cmd.input().canonical()?;
        sqlx::query(
            "INSERT INTO billium_refund_hold
             (id, payment_id, source_authority, payment_ref, operation_ref, policy_version,
              currency, requested_minor, target_json, plan_json, request_payload, state, created_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'pending',$12::text::timestamptz)",
        )
        .bind(hold_id.as_str())
        .bind(&payment_id)
        .bind(&req.source_authority)
        .bind(&req.payment_ref)
        .bind(&req.operation_ref)
        .bind(&req.policy_version)
        .bind(currency.as_str())
        .bind(req.amount.minor)
        .bind(&target_json)
        .bind(&plan_json)
        .bind(&request_payload)
        .bind(self.at.to_string())
        .execute(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?;

        let record = RefundHoldRecord {
            hold_id,
            source_authority: req.source_authority,
            payment_ref: req.payment_ref,
            operation_ref: req.operation_ref,
            policy_version: req.policy_version,
            requested: req.amount,
            target: canonical_target,
            plan,
            state: AttemptState::Pending,
            evidence_ref: None,
            created_at: self.at,
            settled_at: None,
        };
        Ok(applied(
            cmd,
            "execution.refund_hold.reserved.v1",
            JsonObject::encode(&record)?,
            self.at,
            true,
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

/// Refuses a settlement that gets ahead of, or contradicts, the dispatched refund.
///
/// Once dispatch has created a provider attempt, that attempt owns the outcome. Releasing
/// the hold first would free capacity the provider can still spend and leave its later
/// answer unrecordable. Dispatch takes the payment and hold locks that the caller holds.
async fn admit_settlement(
    tx: &mut TenantTx,
    hold: &RefundHoldRecord,
    outcome: &str,
) -> Result<(), ProblemCode> {
    let blocked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM billium_execution_attempt a
         JOIN billium_execution_reservation r
           ON r.id = a.reservation_ref AND r.namespace = a.namespace
         WHERE a.operation_ref = $1 AND a.action = 'refund'
           AND a.outcome IS DISTINCT FROM $2
           AND r.operation_ref = $3
           AND r.body::jsonb #>> '{admission,merchant,route,executorRef}' = $4)",
    )
    .bind(&hold.operation_ref)
    .bind(outcome)
    .bind(&hold.payment_ref)
    .bind(&hold.source_authority)
    .fetch_one(tx.conn())
    .await
    .map_err(unavailable)?;
    if blocked {
        return Err(ProblemCode::RecoveryRequired);
    }
    Ok(())
}

struct Settle {
    at: UtcTimestamp,
}

impl FinancialOperation<TenantTx> for Settle {
    const KIND: &'static str = "execution.refund_hold.settle.v1";
    const MODULES: &'static [&'static str] = MODULES;
    const CLASS: OperationClass = OperationClass::ObservedFactRecording;

    async fn apply(
        &self,
        tx: &mut TenantTx,
        cmd: &FinancialCommand,
    ) -> Result<AppliedCommand, BusinessRefusal> {
        let req: SettleRefundHold = cmd.input().decode()?;
        req.validate()?;
        let payment_id = lock_payment_graph(tx, &req.source_authority, &req.payment_ref).await?;
        let mut hold = find_hold(tx, &payment_id, &req.operation_ref, true)
            .await?
            .ok_or(ProblemCode::ReferenceUnknown)?;

        match req.outcome {
            // Disputed/timed-out hold stays reserved until definitive executor reconciliation.
            RefundHoldOutcome::PendingTimeout => Ok(applied(
                cmd,
                "execution.refund_hold.pending.v1",
                JsonObject::encode(&hold)?,
                self.at,
                false,
            )?),
            RefundHoldOutcome::Confirmed { evidence_ref } => match hold.state {
                AttemptState::Pending => {
                    admit_settlement(tx, &hold, "confirmed").await?;
                    sqlx::query(
                        "UPDATE billium_refund_hold
                         SET state = 'confirmed', evidence_ref = $1, settled_at = $2::text::timestamptz
                         WHERE id = $3 AND state = 'pending'",
                    )
                    .bind(&evidence_ref)
                    .bind(self.at.to_string())
                    .bind(hold.hold_id.as_str())
                    .execute(tx.conn())
                    .await
                    .map_err(|e| tx.unavailable(e))?;
                    hold.state = AttemptState::Confirmed;
                    hold.evidence_ref = Some(evidence_ref);
                    hold.settled_at = Some(self.at);
                    Ok(applied(
                        cmd,
                        "execution.refund_hold.confirmed.v1",
                        JsonObject::encode(&hold)?,
                        self.at,
                        true,
                    )?)
                }
                AttemptState::Confirmed => Ok(applied(
                    cmd,
                    "execution.refund_hold.confirmed.v1",
                    JsonObject::encode(&hold)?,
                    self.at,
                    false,
                )?),
                AttemptState::Declined => Err(ProblemCode::IdempotencyConflict.into()),
            },
            RefundHoldOutcome::Declined { evidence_ref } => match hold.state {
                AttemptState::Pending => {
                    admit_settlement(tx, &hold, "declined").await?;
                    sqlx::query(
                        "UPDATE billium_refund_hold
                         SET state = 'declined', evidence_ref = $1, settled_at = $2::text::timestamptz
                         WHERE id = $3 AND state = 'pending'",
                    )
                    .bind(&evidence_ref)
                    .bind(self.at.to_string())
                    .bind(hold.hold_id.as_str())
                    .execute(tx.conn())
                    .await
                    .map_err(|e| tx.unavailable(e))?;
                    hold.state = AttemptState::Declined;
                    hold.evidence_ref = Some(evidence_ref);
                    hold.settled_at = Some(self.at);
                    Ok(applied(
                        cmd,
                        "execution.refund_hold.declined.v1",
                        JsonObject::encode(&hold)?,
                        self.at,
                        true,
                    )?)
                }
                AttemptState::Declined => Ok(applied(
                    cmd,
                    "execution.refund_hold.declined.v1",
                    JsonObject::encode(&hold)?,
                    self.at,
                    false,
                )?),
                AttemptState::Confirmed => Err(ProblemCode::IdempotencyConflict.into()),
            },
        }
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

impl CommandBus<ExecutionCommand<ReserveRefundHold>> for PgRefundHold {
    type Context = FinancialContext;
    type Receipt = CommandReceipt;

    fn dispatch<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        key: &'a str,
        request: ExecutionCommand<ReserveRefundHold>,
    ) -> PortFuture<'a, CommandReceipt> {
        Box::pin(async move {
            let scope = [
                ctx.scope.installation.as_str(),
                request.input.source_authority.as_str(),
                request.input.payment_ref.as_str(),
            ];
            let (cmd, key) = prepare(request.id, &scope, key, &request.input)?;
            PgFinancialRunner::new(
                self.store.clone(),
                Reserve {
                    approved_policy: &self.approved_policy,
                    at: request.at,
                },
            )
            .dispatch(ctx, &key, cmd)
            .await
        })
    }
}

impl CommandBus<ExecutionCommand<SettleRefundHold>> for PgRefundHold {
    type Context = FinancialContext;
    type Receipt = CommandReceipt;

    fn dispatch<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        key: &'a str,
        request: ExecutionCommand<SettleRefundHold>,
    ) -> PortFuture<'a, CommandReceipt> {
        Box::pin(async move {
            let scope = [
                ctx.scope.installation.as_str(),
                request.input.source_authority.as_str(),
                request.input.payment_ref.as_str(),
            ];
            let (cmd, key) = prepare(request.id, &scope, key, &request.input)?;
            PgFinancialRunner::new(self.store.clone(), Settle { at: request.at })
                .dispatch(ctx, &key, cmd)
                .await
        })
    }
}
