mod collection;
#[cfg(test)]
mod collection_tests;
mod commercial;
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
            && let Some(conflict) = crate::application::legacy_hash_profile::write_error(&body)
        {
            return Ok(conflict);
        }
        (self.dispatch)(host, body).await
    }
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
        post(seller)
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
mod usage;

use crate::application::legacy_hash_profile as profile;
use axum::{
    extract::{Path, Request},
    http::{HeaderValue, header},
    response::Response,
};
use billium_platform::JsonObject;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{CapabilityFlags, MultiSellerScope, multiseller::AdoptedSession};
use billium_wire::Ed25519Signer;

type ProjectionResult = Result<Value, billium_core::ProblemDetails>;
type Commands<S> = dyn CommandBus<JsonObject, Context = S, Receipt = JsonObject>;
type Reads<S> = dyn SemanticQuery<JsonObject, Context = S, Output = JsonObject>;

trait Session: Clone + Send + Sync + 'static {
    fn scope(&self) -> &MultiSellerScope;
    fn caps(&self) -> CapabilityFlags;
    fn credentials(&self) -> (i64, &str, &str);
}

impl Session for AdoptedSession {
    fn scope(&self) -> &MultiSellerScope {
        self.scope()
    }
    fn caps(&self) -> CapabilityFlags {
        self.caps()
    }
    fn credentials(&self) -> (i64, &str, &str) {
        (self.authority_epoch(), self.kid(), self.request_id())
    }
}

struct Projections<S> {
    commands: Arc<Commands<S>>,
    reads: Arc<Reads<S>>,
    signer: Ed25519Signer,
}

impl HostOperations {
    /// Mount after EnvelopeV2 authentication. The admitting layer must attach
    /// the request's adopted session and verified signing input as an extension.
    pub fn projection_routes(
        commands: Arc<Commands<AdoptedSession>>,
        reads: Arc<Reads<AdoptedSession>>,
        signer: Ed25519Signer,
    ) -> Router {
        Projections {
            commands,
            reads,
            signer,
        }
        .router()
    }
}

impl<S: Session> Projections<S> {
    fn router(self) -> Router {
        let mut router = Router::new();
        for path in [
            "/billium/v1/sellers/{sellerRef}/usage-commands",
            "/billium/v1/sellers/{sellerRef}/usage-queries",
            "/billium/v1/sellers/{sellerRef}/events/pull",
            "/billium/v1/sellers/{sellerRef}/legal-document-queries",
            "/billium/v1/sellers/{sellerRef}/receipts/find-command",
            "/billium/v1/sellers/{sellerRef}/receivable-commands",
        ] {
            router = router.route(path, post(projection::<S>));
        }
        router.layer(Extension(Arc::new(self)))
    }
}

async fn projection<S: Session>(
    Extension(state): Extension<Arc<Projections<S>>>,
    Extension((session, envelope)): Extension<(S, JsonObject)>,
    Path(seller): Path<String>,
    request: Request,
) -> Response {
    let outcome = state.handle(&session, envelope, &seller, request).await;
    problem_media_type(super::sign_outcome(&state.signer, outcome)).await
}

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

impl<S: Session> Projections<S> {
    async fn handle(
        &self,
        session: &S,
        envelope: JsonObject,
        seller: &str,
        request: Request,
    ) -> Outcome {
        let e: Value = envelope.decode()?;
        let path = request.uri().path().to_string();
        let scope = session.scope();
        let (epoch, kid, nonce) = session.credentials();
        if seller != scope.seller_ref
            || e["seller_ref"] != seller
            || e["tenant"] != scope.tenant_id
            || e["environment"] != scope.environment
            || e["installation"] != scope.installation_ref
            || e["authority_epoch"] != epoch
            || e["kid"] != kid
            || e["nonce"] != nonce
            || e["path"] != path
            || e["method"] != "POST"
            || request.uri().query().is_some()
        {
            return Err(ProblemCode::AuthDenied.into());
        }
        let bytes = super::to_bytes(request.into_body(), crate::application::BODY_LIMIT)
            .await
            .map_err(|_| ProblemCode::ValidationInvalid)?;
        if e["body_sha256"] != super::envelope_v2_auth::body_digest(&bytes) {
            return Err(ProblemCode::AuthDenied.into());
        }
        let body: Value = JsonObject::parse(&bytes)?.decode()?;
        if super::depth(&body) > crate::application::DEPTH_LIMIT {
            return Err(ProblemCode::ValidationInvalid.into());
        }
        for (field, expected) in [
            ("tenant", &scope.tenant_id),
            ("installationRef", &scope.installation_ref),
            ("environment", &scope.environment),
            ("sellerRef", &scope.seller_ref),
            ("seller_ref", &scope.seller_ref),
        ] {
            if body.get(field).is_some_and(|v| v != expected) {
                return Err(ProblemCode::AuthDenied.into());
            }
        }
        let mut result = if path.ends_with("-commands") {
            if let Some(conflict) = profile::write_error(&body) {
                return Ok(conflict);
            }
            self.command(session, &e, body).await?
        } else {
            self.read(session, &path, body).await?
        };
        if result.get("seller_ref").is_some_and(|v| v != seller) {
            return Err(ProblemCode::AuthDenied.into());
        }
        result["seller_ref"] = json!(seller);
        Ok((200, result))
    }

