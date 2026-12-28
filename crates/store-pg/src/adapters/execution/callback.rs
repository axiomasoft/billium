use super::{ExecutionContext, PgExecution, applied, prepare, problem, unavailable, with_prefix};
use crate::adapters::{
    control_receipt::record, financial_runner::admit_modules, module_lifecycle::module_barrier,
    receipt::claim,
};
use crate::{PgFinancialRunner, TenantTx};
use billium_core::{Money, MoneyWire, ProblemCode, UtcTimestamp, scan_json_strict};
use billium_execution::{
    ArchivedCallback, CallbackState, ExecutionCommand, MerchantRevision, PaymentAction,
    PaymentAttempt, ProviderOperation, ReduceCallback, Reservation, VerifiedCharge,
    VerifiedMaterial,
};
use billium_ledger::{PaymentObservation, valid_digest};
use billium_platform::{
    AppliedCommand, BusinessRefusal, CommandReceipt, FinancialCommand, FinancialOperation,
    JsonObject, OperationClass, valid_reference,
};
use billium_ports::{CommandBus, PortFuture, SemanticQuery};
use serde_json::{Value, json};

mod material;
mod quarantine;
mod transition;

pub(super) use quarantine::load_callback_history;

pub(super) fn stored_charge(raw: &str) -> Result<VerifiedCharge, ProblemCode> {
    JsonObject::parse(raw.as_bytes())
        .and_then(|doc| doc.decode())
        .map_err(|_| ProblemCode::LookupUnavailable)
}

impl CommandBus<ExecutionCommand<ArchivedCallback>> for PgExecution {
    type Context = ExecutionContext;
    type Receipt = CommandReceipt;

    fn dispatch<'a>(
        &'a self,
        ctx: &'a ExecutionContext,
        key: &'a str,
        request: ExecutionCommand<ArchivedCallback>,
    ) -> PortFuture<'a, CommandReceipt> {
        Box::pin(async move {
            let frame = request.input;
            let scope = [&ctx.financial.scope.installation[..], &ctx.namespace];
            let (cmd, key) = prepare(request.id, &scope, key, &frame)?;
            let mut tx = self
                .store
                .begin_write(&ctx.financial.scope)
                .await
                .map_err(problem)?;
            if let Some(replay) = claim(&mut tx, "execution.callback_custody", &key, &cmd).await? {
                tx.commit().await.map_err(problem)?;
                return Ok(replay);
            }
            module_barrier(&mut tx, false).await?;
            admit_modules(
                &mut tx,
                &["execution", "platform"],
                OperationClass::CallbackCustody,
            )
            .await?;
            if !valid_digest(&frame.payload_digest)
                || ![
                    &frame.merchant_revision_ref,
                    &frame.secure_payload_ref,
                    &frame.provider_event_id,
                ]
                .into_iter()
                .all(|s| valid_reference(s))
            {
                return Err(ProblemCode::ValidationInvalid.into());
            }
            let work = ReduceCallback {
                evidence_ref: with_prefix(cmd.id(), "evd")?,
            };
            let count = sqlx::query("INSERT INTO billium_execution_provider_evidence
                (id,namespace,revision_ref,provider_event_id,secure_payload_ref,payload_digest,received_at)
                SELECT $1,namespace,revision_ref,$4,$5,$6,$7::text::timestamptz FROM billium_execution_merchant_revision
                WHERE namespace=$2 AND revision_ref=$3")
                .bind(work.evidence_ref.as_str()).bind(&ctx.namespace).bind(frame.merchant_revision_ref)
                .bind(frame.provider_event_id).bind(frame.secure_payload_ref).bind(frame.payload_digest)
                .bind(request.at.to_string()).execute(tx.conn()).await.map_err(unavailable)?.rows_affected();
            if count != 1 {
                return Err(ProblemCode::ReferenceUnknown.into());
            }
            let receipt = record(
                &mut tx,
                &cmd,
                "custody_accepted",
                JsonObject::encode(&work)?,
                Some(("execution.callback.queued.v1", request.at)),
            )
            .await?;
            tx.commit().await.map_err(problem)?;
            Ok(receipt)
        })
    }
}

