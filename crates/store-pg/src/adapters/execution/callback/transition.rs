use super::*;

pub(super) struct Exception {
    reason: &'static str,
    amount: i64,
}

impl Exception {
    pub(super) fn contradictory() -> Self {
        Self {
            reason: "known_child_effects_exceed_cumulative",
            amount: 0,
        }
    }

    pub(super) fn late_after_deadline(reason: &'static str) -> Self {
        Self { reason, amount: 0 }
    }

    pub(super) fn closed_basis(reason: &'static str) -> Self {
        Self { reason, amount: 0 }
    }
}

pub(super) fn exception(
    charge: &VerifiedCharge,
    root: &Reservation,
    requested: i64,
    outcome: Option<&str>,
) -> Option<Exception> {
    let material = &charge.material;
    let authorized = material.authorized_total.minor.min(root.intent.money.minor);
    let available = authorized
        .saturating_sub(material.voided_total.minor)
        .max(0);
    let capture = material
        .captured_total
        .minor
        .saturating_sub(available)
        .max(0);
    let refund = material
        .refunded_total
        .minor
        .saturating_sub(material.captured_total.minor)
        .max(0);
    let exception = if refund > 0 {
        Some(("over_refund", refund))
    } else if capture > 0 {
        Some(("over_capture", capture))
    } else if outcome == Some("declined") && material.state == CallbackState::Succeeded {
        Some(("late_positive_after_no_effect", 0))
    } else if material.authorized_total.minor > root.intent.money.minor {
        Some(("authorization_exceeds_request", 0))
    } else if material.voided_total.minor > authorized {
        Some(("excess_release", 0))
    } else if charge.money.minor > requested {
        Some(("operation_amount_exceeds_request", 0))
    } else {
        None
    };
    exception.map(|(reason, amount)| Exception { reason, amount })
}

pub(super) fn annotate(
    payload: JsonObject,
    exception: Option<&Exception>,
    work: &ReduceCallback,
    emission: &material::Emission,
) -> Result<JsonObject, ProblemCode> {
    let Some(exception) = exception else {
        return Ok(payload);
    };
    let mut body: Value = payload.decode()?;
    body["discrepancy"] = json!({"discrepancyRef":work.evidence_ref,"kind":exception.reason,
        "revision":emission.revision,"acceptedTotals":{},"verifiedExternalFacts":[]});
    let key = if body["schema"] == "payment.observation.v1" {
        "contentDigest"
    } else {
        "digest"
    };
    body[key] = scan_json_strict(body.to_string().as_bytes())
        .and_then(|value| value.envelope_digest(key))
        .map_err(|_| ProblemCode::ValidationInvalid)?
        .into();
    JsonObject::encode(&body)
}

pub(super) async fn finish(
    tx: &mut TenantTx,
    namespace: &str,
    attempt: &str,
    charge: &VerifiedCharge,
    requested: i64,
    prior: Option<&str>,
    hold: bool,
) -> Result<(), ProblemCode> {
    let material = &charge.material;
    if hold {
        sqlx::query("UPDATE billium_execution_capacity SET financial_hold=true WHERE namespace=$1")
            .bind(namespace)
            .execute(tx.conn())
            .await
            .map_err(unavailable)?;
    }
    let outcome = match material.state {
        CallbackState::Succeeded => "confirmed",
        CallbackState::Failed => "declined",
        _ => return Ok(()),
    };
    let changed = sqlx::query("UPDATE billium_execution_attempt SET outcome=$2,actual_minor=$3
        WHERE id=$1 AND (outcome IS DISTINCT FROM $2 OR (outcome='confirmed' AND actual_minor IS NULL))")
        .bind(attempt).bind(outcome).bind((charge.money.minor > 0).then_some(charge.money.minor))
        .execute(tx.conn()).await.map_err(unavailable)?.rows_affected();
    if changed == 0 {
        return Ok(());
    }
    let release = match material.action {
        PaymentAction::Execute | PaymentAction::Authorize if prior != Some("declined") => {
            requested.saturating_sub(charge.money.minor).max(0)
        }
        PaymentAction::Void if outcome == "confirmed" && prior == Some("confirmed") => {
            charge.money.minor - requested
        }
        PaymentAction::Void if outcome == "confirmed" => charge.money.minor,
        _ => 0,
    };
    if release != 0 {
        sqlx::query("UPDATE billium_execution_capacity SET
            financial_hold=financial_hold OR held_minor::numeric-$1 > ceiling_minor,
            held_minor=least(ceiling_minor,greatest(0,held_minor::numeric-$1))::bigint WHERE namespace=$2")
            .bind(release).bind(namespace).execute(tx.conn()).await.map_err(unavailable)?;
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Provenance publication shares the locked reduction coordinates"
)]
pub(super) async fn publish(
    tx: &mut TenantTx,
    reduce: &Reduce<'_>,
    cmd: &FinancialCommand,
    root: &Reservation,
    charge: &VerifiedCharge,
    work: &ReduceCallback,
    exception: &Exception,
    result: &mut AppliedCommand,
) -> Result<(), ProblemCode> {
    let prior: Vec<String> = sqlx::query_scalar(
        "SELECT payload FROM billium_outbox_event WHERE type='exposure.discrepancy.v1'
         AND payload::jsonb->>'namespace'=$1 AND payload::jsonb->>'rootOperationRef'=$2
         AND payload::jsonb->>'reason'=$3",
    )
    .bind(&reduce.ctx.namespace)
    .bind(&root.intent.operation_ref)
    .bind(exception.reason)
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)?;
    let mut previous = 0_i64;
    for body in prior {
        let prior: Value = JsonObject::parse(body.as_bytes())?.decode()?;
        let known: MoneyWire = serde_json::from_value(prior["exposureMoney"].clone())
            .map_err(|_| ProblemCode::LookupUnavailable)?;
        previous = previous
            .checked_add(known.0.minor)
            .ok_or(ProblemCode::RecoveryRequired)?;
    }
    let amount = exception.amount.saturating_sub(previous).max(0);
    if amount == 0 {
        return Ok(());
    }
    let facts: Vec<(String, String)> = sqlx::query_as("SELECT stable_effect_id,observation FROM billium_execution_cash_effect
        WHERE namespace=$1 AND attempt_ref IN (SELECT id FROM billium_execution_attempt WHERE reservation_ref=$2)
        ORDER BY stable_effect_id")
        .bind(&reduce.ctx.namespace).bind(root.reservation_ref.as_str()).fetch_all(tx.conn()).await.map_err(unavailable)?;
    let contributions = facts
        .into_iter()
        .map(|(effect, observation)| {
            let body: Value = JsonObject::parse(observation.as_bytes())?.decode()?;
            Ok(json!({"providerEffectRef":effect,"revision":"1","digest":digest(&body)?}))
        })
        .collect::<Result<Vec<_>, ProblemCode>>()?;
    if contributions.is_empty() {
        return Ok(());
    }
    result.events.push(billium_platform::OutboxEvent {
        id: crate::adapters::receivables::part_id(cmd, "evt", 1, reduce.at)?,
        topic: "exposure.discrepancy.v1".into(),
        occurred_at: charge.observed_at,
        payload: JsonObject::encode(
            &json!({"namespace":reduce.ctx.namespace,"rootOperationRef":root.intent.operation_ref,
            "businessIntentRef":root.intent.intent_ref,"reason":exception.reason,
            "exposureMoney":MoneyWire(Money::new(amount,charge.money.currency)),
            "contributingEffects":contributions,"evidenceRef":work.evidence_ref}),
        )?,
    });
    Ok(())
}
