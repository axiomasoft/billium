use super::{
    Admission, AdoptedSession, CommandIdentity, DynamicResult, Envelope, LedgerHost, Store, Value,
    documents, envelope_v2_auth, host,
    host::{events_pull, usage},
    host_tasks, json, required_text,
};
use crate::application::{CURRENT_HASH, legacy_hash_profile as profile};
use billium_core::ProblemCode;
use billium_ledger::{
    AdjustObligation, DeclareSettlementIntent, IssueCreditNote, ReverseAllocation,
};
use billium_platform::valid_reference;
use billium_ports::{CommandBus, PortFuture, SemanticQuery};
use billium_store_pg::{MultiSellerScope, multiseller::ScopedTx};
use std::collections::BTreeSet;

impl From<ProblemCode> for envelope_v2_auth::Failure {
    fn from(code: ProblemCode) -> Self {
        if code == ProblemCode::ReferenceUnknown {
            return Self(403, "operation_denied");
        }
        Self(code.policy().status, code.as_str())
    }
}

async fn lookup(
    tx: &mut ScopedTx<'_>,
    scope: &MultiSellerScope,
    body: &Value,
) -> DynamicResult<Value> {
    let (key, cause) = match body["query"].as_str() {
        Some("verifyLegacyReceipt") => {
            let digest = required_text(body, "opaqueDigest")?;
            let receipt = host::legacy_receipt(tx, scope, digest).await?;
            return Ok(json!({"receipt":receipt}));
        }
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

pub(super) fn canonical_digest(input: Value) -> DynamicResult<String> {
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
    let outcome = if e.is_query() {
        bus.execute(session, body).await
    } else {
        let key = e
            .command_key
            .as_deref()
            .ok_or((400, "missing_command_key"))?;
        bus.dispatch(session, key, body).await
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
        if e.path == "/billium/v1/capabilities" {
            let value = crate::application::seller_capabilities(session, tx.current_seq().await?);
            tx.commit().await?;
            return crate::application::digest(value)
                .map_err(|_| (503, "invalid_capabilities").into());
        }
        let scope = session.scope();
        let input = &body["query"]["input"];
        let route = e.path.rsplit('/').next();
        let op = match route {
            Some("usage-queries" | "legal-document-queries") => body["query"]["operation"].as_str(),
            _ => body["query"].as_str(),
        };
        let mut result = match (route, op) {
            (Some("queries"), Some("paymentStatus"))
                if session.caps().outgoing_payments || session.caps().incoming_observations =>
            {
                host_tasks::payment_status(&mut tx, &body["selector"]).await?
            }
            (Some("find-command"), _) => lookup(&mut tx, scope, &body).await?,
            (Some("pull"), Some("pullDomainEvents")) => {
                let page = events_pull::page(&body)?;
                events_pull::read(&mut tx, scope, page).await?
            }
            (Some("legal-document-queries"), Some("listLegalDocuments"))
                if session.caps().documents =>
            {
                let page = documents::list_legal_documents(input)?;
                let rows = host::rows(&mut tx, scope, "documents").await?;
                documents::document_page(scope, input, rows, page)?
            }
            (Some("usage-queries"), Some("readWindowSummary")) if session.caps().usage => {
                usage::validate(&scope.seller_ref, "readWindowSummary", input)?;
                let rows = host::rows(&mut tx, scope, "usage").await?;
                let summary = usage::summary(&rows, input).ok_or((404, "window_not_found"))?;
                events_pull::check_scope(scope, summary)?;
                summary.clone()
            }
            _ => return Err((403, "operation_denied").into()),
        };
        if result.get("journal_seq").is_none() {
            result["journal_seq"] = tx.current_seq().await?.to_string().into();
        }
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
            Some("usage-commands") if caps.usage => {
                let rows = host::rows(&mut tx, s, "usage").await?;
                let (row, result) = usage::apply(s, &rows, op, input)?;
                host::append(&mut tx, s, "usage", seq, row).await?;
                result
            }
            Some("receivable-commands") if caps.receivables => {
                receivable(&mut tx, s, op, input, seq).await?
            }
            Some("execution-commands") => {
                host_tasks::execute(&mut tx, session, op, input, key, cause.unwrap_or(key), seq)
                    .await?
            }
            Some("observations") if caps.incoming_observations => {
                host_tasks::record_payment(
                    &mut tx,
                    session,
                    &body,
                    false,
                    key,
                    cause.unwrap_or(key),
                    seq,
                )
                .await?
            }
            _ => return Err((403, "operation_denied").into()),
        };
        if let Some(receipt) = result.get_mut("receipt").filter(|r| r.is_object()) {
            receipt["specHash"] = CURRENT_HASH.into();
        }
        if let Some(event) = events_pull::event(s, op, &result) {
            host::append_event(&mut tx, s, seq, event).await?;
        }
        if op == "completeHostTask"
            && caps.documents
            && result["state"] == "completed"
            && let Some(document) = input["result"].get("legalDocument")
        {
            let row = documents::issued_document(s, document, seq)?;
            host::append(&mut tx, s, "documents", seq, row).await?;
        }
        result["journal_seq"] = seq.to_string().into();
        result["seller_ref"] = e.seller_ref.clone().into();
        tx.record_command(&command, seq, &result.to_string())
            .await?;
        tx.commit().await?;
        Ok(result)
    }
}

// The seller counter is locked by start_command. Reserve the economic identity
// as well as the request key so a second key cannot publish the same effect.
async fn receivable(
    tx: &mut ScopedTx<'_>,
    scope: &MultiSellerScope,
    op: &str,
    input: &Value,
    seq: i64,
) -> DynamicResult<Value> {
    let (stream, receipt) = if op == "reverseAllocation" && input.get("legacy_digest").is_some() {
        let legacy = required_text(input, "legacy_digest")?;
        let original = host::legacy_receipt(tx, scope, legacy).await?;
        let receipt = reversal(scope, input, legacy, &original)?;
        // Earlier deployments indexed reversals by digest alone.
        if !host::rows(tx, scope, &format!("reversal/{legacy}"))
            .await?
            .is_empty()
        {
            return Err((409, "allocation_already_reversed").into());
        }
        (
            reversal_stream(required_text(input, "originalEntryRef")?),
            receipt,
        )
    } else {
        let native = native_receipt(op, input.clone())?;
        if op == "reverseAllocation" {
            let events = host::rows(tx, scope, "events").await?;
            require_native_entry(&events, &input["originalEntryRef"])?;
        }
        native
    };
    if !host::rows(tx, scope, &stream).await?.is_empty() {
        let code = if op == "reverseAllocation" {
            "allocation_already_reversed"
        } else {
            "command_conflict"
        };
        return Err((409, code).into());
    }
    let mut row = host::scoped(scope);
    row["receipt"] = receipt.clone();
    host::append(tx, scope, &stream, seq, row).await?;
    Ok(json!({"receipt":receipt}))
}

fn reversal_stream(entry: &str) -> String {
    format!("reverseAllocation/{entry}")
}

// LegacyIndex publishes a scoped allocation event when it binds the digest.
// Omitting the digest must never let a caller skip that binding.
fn require_native_entry(events: &[Value], entry: &Value) -> DynamicResult<()> {
    if events.iter().any(|event| {
        let payload = &event["payload"];
        event["type"] == "allocation.applied"
            && payload["references"]["profile"] == profile::LEGACY
            && payload["target_pk"] == *entry
    }) {
        return Err((403, "operation_denied").into());
    }
    Ok(())
}

fn native_receipt(op: &str, mut input: Value) -> DynamicResult<(String, Value)> {
    let invalid = ProblemCode::ValidationInvalid;
    let fields = input.as_object_mut().ok_or(invalid)?;
    if fields
        .get("specHash")
        .is_some_and(|hash| hash == CURRENT_HASH)
    {
        fields.remove("specHash");
    }
    let (stream, mut receipt) = match op {
        "declareSettlementIntent" => {
            let intent: DeclareSettlementIntent = host::decode(input)?;
            if intent.policy_version != "pro_rata_open/1" {
                return Err(ProblemCode::PolicyUnknown.into());
            }
            let mut seen = BTreeSet::new();
            if !valid_reference(&intent.billing_account_ref)
                || !valid_reference(&intent.business_intent_ref)
                || intent.obligation_refs.is_empty()
                || intent
                    .obligation_refs
                    .iter()
                    .any(|r| !valid_reference(r) || !seen.insert(r))
            {
                return Err(invalid.into());
            }
            (
                format!("{op}/{}", intent.business_intent_ref),
                json!(intent),
            )
        }
        "adjustObligation" => {
            let adjustment: AdjustObligation = host::decode(input)?;
            if matches!(adjustment.money.minor, 0 | i64::MIN)
                || ![
                    &adjustment.billing_account_ref,
                    &adjustment.obligation_ref,
                    &adjustment.adjustment_ref,
                    &adjustment.cause_ref,
                ]
                .into_iter()
                .all(|r| valid_reference(r))
            {
                return Err(invalid.into());
            }
            (
                format!("{op}/{}", adjustment.adjustment_ref),
                json!(adjustment),
            )
        }
        "issueCreditNote" => {
            let note: IssueCreditNote = host::decode(input)?;
            note.validate()?;
            (format!("{op}/{}", note.credit_note_ref), json!(note))
        }
        "reverseAllocation" => {
            let reversal: ReverseAllocation = host::decode(input)?;
            if ![
                &reversal.billing_account_ref,
                &reversal.reversal_ref,
                &reversal.cause,
            ]
            .into_iter()
            .all(|r| valid_reference(r))
                || !(1..=240).contains(&reversal.original_entry_ref.len())
                || reversal.original_entry_ref.contains('\0')
                || reversal.remainder.is_some_and(|money| money.minor < 0)
            {
                return Err(invalid.into());
            }
            (
                reversal_stream(&reversal.original_entry_ref),
                json!(reversal),
            )
        }
        _ => return Err((403, "operation_denied").into()),
    };
    receipt["operation"] = op.into();
    receipt["specHash"] = CURRENT_HASH.into();
    Ok((stream, receipt))
}

fn reversal(
    scope: &MultiSellerScope,
    input: &Value,
    legacy: &str,
    original: &Value,
) -> DynamicResult<Value> {
    let original = profile::verify(scope, legacy, original).ok_or((403, "operation_denied"))?;
    let entry = required_text(input, "originalEntryRef")?;
    if original["command_class"] != "allocate" || original["target_pk"] != entry {
        return Err((403, "operation_denied").into());
    }
    Ok(
        json!({"operation":"reverseAllocation","originalEntryRef":entry,
        "specHash":CURRENT_HASH,"references":profile::references(legacy)}),
    )
}

#[cfg(test)]
mod tests;