/// Read the immutable archived frame and the merchant that owned its route.
impl SemanticQuery<ReduceCallback> for PgExecution {
    type Context = ExecutionContext;
    type Output = (ArchivedCallback, MerchantRevision);
    fn execute<'a>(
        &'a self,
        ctx: &'a ExecutionContext,
        work: ReduceCallback,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            let mut tx = self
                .store
                .begin_read(&ctx.financial.scope)
                .await
                .map_err(problem)?;
            let (merchant,event,archive,digest): (String,String,String,String) = sqlx::query_as(
                "SELECT m.body,e.provider_event_id,e.secure_payload_ref,e.payload_digest
                 FROM billium_execution_provider_evidence e JOIN billium_execution_merchant_revision m
                 USING (tenant_id,installation_ref,seller_ref,environment,namespace,revision_ref)
                 WHERE e.namespace=$1 AND e.id=$2")
                .bind(&ctx.namespace).bind(work.evidence_ref.as_str()).fetch_optional(tx.conn())
                .await.map_err(unavailable)?.ok_or(ProblemCode::ReferenceUnknown)?;
            tx.commit().await.map_err(problem)?;
            let merchant: MerchantRevision = JsonObject::parse(merchant.as_bytes())?.decode()?;
            Ok((
                ArchivedCallback {
                    merchant_revision_ref: merchant.revision_ref.clone(),
                    provider_event_id: event,
                    secure_payload_ref: archive,
                    payload_digest: digest,
                },
                merchant,
            ))
        })
    }
}

struct Reduce<'a> {
    ctx: &'a ExecutionContext,
    frame: ArchivedCallback,
    verified: Result<VerifiedCharge, ProblemCode>,
    at: UtcTimestamp,
}

fn digest(value: &Value) -> Result<String, ProblemCode> {
    scan_json_strict(value.to_string().as_bytes())
        .and_then(|v| v.envelope_digest("contentDigest"))
        .map_err(|_| ProblemCode::ValidationInvalid)
}

fn partition_ref(
    scope: &crate::TenantScope,
    source: &str,
    lineage: &str,
    root_operation: &str,
) -> Result<String, ProblemCode> {
    let identity = json!({
        "schema": "billium.execution.observation-partition.v1",
        "installationRef": scope.installation,
        "sellerRef": scope.seller,
        "environment": scope.environment,
        "sourceAuthority": source,
        "sourceLineage": lineage,
        "rootOperationRef": root_operation
    });
    Ok(digest(&identity)?.replacen("sha256:", "execution-charge:", 1))
}

fn observation(
    reduce: &Reduce<'_>,
    root: &Reservation,
    effect: &VerifiedCharge,
    cmd: &FinancialCommand,
    work: &ReduceCallback,
    emission: &material::Emission,
    requested: Money,
) -> Result<JsonObject, ProblemCode> {
    let scope = &reduce.ctx.financial.scope;
    let source = &root.admission.merchant.route.executor_ref;
    let lineage = &emission.lineage;
    let partition = partition_ref(scope, source, lineage, &root.intent.operation_ref)?;
    let snapshot = &effect.material;
    let refund = snapshot.action == PaymentAction::Refund;
    let mut body = json!({"schema":"payment.observation.v1","eventId":&cmd.id().as_str()[4..],
        "sourceAuthority":source,"sourceLineage":lineage,"partitionRef":partition,"sourceSequence":emission.sequence,
        "installationRef":scope.installation,"environment":scope.environment,"sellerRef":scope.seller,
        "operationRef":effect.operation_ref,"businessIntentRef":root.intent.intent_ref,"operationRevision":emission.revision,
        "requested":MoneyWire(requested),"providerAccountRef":effect.merchant_account_ref,
        "operationKind":if refund {"refund"} else {"charge"},"state":snapshot.state.wire(),"currency":effect.money.currency,
        "authorizedTotal":MoneyWire(if refund {effect.money} else {snapshot.authorized_total}),
        "capturedTotal":MoneyWire(if refund {effect.money} else {snapshot.captured_total}),
        "refundedTotal":MoneyWire(if refund {Money::new(0,effect.money.currency)} else {snapshot.refunded_total}),
        "evidenceRef":work.evidence_ref,"observedAt":effect.observed_at,"recordedAt":reduce.at});
    if refund {
        body["originalPaymentRef"] = root.intent.operation_ref.clone().into();
    }
    body["contentDigest"] = digest(&body)?.into();
    let payload = JsonObject::encode(&body)?;
    PaymentObservation::decode(&payload.canonical()?)?;
    Ok(payload)
}