    async fn query(&self, session: &S, body: &Value) -> ProjectionResult {
        Ok(self
            .reads
            .execute(session, JsonObject::encode(body)?)
            .await?
            .decode()?)
    }

    async fn lookup(&self, session: &S, digest: &str) -> ProjectionResult {
        let row = self.query(session, &profile::lookup(digest)).await?;
        if row["receipt"].is_null() {
            return Ok(Value::Null);
        }
        profile::verify(session.scope(), digest, &row["receipt"])
            .cloned()
            .ok_or_else(|| ProblemCode::AuthDenied.into())
    }

    async fn read(&self, session: &S, path: &str, body: Value) -> ProjectionResult {
        let scope = session.scope();
        let input = &body["query"]["input"];
        let operation = body["query"]["operation"]
            .as_str()
            .or_else(|| body["query"].as_str())
            .ok_or(ProblemCode::ValidationInvalid)?;
        let mut page = None;
        match (path.rsplit('/').next(), operation) {
            (Some("pull"), "pullDomainEvents") => page = Some(events_pull::page(&body)?),
            (Some("legal-document-queries"), "listLegalDocuments") if session.caps().documents => {
                page = Some(documents::list_legal_documents(input)?);
            }
            (Some("usage-queries"), "readWindowSummary") if session.caps().usage => {
                usage::validate(&scope.seller_ref, operation, input)?;
            }
            (Some("find-command"), "verifyLegacyReceipt") => {
                let digest = body["opaqueDigest"]
                    .as_str()
                    .filter(|s| billium_platform::valid_reference(s))
                    .ok_or(ProblemCode::ValidationInvalid)?;
                return Ok(json!({"receipt":self.lookup(session,digest).await?}));
            }
            (Some("find-command"), "listByCausation" | "findCommandReceipt") => {}
            _ => return Err(ProblemCode::AuthDenied.into()),
        }
        let result = self.query(session, &body).await?;
        if operation == "readWindowSummary" {
            events_pull::check_scope(scope, &result)?;
            if result["windowRef"] != input["windowRef"] {
                return Err(ProblemCode::AuthDenied.into());
            }
        }
        if let Some((after, limit)) = page {
            if operation == "pullDomainEvents" {
                events_pull::validate(scope, after, limit, &result)?;
            } else {
                documents::validate_page(scope, input, &result, (after, limit))?;
            }
        }
        Ok(result)
    }

    async fn command(&self, session: &S, e: &Value, mut body: Value) -> ProjectionResult {
        let key = e["command_key"]
            .as_str()
            .filter(|key| body["commandKey"] == *key)
            .ok_or(ProblemCode::ValidationInvalid)?;
        let op = body["command"]["operation"]
            .as_str()
            .ok_or(ProblemCode::ValidationInvalid)?;
        let input = &body["command"]["input"];
        let mut references = None;
        let mut expected_aggregate = None;
        match e["path"].as_str().and_then(|path| path.rsplit('/').next()) {
            Some("usage-commands") if session.caps().usage && op != "readWindowSummary" => {
                usage::validate(&session.scope().seller_ref, op, input)?;
                if op == "freezeWindowAggregate" {
                    let query = json!({"query":{"operation":"readWindowSummary","input":{"windowRef":input["windowRef"]}}});
                    let summary = self.query(session, &query).await?;
                    expected_aggregate =
                        Some(usage::freeze_basis(session.scope(), input, summary)?);
                }
            }
            Some("receivable-commands")
                if session.caps().receivables
                    && matches!(
                        op,
                        "issueInvoiceForObligation"
                            | "declareSettlementIntent"
                            | "adjustObligation"
                            | "issueCreditNote"
                            | "reverseAllocation"
                    ) =>
            {
                if op == "reverseAllocation"
                    && let Some(digest) = input.get("legacy_digest")
                {
                    let digest = digest.as_str().ok_or(ProblemCode::ValidationInvalid)?;
                    let row = self.lookup(session, digest).await?;
                    if row["command_class"] != "allocate"
                        || !row["target_pk"].is_string()
                        || row["target_pk"] != input["originalEntryRef"]
                    {
                        return Err(ProblemCode::ReferenceUnknown.into());
                    }
                    references = Some(profile::references(digest));
                }
            }
            _ => return Err(ProblemCode::AuthDenied.into()),
        }
        let profile = self.query(session, &profile::active_profile()).await?;
        if !profile::is_active(&profile) {
            return Err(ProblemCode::LookupUnavailable.into());
        }
        // The bus compares this snapshot inside the write transaction and stores
        // the priced aggregate and any legacy reference in the original receipt.
        body["expectedAggregate"] = json!(expected_aggregate);
        body["causation_ref"] = e["causation_ref"].clone();
        body["specHash"] = json!(crate::application::CURRENT_HASH);
        body["references"] = json!(references);
        let output: Value = self
            .commands
            .dispatch(session, key, JsonObject::encode(&body)?)
            .await?
            .decode()?;
        if references.is_some()
            && (output["receipt"]["references"] != body["references"]
                || output["receipt"]["specHash"] != crate::application::CURRENT_HASH)
        {
            return Err(ProblemCode::LookupUnavailable.into());
        }
        Ok(output)
    }
}
