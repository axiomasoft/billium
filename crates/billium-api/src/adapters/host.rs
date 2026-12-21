mod collection;
#[cfg(test)]
mod collection_tests;
mod commercial;
mod quotes;
mod spi;
pub use spi::HostSpi;
mod lifecycle;
mod receivables;

pub use lifecycle::module_lifecycle_routes;

use std::sync::Arc;

use axum::{Extension, Router, routing::post};
use billium_core::{PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_platform::{CommandReceipt, ReceiptResult};
use billium_ports::PortFuture;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{LedgerHost, Outcome, documents, request_id, seller};

type Dispatch = dyn for<'a> Fn(&'a LedgerHost, Value) -> PortFuture<'a, (u16, Value)> + Send + Sync;

#[derive(Clone)]
pub(super) struct HostRoute {
    pub schema: &'static str,
    pub command: bool,
    dispatch: Arc<Dispatch>,
}

impl HostRoute {
    pub(super) async fn dispatch(&self, host: &LedgerHost, body: Value) -> Outcome {
        if self.command
            && let Some(code) = crate::application::legacy_hash_profile::write_error(&body)
        {
            return Ok(conflict(code));
        }
        (self.dispatch)(host, body).await
    }
}

// The v1 field whitelist rejects a root specHash before dispatch. Preserve
// its authentication and scope errors, translating only a signed conflict.
async fn host_request(
    state: axum::extract::State<Arc<LedgerHost>>,
    path: axum::extract::Path<std::collections::BTreeMap<String, String>>,
    Extension(route): Extension<HostRoute>,
    req: axum::extract::Request,
) -> Response {
    if !route.command || super::signature(&req).is_err() {
        return seller(state, path, None, None, None, req).await;
    }
    let (parts, body) = req.into_parts();
    let Ok(bytes) = super::to_bytes(body, crate::application::BODY_LIMIT).await else {
        return super::signed_response(&state.0, Err(ProblemCode::ValidationInvalid.into()));
    };
    let request = axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes.clone()));
    let response = seller(state.clone(), path, None, None, None, request).await;
    if response.status() == axum::http::StatusCode::BAD_REQUEST
        && let Ok(document) = billium_core::scan_json_strict(&bytes)
        && let Ok(body) = document.decode::<Value>()
        && body.get("specHash").is_some()
        && let Some(code) = profile::write_error(&body)
    {
        return super::signed_response(&state.0, Ok(conflict(code)));
    }
    response
}

fn conflict(code: &str) -> (u16, Value) {
    (
        409,
        json!({"code":code,"title":code,"status":409,"retryable":false,"sameKey":false}),
    )
}

fn mount(
    router: Router<Arc<LedgerHost>>,
    path: &str,
    schema: &'static str,
    command: bool,
    dispatch: impl for<'a> Fn(&'a LedgerHost, Value) -> PortFuture<'a, (u16, Value)>
    + Send
    + Sync
    + 'static,
) -> Router<Arc<LedgerHost>> {
    router.route(
        path,
        post(host_request)
            .route_layer(axum::middleware::map_response(problem_media_type))
            .layer(Extension(HostRoute {
                schema,
                command,
                dispatch: Arc::new(dispatch),
            })),
    )
}

/// Explicit privileges for a trusted seller principal. Disabled routes are absent.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HostOperations {
    /// Commercial pricing, rating and schedule commands and reads.
    pub commercial: bool,
    /// Receivable commands that do not require a separate host SPI.
    pub receivables: bool,
    /// Document catalog, numbering, approval and atomic legal issuance.
    pub documents: bool,
}

