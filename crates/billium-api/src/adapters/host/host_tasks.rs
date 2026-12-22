use super::{
    AdoptedSession, DynamicResult, Value, host, json, payment_fact, request_id, required_text,
};
use billium_core::{DecimalId, Money, ProblemCode};
use billium_execution::{FiscalOperation, ProviderOutcome};
use billium_store_pg::{CapabilityFlags, MultiSellerScope, multiseller::ScopedTx};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lease {
    kinds: Vec<String>,
    max: i32,
    lease_ttl_sec: i32,
}

fn allowed(kind: &str, c: CapabilityFlags) -> bool {
    match kind {
        "dispatch_payment" => c.outgoing_payments,
        "render_document" => c.documents || c.receivables,
        "fiscalize" | "deliver_edo" => c.execution,
        _ => false,
    }
}

async fn enqueue(
    tx: &mut ScopedTx<'_>,
    kind: &str,
    payload: &Value,
    key: &str,
    cause: &str,
    seq: i64,
) -> DynamicResult<Value> {
    let task = request_id(jiff::Timestamp::now(), "tsk").map_err(|_| (503, "id_unavailable"))?;
    tx.enqueue(task.as_str(), kind, key, cause, &payload.to_string(), seq)
        .await?;
    Ok(json!(task))
}

fn fiscal_effect(
    scope: &MultiSellerScope,
    caps: CapabilityFlags,
    fact: &Value,
    input: &Value,
) -> DynamicResult<Option<(i64, Value)>> {
    if !allowed("fiscalize", caps) || input["outcome"] != json!(ProviderOutcome::Confirmed) {
        return Ok(None);
    }
    let Some(operation) = FiscalOperation::from_payment(host::decode(input["action"].clone())?)
    else {
        return Ok(None);
    };
    let money: Money = host::decode(input["money"].clone())?;
    if money.minor <= 0 {
        return Err(ProblemCode::ValidationInvalid.into());
    }
    let original: DecimalId = host::decode(fact["payment_journal_seq"].clone())?;
    let mut row = host::scoped(scope);
    row["payload"] = json!({
        "provider":required_text(input, "provider")?,
        "external_payment_ref":required_text(input, "external_payment_ref")?,
        "payment_journal_seq":fact["payment_journal_seq"],
        "operation":operation,"receiptKind":operation.receipt_kind(),"money":money
    });
    Ok(Some((original.get(), row)))
}

pub(super) async fn payment_status(
    tx: &mut ScopedTx<'_>,
    selector: &Value,
) -> DynamicResult<Value> {
    let query: crate::application::PaymentSelector = host::decode(selector.clone())?;
    let external = &query.payment_ref;
    let provider = query.source_authority.as_deref();
    if !super::bounded_reference(external) || provider.is_some_and(|p| !super::bounded_reference(p))
    {
        return Err((400, "invalid_reference").into());
    }
    let matches = tx.payment_status(external, provider).await?;
    match matches.as_slice() {
        [] => Err((404, "payment_not_found").into()),
        [(source, seq, corroborated)] => Ok(json!({
            "paymentRef":external, "sourceAuthority":source,
            "payment_journal_seq":seq.to_string(), "corroborated":corroborated
        })),
        _ => Err((409, "ambiguous_payment_reference").into()),
    }
}

pub(super) async fn record_payment(
    tx: &mut ScopedTx<'_>,
    session: &AdoptedSession,
    input: &Value,
    outgoing: bool,
    key: &str,
    cause: &str,
    seq: i64,
) -> DynamicResult<Value> {
    let mut fact = payment_fact(tx, input, outgoing, seq).await?;
    // Either source may supply the first confirmation. Both attest the same
    // original payment sequence, so only its first fiscal effect queues work.
    let scope = session.scope();
    if let Some((original, row)) = fiscal_effect(scope, session.caps(), &fact, input)?
        && host::append(tx, scope, "fiscalize", original, row.clone()).await?
    {
        fact["fiscal_task_id"] = enqueue(tx, "fiscalize", &row["payload"], key, cause, seq).await?;
    }
    Ok(fact)
}