impl FinancialOperation<TenantTx> for Reduce<'_> {
    const KIND: &'static str = "execution.callback.reduce.v1";
    const MODULES: &'static [&'static str] = &["execution", "platform", "ledger"];
    const CLASS: OperationClass = OperationClass::ObservedFactRecording;

    async fn apply(
        &self,
        tx: &mut TenantTx,
        cmd: &FinancialCommand,
    ) -> Result<AppliedCommand, BusinessRefusal> {
        let work: ReduceCallback = cmd.input().decode()?;
        let charge = self.verified.as_ref().map_err(|e| *e)?;
        super::provider::lock_capacity(tx, &self.ctx.namespace).await?;
        let (attempt, root, outcome, action, minor): (String, String, Option<String>, String, i64) = sqlx::query_as(
            "SELECT a.id,r.body,a.outcome,a.action,a.requested_minor FROM billium_execution_attempt a JOIN billium_execution_reservation r
             ON r.id=a.reservation_ref WHERE a.namespace=$1 AND a.operation_ref=$2
             FOR UPDATE OF a")
            .bind(&self.ctx.namespace).bind(&charge.operation_ref).fetch_optional(tx.conn()).await
            .map_err(|e| tx.unavailable(e))?.ok_or(ProblemCode::ReferenceUnknown)?;
        let root: Reservation = JsonObject::parse(root.as_bytes())?.decode()?;
        let action: PaymentAction =
            serde_json::from_value(action.into()).map_err(|_| ProblemCode::LookupUnavailable)?;
        let attempt_id = billium_core::PrefixedUlid::parse(&attempt)
            .map_err(|_| ProblemCode::LookupUnavailable)?;
        let built_attempt = PaymentAttempt {
            attempt_ref: attempt_id,
            reservation: root.clone(),
            operation: ProviderOperation {
                reservation_ref: root.reservation_ref.clone(),
                operation_ref: charge.operation_ref.clone(),
                action,
                money: Money::new(minor, root.intent.money.currency),
            },
        };
        let expectation =
            quarantine::validate_strict(tx, self.ctx, &self.frame, charge, &built_attempt).await?;
        let _ = expectation;
        let snapshot = charge
            .validate_attempt(&self.frame, &built_attempt)
            .map_err(|code| BusinessRefusal {
                problem: code,
                detail: String::new(),
            })?;
        if let Some(prior) =
            material::prior(tx, &self.ctx.namespace, charge, snapshot, &work).await?
        {
            return Ok(applied(
                cmd,
                "payment.observation.v1",
                prior,
                self.at,
                false,
            )?);
        }
        if (outcome.as_deref() == Some("confirmed") && snapshot.state != CallbackState::Succeeded)
            || (outcome.as_deref() == Some("declined")
                && matches!(
                    snapshot.state,
                    CallbackState::Pending | CallbackState::Unknown
                ))
        {
            return Err(ProblemCode::ObservationConflict.into());
        }
        let emission = material::next(tx, self.ctx, &root, charge, snapshot).await?;
        let child = matches!(action, PaymentAction::Capture | PaymentAction::Void);
        let payload = if child {
            material::effect(self, &root, charge, &work, emission.revision)?
        } else {
            observation(
                self,
                &root,
                charge,
                cmd,
                &work,
                &emission,
                Money::new(minor, charge.money.currency),
            )?
        };
        let closed = if snapshot.state == CallbackState::Succeeded
            && matches!(action, PaymentAction::Execute | PaymentAction::Authorize)
        {
            super::invoice_payment_query::closed_basis_violation(tx, &self.ctx.namespace, &attempt)
                .await?
        } else {
            None
        };
        let late = if snapshot.state == CallbackState::Succeeded
            && matches!(action, PaymentAction::Execute | PaymentAction::Authorize)
        {
            super::invoice_payment_query::late_confirmation_violation(
                tx,
                &self.ctx.namespace,
                &attempt,
                charge.observed_at,
            )
            .await?
        } else {
            None
        };
        let exception = transition::exception(charge, &root, minor, outcome.as_deref())
            .or_else(|| closed.map(transition::Exception::closed_basis))
            .or_else(|| late.map(transition::Exception::late_after_deadline))
            .or_else(|| {
                emission
                    .contradictory
                    .then(transition::Exception::contradictory)
            });
        let payload = transition::annotate(payload, exception.as_ref(), &work, &emission)?;
        let merchant = &root.admission.merchant;
        if snapshot.state == CallbackState::Succeeded
            && matches!(
                action,
                PaymentAction::Execute | PaymentAction::Capture | PaymentAction::Refund
            )
        {
            let created = sqlx::query("INSERT INTO billium_execution_cash_effect
            (id,namespace,driver_ref,account_ref,stable_effect_id,attempt_ref,evidence_ref,actual_minor,currency,observation)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT DO NOTHING")
            .bind(with_prefix(cmd.id(),"fct")?.as_str()).bind(&self.ctx.namespace).bind(&merchant.driver_ref)
            .bind(&merchant.account_ref).bind(&charge.stable_effect_id).bind(&attempt).bind(work.evidence_ref.as_str())
            .bind(charge.money.minor).bind(charge.money.currency.to_string()).bind(payload.canonical()?)
            .execute(tx.conn()).await.map_err(unavailable)?.rows_affected() == 1;
            if !created {
                let original: (i64, String) = sqlx::query_as(
                    "SELECT actual_minor,currency FROM billium_execution_cash_effect
                WHERE attempt_ref=$1 AND stable_effect_id=$2 AND namespace=$3",
                )
                .bind(&attempt)
                .bind(&charge.stable_effect_id)
                .bind(&self.ctx.namespace)
                .fetch_optional(tx.conn())
                .await
                .map_err(unavailable)?
                .ok_or(ProblemCode::ObservationConflict)?;
                if original != (charge.money.minor, charge.money.currency.to_string()) {
                    return Err(ProblemCode::ObservationConflict.into());
                }
            }
        }
        transition::finish(
            tx,
            &self.ctx.namespace,
            &attempt,
            charge,
            minor,
            outcome.as_deref(),
            exception.is_some(),
        )
        .await?;
        material::record(tx, self.ctx, &root, charge, &work, &emission, &payload).await?;
        let mut result = applied(
            cmd,
            if child {
                "payment.effect.outcome.v1"
            } else {
                "payment.observation.v1"
            },
            payload,
            self.at,
            true,
        )?;
        if let Some(exception) = exception {
            transition::publish(tx, self, cmd, &root, charge, &work, &exception, &mut result)
                .await?;
        }
        Ok(result)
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

impl CommandBus<ExecutionCommand<ReduceCallback>> for PgExecution {
    type Context = ExecutionContext;
    type Receipt = CommandReceipt;
    fn dispatch<'a>(
        &'a self,
        ctx: &'a ExecutionContext,
        key: &'a str,
        request: ExecutionCommand<ReduceCallback>,
    ) -> PortFuture<'a, CommandReceipt> {
        Box::pin(async move {
            let (cmd, key) = prepare(
                request.id,
                &[&ctx.financial.scope.installation, &ctx.namespace],
                key,
                &request.input,
            )?;
            let (frame, merchant) = self.execute(ctx, request.input.clone()).await?;
            let work = request.input;
            let verified = match &self.verifier {
                Some(verifier) => verifier
                    .verify_charge(&ctx.financial, &ctx.namespace, &merchant, &frame)
                    .await
                    .map_err(|p| p.code()),
                None => Err(ProblemCode::RecoveryRequired),
            };
            let op_hint = verified.as_ref().ok().map(|c| c.operation_ref.clone());
            let att_hint = verified
                .as_ref()
                .ok()
                .and_then(|c| c.attempt_ref.as_ref().map(|a| a.as_str().to_owned()));
            let result = PgFinancialRunner::new(
                self.store.clone(),
                Reduce {
                    ctx,
                    frame: frame.clone(),
                    verified,
                    at: request.at,
                },
            )
            .dispatch(&ctx.financial, &key, cmd)
            .await;
            quarantine::record_if_refused(
                &self.store,
                ctx,
                &work,
                &frame,
                op_hint.as_deref(),
                att_hint.as_deref(),
                &result,
                request.at,
            )
            .await;
            result
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn original_root_and_source_select_the_donor_partition() -> Result<(), ProblemCode> {
        let scope =
            crate::TenantScope::new("ten_01J00000000000000000000000", "inst", "seller-a", "test")?;
        let lineage =
            "execution-lineage:714509dbb46c819a3030b2e939b8a7ae4a877474e478b944b4107be8cf802ff3";
        let root = partition_ref(&scope, "remote-billium", lineage, "root-a")?;
        assert_eq!(
            root,
            "execution-charge:5daa9257b398a1154201ca142d1ec6fc7913d56372d21bb58fffab1f2c6baa39"
        );
        assert_ne!(
            root,
            partition_ref(&scope, "remote-billium", lineage, "root-b")?
        );
        Ok(())
    }
}
