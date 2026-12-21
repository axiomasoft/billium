use super::*;
use billium_execution::{ResolveExecutionHold, VerifiedCharge};
use billium_platform::OperationClass;
use serde_json::json;

impl CommandBus<ExecutionCommand<ResolveExecutionHold>> for PgExecution {
    type Context = ExecutionContext;
    type Receipt = CommandReceipt;
    fn dispatch<'a>(
        &'a self,
        ctx: &'a ExecutionContext,
        key: &'a str,
        request: ExecutionCommand<ResolveExecutionHold>,
    ) -> PortFuture<'a, CommandReceipt> {
        Box::pin(async move {
            if !ctx.manage {
                return Err(ProblemCode::AuthDenied.into());
            }
            let (cmd, key) = prepare(
                request.id,
                &[&ctx.financial.scope.installation, &ctx.namespace],
                key,
                &request.input,
            )?;
            PgFinancialRunner::new(
                self.store.clone(),
                Resolve {
                    ctx,
                    at: request.at,
                },
            )
            .dispatch(&ctx.financial, &key, cmd)
            .await
        })
    }
}

struct Resolve<'a> {
    ctx: &'a ExecutionContext,
    at: UtcTimestamp,
}

impl FinancialOperation<TenantTx> for Resolve<'_> {
    const KIND: &'static str = "execution.hold.resolve.v1";
    const MODULES: &'static [&'static str] = &["platform", "execution"];
    const CLASS: OperationClass = OperationClass::ObservedFactRecording;

    async fn apply(
        &self,
        tx: &mut TenantTx,
        cmd: &FinancialCommand,
    ) -> Result<AppliedCommand, BusinessRefusal> {
        let request: ResolveExecutionHold = cmd.input().decode()?;
        if !valid_reference(&request.resolution_ref)
            || !valid_reference(&request.evidence_ref)
            || request.material_refs.is_empty()
        {
            return Err(ProblemCode::ValidationInvalid.into());
        }
        let namespace = &self.ctx.namespace;
        provider::lock_capacity(tx, namespace).await?;
        let prior: Option<(String, String)> = sqlx::query_as(
            "SELECT request,payload FROM billium_execution_hold_resolution
            WHERE namespace=$1 AND resolution_ref=$2",
        )
        .bind(namespace)
        .bind(&request.resolution_ref)
        .fetch_optional(tx.conn())
        .await
        .map_err(unavailable)?;
        let canonical = JsonObject::encode(&request)?.canonical()?;
        if let Some((prior, payload)) = prior {
            if prior != canonical {
                return Err(ProblemCode::IdempotencyConflict.into());
            }
            return Ok(applied(
                cmd,
                Self::KIND,
                JsonObject::parse(payload.as_bytes())?,
                self.at,
                false,
            )?);
        }
        let rows: Vec<(String,String)> = sqlx::query_as("SELECT evidence_ref,material FROM
            (SELECT DISTINCT ON (root_ref) root_ref,evidence_ref,material FROM billium_execution_callback_material
            WHERE namespace=$1 ORDER BY root_ref,provider_revision DESC,evidence_ref DESC) frontier ORDER BY evidence_ref")
            .bind(namespace).fetch_all(tx.conn()).await.map_err(unavailable)?;
        let mut supplied: Vec<&str> = request.material_refs.iter().map(|id| id.as_str()).collect();
        supplied.sort_unstable();
        if supplied != rows.iter().map(|row| row.0.as_str()).collect::<Vec<_>>() {
            return Err(ProblemCode::ObservationConflict.into());
        }
        for (_, material) in &rows {
            let effect: VerifiedCharge = JsonObject::parse(material.as_bytes())?.decode()?;
            if matches!(
                effect.material()?.state,
                billium_execution::CallbackState::Pending
                    | billium_execution::CallbackState::Unknown
            ) {
                return Err(ProblemCode::RecoveryRequired.into());
            }
        }
        // A late child can prove a discrepancy without advancing its root's
        // provider revision. Its evidence is outside the root frontier above.
        let exceptional: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM billium_execution_callback_material
             WHERE namespace=$1 AND payload::jsonb ? 'discrepancy')",
        )
        .bind(namespace)
        .fetch_one(tx.conn())
        .await
        .map_err(unavailable)?;
        if exceptional && !request.acknowledge_exceptional {
            return Err(ProblemCode::RecoveryRequired.into());
        }
        // Validate the numeric total against the ceiling before narrowing.
        // Exceptional captures across several roots may exceed even i64::MAX.
        let held: i64 = sqlx::query_scalar("WITH rebuilt AS (
            SELECT coalesce(sum(greatest(captured,greatest(0,authorized-voided))),0) AS total FROM (
            SELECT r.id,
            coalesce(max(CASE WHEN a.action='cancel' AND a.outcome='confirmed' THEN 0
                WHEN a.action IN ('execute','authorize') THEN
                CASE WHEN a.outcome='declined' THEN 0 ELSE coalesce(a.actual_minor,a.requested_minor) END END),
                (r.body::jsonb->'intent'->'money'->>'minor')::bigint) authorized,
            coalesce(sum(coalesce(a.actual_minor,a.requested_minor)) FILTER (WHERE a.action IN ('execute','capture') AND a.outcome='confirmed'),0) captured,
            coalesce(sum(coalesce(a.actual_minor,a.requested_minor)) FILTER (WHERE a.action='void' AND a.outcome='confirmed'),0) voided
            FROM billium_execution_reservation r LEFT JOIN billium_execution_attempt a ON a.reservation_ref=r.id
            WHERE r.namespace=$1 GROUP BY r.id) roots)
            UPDATE billium_execution_capacity SET financial_hold=false,held_minor=rebuilt.total::bigint
            FROM rebuilt WHERE namespace=$1 AND financial_hold AND ceiling_minor >= rebuilt.total
            RETURNING held_minor",
        )
        .bind(namespace)
        .fetch_optional(tx.conn())
        .await
        .map_err(unavailable)?
        .ok_or(ProblemCode::RecoveryRequired)?;
        let payload = JsonObject::encode(
            &json!({"resolution":request,"heldMinor":held.to_string(),"exceptionalAcknowledged":exceptional}),
        )?;
        sqlx::query("INSERT INTO billium_execution_hold_resolution (namespace,resolution_ref,request,payload)
            VALUES ($1,$2,$3,$4)").bind(namespace).bind(&request.resolution_ref).bind(canonical).bind(payload.canonical()?)
            .execute(tx.conn()).await.map_err(unavailable)?;
        Ok(applied(cmd, Self::KIND, payload, self.at, true)?)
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