pub(super) async fn execute(
    tx: &mut ScopedTx<'_>,
    session: &AdoptedSession,
    op: &str,
    input: &Value,
    key: &str,
    cause: &str,
    seq: i64,
) -> DynamicResult<Value> {
    let caps = session.caps();
    match op {
        "dispatchPayment" if caps.outgoing_payments => {
            required_text(input, "provider")?;
            required_text(input, "execution_id")?;
            let task = enqueue(tx, "dispatch_payment", input, key, cause, seq).await?;
            Ok(json!({"task_id":task}))
        }
        "leaseHostTasks" => {
            let Lease {
                kinds,
                max,
                lease_ttl_sec,
            } = serde_json::from_value(input.clone()).map_err(|_| (400, "invalid_lease"))?;
            if !kinds.iter().all(|kind| allowed(kind, caps)) {
                return Err((403, "task_kind_denied").into());
            }
            let mut tasks = Vec::new();
            for task in tx.lease(&kinds, max, lease_ttl_sec, seq).await? {
                let payload: Value =
                    serde_json::from_str(&task.payload).map_err(|_| (503, "invalid_payload"))?;
                tasks.push(
                    json!({"task_id":task.task_id,"kind":task.kind,"payload":payload,
                    "lease_token":task.lease_token,"authority_epoch":task.authority_epoch,
                    "idempotency_key":task.idempotency_key,"causation_ref":task.causation_ref,
                    "journal_seq":task.journal_seq.to_string()}),
                );
            }
            Ok(json!({"tasks":tasks}))
        }
        "heartbeatHostTask" | "completeHostTask" => {
            let id = required_text(input, "task_id")?;
            let token = required_text(input, "lease_token")?;
            let complete = op == "completeHostTask";
            let result = &input["result"];
            if complete && !result.is_object() {
                return Err((400, "invalid_result").into());
            }
            let value = complete.then(|| result.to_string());
            let kind = tx.update_lease(id, token, value.as_deref(), seq).await?;
            if !allowed(&kind, caps) {
                return Err((403, "task_kind_denied").into());
            }
            if complete && kind == "dispatch_payment" {
                return record_payment(tx, session, result, true, key, cause, seq).await;
            }
            Ok(json!({"task_id":id,"state":if complete {"completed"} else {"leased"}}))
        }
        _ => Err((403, "operation_denied").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> MultiSellerScope {
        MultiSellerScope {
            tenant_id: "tenant".into(),
            installation_ref: "inst".into(),
            environment: "test".into(),
            seller_ref: "school:A".into(),
        }
    }

    #[test]
    fn both_sources_bind_the_same_fiscal_effect_to_the_original_payment() {
        let scope = scope();
        let caps = CapabilityFlags {
            execution: true,
            ..Default::default()
        };
        let mut fact = json!({"corroborated":false,"payment_journal_seq":"9007199254740993"});
        let mut input = json!({"provider":"psp","external_payment_ref":"payment",
            "outcome":"confirmed","money":{"minor":"123","currency":"RUB"}});
        for (action, operation, kind) in [
            ("execute", "charge", "sale"),
            ("capture", "capture", "sale"),
            ("refund", "refund", "refund"),
        ] {
            input["action"] = action.into();
            let mut row = host::scoped(&scope);
            row["payload"] = json!({
                "provider":"psp","external_payment_ref":"payment","payment_journal_seq":"9007199254740993",
                "operation":operation,"receiptKind":kind,"money":{"minor":"123","currency":"RUB"}
            });
            for corroborated in [false, true] {
                fact["corroborated"] = corroborated.into();
                assert_eq!(
                    fiscal_effect(&scope, caps, &fact, &input).ok(),
                    Some(Some((9_007_199_254_740_993, row.clone())))
                );
            }
        }
        assert!(matches!(
            fiscal_effect(&scope, CapabilityFlags::default(), &fact, &input),
            Ok(None)
        ));
    }

    #[test]
    fn no_fiscal_task_for_declines_non_cash_actions_or_invalid_money() {
        let caps = CapabilityFlags {
            execution: true,
            ..Default::default()
        };
        let fact = json!({"corroborated":false,"payment_journal_seq":"1"});
        let mut input = json!({"provider":"psp","external_payment_ref":"payment","action":"capture","outcome":"declined"});
        assert!(matches!(
            fiscal_effect(&scope(), caps, &fact, &input),
            Ok(None)
        ));
        input["outcome"] = "confirmed".into();
        for action in ["authorize", "void", "cancel"] {
            input["action"] = action.into();
            assert!(matches!(
                fiscal_effect(&scope(), caps, &fact, &input),
                Ok(None)
            ));
        }
        input["action"] = "capture".into();
        for minor in [json!("0"), json!("-1"), json!(123)] {
            input["money"] = json!({"minor":minor,"currency":"RUB"});
            assert!(fiscal_effect(&scope(), caps, &fact, &input).is_err());
        }
    }
}
