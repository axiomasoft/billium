use super::{DynamicResult, Value, json, payment_fact, request_id, required_text};
use billium_store_pg::{CapabilityFlags, multiseller::ScopedTx};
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

pub(super) async fn execute(
    tx: &mut ScopedTx<'_>,
    caps: CapabilityFlags,
    op: &str,
    input: &Value,
    key: &str,
    cause: &str,
    seq: i64,
) -> DynamicResult<Value> {
    match op {
        "dispatchPayment" if caps.outgoing_payments => {
            required_text(input, "provider")?;
            required_text(input, "execution_id")?;
            let task =
                request_id(jiff::Timestamp::now(), "tsk").map_err(|_| (503, "id_unavailable"))?;
            tx.enqueue(
                task.as_str(),
                "dispatch_payment",
                key,
                cause,
                &input.to_string(),
                seq,
            )
            .await?;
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
                return payment_fact(tx, result, true, seq).await;
            }
            Ok(json!({"task_id":id,"state":if complete {"completed"} else {"leased"}}))
        }
        _ => Err((403, "operation_denied").into()),
    }
}