impl HostOperations {
    pub(super) fn mount(self, mut router: Router<Arc<LedgerHost>>) -> Router<Arc<LedgerHost>> {
        if self.commercial {
            router = commercial::routes(router);
        }
        if self.receivables {
            router = mount(
                router,
                "/billium/v1/sellers/{sellerRef}/receivable-commands",
                "ledger.receivable.command.v1",
                true,
                |host, body| Box::pin(async move { receivables::command(host, body).await }),
            );
        }
        if self.documents {
            router = mount(
                router,
                "/billium/v1/sellers/{sellerRef}/legal-document-commands",
                "documents.legal.command.v1",
                true,
                |host, body| Box::pin(async move { documents::legal_command(host, body).await }),
            );
            router = mount(
                router,
                "/billium/v1/sellers/{sellerRef}/legal-document-queries",
                "documents.legal.query.v1",
                false,
                |host, body| Box::pin(async move { documents::legal_query(host, body).await }),
            );
        }
        router
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CommandRequest<C> {
    pub command_key: String,
    pub command: C,
}

pub(super) fn decode<T: DeserializeOwned>(body: Value) -> Result<T, ProblemCode> {
    serde_json::from_value(body).map_err(|_| ProblemCode::ValidationInvalid)
}

pub(super) fn identity() -> Result<(PrefixedUlid, UtcTimestamp), ProblemCode> {
    let now = jiff::Timestamp::now();
    Ok((
        request_id(now, "cmd")?,
        format!("{now:.6}")
            .parse()
            .map_err(|_| ProblemCode::LookupUnavailable)?,
    ))
}

pub(super) fn response(host: &LedgerHost, schema: &str, result: impl serde::Serialize) -> Outcome {
    let result = serde_json::to_value(result).map_err(|_| ProblemCode::LookupUnavailable)?;
    Ok((200, host.envelope(schema, json!({"result":result}))?))
}

pub(super) fn receipt(host: &LedgerHost, receipt: CommandReceipt) -> Outcome {
    match receipt.result {
        ReceiptResult::Accepted { class, body } => Ok((200, host.envelope(
            "billium.host.receipt.v1",
            json!({"receiptRef": receipt.id, "replayed": receipt.replayed, "receiptClass":class, "result":body}),
        )?)),
        ReceiptResult::Refused(refused) => Err(refused.into()),
    }
}

pub(super) mod events_pull;
pub(super) mod usage;

use axum::{
    http::{HeaderValue, header},
    response::Response,
};

async fn problem_media_type(mut response: Response) -> Response {
    if response.status() == axum::http::StatusCode::CONFLICT {
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

use super::{
    Admission, CommandIdentity, DynamicResult, ScopedTx, receipt_lookup::canonical_digest,
};
use billium_store_pg::MultiSellerScope;

// Internal journal entries are addressed outside EnvelopeV2's 128-character
// command and causation namespace. Public command keys and causes stay intact.
fn stream_key(scope: &MultiSellerScope, name: &str) -> DynamicResult<String> {
    let owner = canonical_digest(scoped(scope))?;
    let stream = canonical_digest(json!(name))?;
    Ok(format!("billium.projection/{owner}/{stream}"))
}

pub(super) fn scoped(scope: &MultiSellerScope) -> Value {
    json!({"tenant_id":scope.tenant_id,"installation_ref":scope.installation_ref,
           "environment":scope.environment,"seller_ref":scope.seller_ref})
}

pub(super) async fn append(
    tx: &mut ScopedTx<'_>,
    scope: &MultiSellerScope,
    stream: &str,
    source_seq: i64,
    mut row: Value,
) -> DynamicResult<bool> {
    let cause = stream_key(scope, stream)?;
    let key = format!("{cause}/{source_seq}");
    row["source_seq"] = source_seq.to_string().into();
    let digest = canonical_digest(row.clone())?;
    let opaque = canonical_digest(json!([scoped(scope), key]))?;
    let identity = CommandIdentity {
        key: &key,
        cause: Some(&cause),
        class: stream,
        digest: &digest,
        opaque_digest: &opaque,
    };
    if let Admission::New(seq) = tx.start_command(&identity).await? {
        tx.record_command(&identity, seq, &row.to_string()).await?;
        return Ok(true);
    }
    Ok(false)
}

// start_command holds the seller counter lock through commit. The event cursor
// counts only domain events, excluding registry operations and worker leases.
pub(super) async fn append_event(
    tx: &mut ScopedTx<'_>,
    scope: &MultiSellerScope,
    seq: i64,
    mut event: Value,
) -> DynamicResult<()> {
    let tail = events_pull::watermark(tx, scope, &stream_key(scope, "events")?).await?;
    event["journal_seq"] = tail
        .checked_add(1)
        .ok_or(ProblemCode::LookupUnavailable)?
        .to_string()
        .into();
    append(tx, scope, "events", seq, event).await?;
    Ok(())
}

pub(super) async fn rows(
    tx: &mut ScopedTx<'_>,
    scope: &MultiSellerScope,
    stream: &str,
) -> DynamicResult<Vec<Value>> {
    let cause = stream_key(scope, stream)?;
    let mut result = Vec::new();
    for raw in tx.lookup(None, Some(&cause)).await? {
        let mut record: Value =
            serde_json::from_str(&raw).map_err(|_| (503, "invalid_projection"))?;
        if record["commandClass"] != stream || record["hashProfile"] != "2027-01" {
            return Err((503, "invalid_projection").into());
        }
        let row = record["result"].take();
        events_pull::check_scope(scope, &row).map_err(|_| (403, "seller_scope_mismatch"))?;
        result.push(row);
    }
    Ok(result)
}

use crate::application::legacy_hash_profile as profile;
use billium_import::legacy_39cf0ef4::LookupRow;
use billium_ports::CommandBus;
use billium_store_pg::multiseller::{AdoptedSession, Store};

struct LegacyIndex(Store);

impl LedgerHost {
    /// Index verified imports by digest after loading their original lookup rows.
    /// The dispatch key is the opaque digest. No receipt bytes are copied or signed.
    pub fn legacy_receipt_index(
        store: Store,
    ) -> impl CommandBus<LookupRow, Context = AdoptedSession, Receipt = ()> {
        LegacyIndex(store)
    }
}

impl CommandBus<LookupRow> for LegacyIndex {
    type Context = AdoptedSession;
    type Receipt = ();
    fn dispatch<'a>(
        &'a self,
        session: &'a AdoptedSession,
        digest: &'a str,
        row: LookupRow,
    ) -> PortFuture<'a, ()> {
        Box::pin(async move {
            let scope = session.scope();
            let original = json!(row);
            profile::verify(scope, digest, &original).ok_or(ProblemCode::AuthDenied)?;
            let mut tx = self
                .0
                .begin_scoped(session, true)
                .await
                .map_err(|_| ProblemCode::LookupUnavailable)?;
            let source = row.source();
            let receipt = read_original(&mut tx, scope, digest, &source.command_key)
                .await
                .map_err(|_| ProblemCode::LookupUnavailable)?;
            if receipt["target_pk"] != source.target_pk
                || receipt["command_class"] != source.command_class
                || receipt["target_table"] != source.target_table
                || receipt["journal_seq"] != original["journal_seq"]
            {
                return Err(ProblemCode::ReferenceUnknown.into());
            }
            let mut link = scoped(scope);
            link["command_key"] = source.command_key.clone().into();
            link["schema_hash"] = original["schema_hash"].clone();
            let indexed = append(
                &mut tx,
                scope,
                &format!("{}/{digest}", profile::LEGACY),
                source.journal_seq,
                link,
            )
            .await
            .map_err(|_| ProblemCode::LookupUnavailable)?;
            if indexed {
                let payload =
                    json!({"references":profile::references(digest),"target_pk":source.target_pk});
                if let Some(event) = events_pull::event(scope, &source.command_class, &payload) {
                    let seq = tx
                        .current_seq()
                        .await
                        .map_err(|_| ProblemCode::LookupUnavailable)?;
                    append_event(&mut tx, scope, seq, event)
                        .await
                        .map_err(|_| ProblemCode::LookupUnavailable)?;
                }
            }
            tx.commit()
                .await
                .map_err(|_| ProblemCode::LookupUnavailable)?;
            Ok(())
        })
    }
}

async fn read_original(
    tx: &mut ScopedTx<'_>,
    scope: &MultiSellerScope,
    digest: &str,
    key: &str,
) -> DynamicResult<Value> {
    let Some(raw) = tx.lookup(Some(key), None).await?.pop() else {
        return Err((503, "missing_original_receipt").into());
    };
    let record: Value = serde_json::from_str(&raw).map_err(|_| (503, "invalid_receipt"))?;
    if record["seller_ref"] != scope.seller_ref
        || record["commandKey"] != key
        || record["opaqueDigest"] != digest
        || record["hashProfile"] != profile::LEGACY
    {
        return Err((403, "receipt_scope_mismatch").into());
    }
    let mut row = scoped(scope);
    for (column, field) in [
        ("command_key", "commandKey"),
        ("causation_ref", "causationRef"),
        ("opaque_digest", "opaqueDigest"),
        ("hash_profile", "hashProfile"),
        ("command_class", "commandClass"),
        ("target_pk", "targetPk"),
        ("target_table", "targetTable"),
        ("journal_seq", "journal_seq"),
    ] {
        row[column] = record[field].clone();
    }
    Ok(row)
}

pub(super) async fn legacy_receipt(
    tx: &mut ScopedTx<'_>,
    scope: &MultiSellerScope,
    digest: &str,
) -> DynamicResult<Value> {
    let links = rows(tx, scope, &format!("{}/{digest}", profile::LEGACY)).await?;
    match links.as_slice() {
        [] => Ok(Value::Null),
        [link] => {
            let mut receipt = read_original(
                tx,
                scope,
                digest,
                link["command_key"]
                    .as_str()
                    .ok_or((503, "invalid_receipt"))?,
            )
            .await?;
            receipt["schema_hash"] = link["schema_hash"].clone();
            profile::verify(scope, digest, &receipt).ok_or((403, "receipt_scope_mismatch"))?;
            Ok(receipt)
        }
        _ => Err((503, "ambiguous_receipt").into()),
    }
}
