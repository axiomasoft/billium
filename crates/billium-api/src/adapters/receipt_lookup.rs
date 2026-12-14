use super::{DynamicResult, Value, json, required_text};
use billium_store_pg::multiseller::ScopedTx;

async fn lookup(tx: &mut ScopedTx<'_>, body: &Value) -> DynamicResult<Value> {
    let (key, cause) = match body["query"].as_str() {
        Some("findCommandReceipt") => (Some(required_text(body, "commandKey")?), None),
        Some("listByCausation") => (None, Some(required_text(body, "causationRef")?)),
        _ => return Err((400, "invalid_lookup").into()),
    };
    let mut results = tx
        .lookup(key, cause)
        .await?
        .into_iter()
        .map(|r| serde_json::from_str::<Value>(&r))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| (503, "invalid_receipt"))?;
    Ok(if key.is_some() {
        json!({"receipt":results.pop()})
    } else {
        json!({"receipts":results})
    })
}

use super::{
    Admission, AdoptedSession, CommandIdentity, Envelope, LedgerHost, Store, envelope_v2_auth,
    host_tasks, payment_fact,
};
use billium_ports::{CommandBus, PortFuture, SemanticQuery};

fn canonical_digest(input: Value) -> DynamicResult<String> {
    let bytes = billium_core::scan_json_strict(input.to_string().as_bytes())
        .and_then(|doc| doc.canonical_bytes())
        .map_err(|_| (400, "invalid_digest_input"))?;
    Ok(envelope_v2_auth::body_digest(&bytes))
}

struct SellerBus<'a> {
    store: &'a Store,
    envelope: &'a Envelope,
}

pub(super) async fn dynamic_request(
    store: &Store,
    session: &AdoptedSession,
    e: &Envelope,
    body: Value,
) -> DynamicResult<Value> {
    let bus = SellerBus { store, envelope: e };
    let outcome = if e.path.ends_with("/receipts/find-command")
        || e.path.starts_with("/billium/v1/capabilities")
    {
        bus.execute(session, body).await
    } else {
        let key = e
            .command_key
            .clone()
            .or_else(|| body["commandKey"].as_str().map(str::to_owned))
            .ok_or((400, "missing_command_key"))?;
        bus.dispatch(session, &key, body).await
    };
    outcome.map_err(|_| (503, "store_unavailable"))?
}

fn outcome(
    result: DynamicResult<Value>,
) -> Result<DynamicResult<Value>, billium_core::ProblemDetails> {
    match result {
        Err(envelope_v2_auth::Failure(503, _)) => {
            Err(billium_core::ProblemCode::LookupUnavailable.into())
        }
        other => Ok(other),
    }
}

impl SemanticQuery<Value> for SellerBus<'_> {
    type Context = AdoptedSession;
    type Output = DynamicResult<Value>;
    fn execute<'a>(
        &'a self,
        session: &'a AdoptedSession,
        body: Value,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move { outcome(self.read(session, body).await) })
    }
}
impl CommandBus<Value> for SellerBus<'_> {
    type Context = AdoptedSession;
    type Receipt = DynamicResult<Value>;
    fn dispatch<'a>(
        &'a self,
        session: &'a AdoptedSession,
        key: &'a str,
        body: Value,
    ) -> PortFuture<'a, Self::Receipt> {
        Box::pin(async move { outcome(self.write(session, key, body).await) })
    }
}

impl SellerBus<'_> {
    async fn read(&self, session: &AdoptedSession, body: Value) -> DynamicResult<Value> {
        let e = self.envelope;
        let mut tx = self.store.begin_scoped(session, false).await?;
        if e.path.starts_with("/billium/v1/capabilities") {
            let value = crate::application::seller_capabilities(session, tx.current_seq().await?);
            tx.commit().await?;
            return crate::application::digest(value)
                .map_err(|_| (503, "invalid_capabilities").into());
        }
        let mut result = lookup(&mut tx, &body).await?;
        result["journal_seq"] = tx.current_seq().await?.to_string().into();
        result["seller_ref"] = e.seller_ref.clone().into();
        tx.commit().await?;
        Ok(result)
    }

    async fn write(
        &self,
        session: &AdoptedSession,
        key: &str,
        body: Value,
    ) -> DynamicResult<Value> {
        let e = self.envelope;
        if body.get("commandKey").is_some_and(|v| v != key)
            || !(1..=128).contains(&key.chars().count())
            || key.contains('\0')
        {
            return Err((400, "command_key_mismatch").into());
        }
        let cause = e.causation_ref.as_deref();
        let observation = e.path.ends_with("/observations");
        let op = if observation {
            "receiveObservation"
        } else {
            required_text(&body["command"], "operation")?
        };
        let s = session.scope();
        let opaque = canonical_digest(json!([
            s.tenant_id,
            s.installation_ref,
            s.environment,
            s.seller_ref,
            key
        ]))?;
        let digest = canonical_digest(json!([e.path, e.body_sha256, cause, e.authority_epoch]))?;
        let command = CommandIdentity {
            key,
            cause,
            class: op,
            digest: &digest,
            opaque_digest: &opaque,
        };
        let mut tx = self.store.begin_scoped(session, true).await?;
        let seq = match tx.start_command(&command).await? {
            Admission::Replay(saved) => {
                return serde_json::from_str(&saved).map_err(|_| (503, "invalid_receipt").into());
            }
            Admission::New(seq) => seq,
        };
        let caps = session.caps();
        let input = &body["command"]["input"];
        let mut result = match e.path.rsplit('/').next() {
            Some("receivable-commands")
                if caps.receivables && op == "issueInvoiceForObligation" =>
            {
                LedgerHost::issue_invoice_for_obligation(
                    &mut tx,
                    input.clone(),
                    key,
                    cause.unwrap_or(key),
                    seq,
                )
                .await?
            }
            Some("execution-commands") => {
                host_tasks::execute(&mut tx, caps, op, input, key, cause.unwrap_or(key), seq)
                    .await?
            }
            Some("observations") if caps.incoming_observations => {
                payment_fact(&mut tx, &body, false, seq).await?
            }
            _ => return Err((403, "operation_denied").into()),
        };
        result["journal_seq"] = seq.to_string().into();
        result["seller_ref"] = e.seller_ref.clone().into();
        tx.record_command(&command, seq, &result.to_string())
            .await?;
        tx.commit().await?;
        Ok(result)
    }
}
