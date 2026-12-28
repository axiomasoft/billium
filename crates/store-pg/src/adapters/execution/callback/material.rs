use super::*;

pub(super) struct Emission {
    pub contradictory: bool,
    pub lineage: String,
    pub sequence: Option<i64>,
    pub revision: i64,
}

pub(super) async fn prior(
    tx: &mut TenantTx,
    namespace: &str,
    effect: &VerifiedCharge,
    material: &VerifiedMaterial,
    work: &ReduceCallback,
) -> Result<Option<JsonObject>, BusinessRefusal> {
    let prior: Option<(String, String, String)> = sqlx::query_as(
        "SELECT material,payload,evidence_ref FROM billium_execution_callback_material
         WHERE namespace=$1 AND operation_ref=$2 ORDER BY provider_revision DESC LIMIT 1",
    )
    .bind(namespace)
    .bind(&effect.operation_ref)
    .fetch_optional(tx.conn())
    .await
    .map_err(unavailable)?;
    let Some((prior, payload, evidence_ref)) = prior else {
        return Ok(None);
    };
    let prior = stored_charge(&prior)?;
    let snapshot = prior.material;
    if snapshot.state == CallbackState::Succeeded && material.state == CallbackState::Succeeded {
        if effect.money.currency != prior.money.currency {
            return Err(quarantine::refusal(
                billium_execution::CallbackMismatchReason::CurrencyMismatch,
            ));
        }
        if effect.money != prior.money {
            return Err(quarantine::refusal(
                billium_execution::CallbackMismatchReason::AmountMismatch,
            ));
        }
        if effect.stable_effect_id != prior.stable_effect_id {
            return Err(quarantine::refusal(
                billium_execution::CallbackMismatchReason::EventIdReusedWithConflict,
            ));
        }
    }
    if material.provider_revision.get() <= snapshot.provider_revision.get() {
        let historical: Option<String> = sqlx::query_scalar(
            "SELECT material FROM billium_execution_callback_material
             WHERE namespace=$1 AND operation_ref=$2 AND provider_revision=$3",
        )
        .bind(namespace)
        .bind(&effect.operation_ref)
        .bind(material.provider_revision.get())
        .fetch_optional(tx.conn())
        .await
        .map_err(unavailable)?;
        if let Some(historical) = historical {
            let historical = stored_charge(&historical)?;
            if historical.material != *material
                || historical.money != effect.money
                || historical.stable_effect_id != effect.stable_effect_id
            {
                return Err(quarantine::refusal(
                    billium_execution::CallbackMismatchReason::RevisionConflict,
                ));
            }
        }
        if (snapshot.state == CallbackState::Succeeded && material.state == CallbackState::Failed)
            || !snapshot.state.may_follow(material.state)
            || !snapshot.covers(material)
            || (material.provider_revision == snapshot.provider_revision && *material != snapshot)
        {
            return Err(quarantine::refusal(
                billium_execution::CallbackMismatchReason::RevisionConflict,
            ));
        }
        return Ok(Some(JsonObject::parse(payload.as_bytes())?));
    }
    if !material.covers(&snapshot) || !material.state.may_follow(snapshot.state) {
        return Err(quarantine::refusal(
            billium_execution::CallbackMismatchReason::RevisionConflict,
        ));
    }
    if material.totals() == snapshot.totals()
        && material.state == snapshot.state
        && effect.money == prior.money
        && effect.stable_effect_id == prior.stable_effect_id
    {
        let frontier: String = sqlx::query_scalar(
            "SELECT material FROM billium_execution_callback_material WHERE namespace=$1
             AND root_ref=(SELECT root_ref FROM billium_execution_callback_material WHERE evidence_ref=$2)
             ORDER BY provider_revision DESC LIMIT 1",
        ).bind(namespace).bind(&evidence_ref).fetch_one(tx.conn()).await.map_err(unavailable)?;
        let frontier = stored_charge(&frontier)?;
        if !material.covers(&frontier.material) {
            return Err(quarantine::refusal(
                billium_execution::CallbackMismatchReason::RevisionConflict,
            ));
        }
        sqlx::query("INSERT INTO billium_execution_callback_material
            (evidence_ref,namespace,root_ref,operation_ref,provider_revision,operation_revision,
             source_lineage,source_sequence,material,payload)
            SELECT $1,namespace,root_ref,operation_ref,$2,operation_revision,source_lineage,NULL,$3,payload
            FROM billium_execution_callback_material WHERE evidence_ref=$4 AND namespace=$5")
            .bind(work.evidence_ref.as_str()).bind(material.provider_revision.get())
            .bind(JsonObject::encode(effect)?.canonical()?).bind(evidence_ref).bind(namespace)
            .execute(tx.conn()).await.map_err(unavailable)?;
        return Ok(Some(JsonObject::parse(payload.as_bytes())?));
    }
    Ok(None)
}

pub(super) async fn next(
    tx: &mut TenantTx,
    ctx: &ExecutionContext,
    root: &Reservation,
    effect: &VerifiedCharge,
    material: &VerifiedMaterial,
) -> Result<Emission, ProblemCode> {
    let token = ctx
        .financial
        .session
        .as_ref()
        .ok_or(ProblemCode::RecoveryRequired)?;
    let lineage = digest(&json!({"schema":"billium.execution.source-lineage.v1",
        "installationRef":ctx.financial.scope.installation,"ownerSessionRef":token.owner_session_ref,
        "deploymentGeneration":token.deployment_generation.to_string(),
        "attachmentGeneration":token.attachment_generation.to_string(),
        "authorityEpoch":token.authority_epoch.to_string(),"localSessionEpoch":token.epoch.to_string()}))?
        .replacen("sha256:", "execution-lineage:", 1);
    let frontier: Option<String> = sqlx::query_scalar(
        "SELECT material FROM billium_execution_callback_material WHERE namespace=$1 AND root_ref=$2
         ORDER BY provider_revision DESC LIMIT 1",
    ).bind(&ctx.namespace).bind(&root.intent.operation_ref)
        .fetch_optional(tx.conn()).await.map_err(unavailable)?;
    let mut totals = material.totals();
    if let Some(frontier) = frontier {
        let prior = stored_charge(&frontier)?;
        let prior = prior.material;
        let late_child = effect.operation_ref != root.intent.operation_ref
            && matches!(
                material.state,
                CallbackState::Succeeded | CallbackState::Failed
            )
            && material.provider_revision.get() < prior.provider_revision.get()
            && prior.covers(material);
        if late_child {
            // The late child adds to confirmed cash, but its own cumulative
            // snapshot may predate other accepted effects. Compare to the frontier.
            totals = prior.totals();
        } else if !material.covers(&prior)
            || (material.provider_revision.get() <= prior.provider_revision.get()
                && !prior.covers(material))
        {
            return Err(ProblemCode::ObservationConflict);
        }
    }
    // Keep SUM(bigint) as numeric. Multiple exceptional confirmations can
    // exceed i64 even though every individual effect is representable.
    let contradictory: bool = sqlx::query_scalar(
            "SELECT coalesce(sum(amount) FILTER (WHERE action='authorize'),0) > $5::bigint
             OR coalesce(sum(amount) FILTER (WHERE action IN ('capture','execute')),0) > $6::bigint
             OR coalesce(sum(amount) FILTER (WHERE action='refund'),0) > $7::bigint
             OR coalesce(sum(amount) FILTER (WHERE action='void'),0) > $8::bigint
             FROM (SELECT action,CASE WHEN operation_ref=$3 THEN $4 ELSE coalesce(actual_minor,requested_minor) END amount
             FROM billium_execution_attempt WHERE namespace=$1 AND reservation_ref=$2
             AND (outcome='confirmed' OR operation_ref=$3)) accepted",
        ).bind(&ctx.namespace).bind(root.reservation_ref.as_str()).bind(&effect.operation_ref)
            .bind(if material.state == CallbackState::Succeeded { effect.money.minor } else { 0 })
            .bind(totals[0].minor).bind(totals[1].minor).bind(totals[2].minor).bind(totals[3].minor)
            .fetch_one(tx.conn()).await.map_err(unavailable)?;
    let (sequence, revision): (i64, i64) = sqlx::query_as(
        "SELECT coalesce(max(source_sequence) FILTER (WHERE source_lineage=$3),0)+1,
         coalesce(max(operation_revision) FILTER (WHERE operation_ref=$4),0)+1
         FROM billium_execution_callback_material WHERE namespace=$1 AND root_ref=$2",
    )
    .bind(&ctx.namespace)
    .bind(&root.intent.operation_ref)
    .bind(&lineage)
    .bind(&effect.operation_ref)
    .fetch_one(tx.conn())
    .await
    .map_err(unavailable)?;
    if sequence > 9_007_199_254_740_991 || revision > 9_007_199_254_740_991 {
        return Err(ProblemCode::RecoveryRequired);
    }
    Ok(Emission {
        contradictory,
        lineage,
        sequence: (!matches!(
            material.action,
            PaymentAction::Capture | PaymentAction::Void
        ))
        .then_some(sequence),
        revision,
    })
}

pub(super) fn effect(
    reduce: &Reduce<'_>,
    root: &Reservation,
    effect: &VerifiedCharge,
    work: &ReduceCallback,
    revision: i64,
) -> Result<JsonObject, ProblemCode> {
    let scope = &reduce.ctx.financial.scope;
    let kind = if effect.material.action == PaymentAction::Capture {
        "capture"
    } else {
        "void_authorization"
    };
    let mut body = json!({"schema":"payment.effect.outcome.v1","installationRef":scope.installation,
        "environment":scope.environment,"sellerRef":scope.seller,"operationRef":effect.operation_ref,
        "originalOperationRef":root.intent.operation_ref,"operationKind":kind,"revision":revision,
        "status":effect.material.state.wire(),"money":MoneyWire(effect.money),
        "effectTotal":serde_json::to_value(MoneyWire(effect.money)).map_err(|_| ProblemCode::ValidationInvalid)?["amount"],
        "bindingRevision":root.admission.merchant.revision_ref,"merchantAccountRef":effect.merchant_account_ref,
        "providerEvidenceRef":work.evidence_ref,"occurredAt":effect.observed_at});
    body["digest"] = scan_json_strict(body.to_string().as_bytes())
        .and_then(|value| value.envelope_digest("digest"))
        .map_err(|_| ProblemCode::ValidationInvalid)?
        .into();
    JsonObject::encode(&body)
}

pub(super) async fn record(
    tx: &mut TenantTx,
    ctx: &ExecutionContext,
    root: &Reservation,
    effect: &VerifiedCharge,
    work: &ReduceCallback,
    emission: &Emission,
    payload: &JsonObject,
) -> Result<(), ProblemCode> {
    sqlx::query(
        "INSERT INTO billium_execution_callback_material
        (evidence_ref,namespace,root_ref,operation_ref,provider_revision,operation_revision,
         source_lineage,source_sequence,material,payload) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
    )
    .bind(work.evidence_ref.as_str())
    .bind(&ctx.namespace)
    .bind(&root.intent.operation_ref)
    .bind(&effect.operation_ref)
    .bind(effect.material.provider_revision.get())
    .bind(emission.revision)
    .bind(&emission.lineage)
    .bind(emission.sequence)
    .bind(JsonObject::encode(effect)?.canonical()?)
    .bind(payload.canonical()?)
    .execute(tx.conn())
    .await
    .map_err(unavailable)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_provider_state_never_implies_a_successful_charge() -> Result<(), ProblemCode> {
        let money = json!({"currency":"RUB","minor":"7"});
        let zero = json!({"currency":"RUB","minor":"0"});
        let mut body = json!({"providerEventId":"event","stableEffectId":"charge","operationRef":"op",
            "merchantAccountRef":"merchant","money":money,"observedAt":"2026-11-17T00:00:00Z"});
        let reject = |value: &Value| {
            assert!(serde_json::from_value::<VerifiedCharge>(value.clone()).is_err());
            assert_eq!(
                stored_charge(&value.to_string()),
                Err(ProblemCode::LookupUnavailable)
            );
        };
        reject(&body);
        body["material"] = json!({
            "action":"execute","providerRevision":"1","authorizedTotal":money,
            "capturedTotal":money,"refundedTotal":zero,"voidedTotal":zero
        });
        reject(&body);
        for alias in ["declined", "no_effect"] {
            body["material"]["state"] = json!(alias);
            reject(&body);
        }
        body["material"]["state"] = json!("succeeded");
        assert_eq!(
            stored_charge(&body.to_string())?.material.state,
            CallbackState::Succeeded
        );
        Ok(())
    }
}
