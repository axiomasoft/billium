//! Guarded compatibility alias router for the three historical accounting paths.
//! Enforces `billium.http.request.v1` replay protection and the durable `AckAdmission` gate.
use super::accounting_routes::{InstallationKey, LegacyRoute, LegacyRouteMonitor};
use axum::{
    Extension, Router,
    body::to_bytes,
    extract::{Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use billium_api::{AccountingSubscriber, accounting_router};
use billium_core::{
    DecimalId, ProblemCode, ProblemDetails, StrictJson, UtcTimestamp, scan_json_strict,
    sha256_digest,
};
use billium_finbridge::{AckFacts, ReadBalance, ReadFacts};
use billium_platform::valid_reference;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{AdmittedAckFacts, PgStore, ReserveHttpNonce, TenantScope};
use billium_wire::{Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, sign_json, verify_json};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

const BODY_LIMIT: usize = 1024 * 1024;
const NONCE_HEADER: &str = "x-billium-nonce";
const EXPIRY_HEADER: &str = "x-billium-expires-at";

/// Server-side state backing the three opt-in compatibility aliases when `seller_routes_only = false`.
pub struct CompatibilityAccounting {
    store: PgStore,
    scope: TenantScope,
    subscriber: String,
    verifier: Ed25519Verifier,
    signer: Ed25519Signer,
    owner_keys: BTreeMap<String, String>,
}

/// Validate `kid -> owner_ref` bindings before constructing or checking a server config.
pub(crate) fn validate_owner_keys(
    owner_keys: &BTreeMap<String, String>,
) -> Result<(), ProblemCode> {
    for (kid, owner) in owner_keys {
        if kid.is_empty()
            || !kid.bytes().all(|b| b.is_ascii_graphic() && b != b';')
            || !valid_reference(owner)
        {
            return Err(ProblemCode::ValidationInvalid);
        }
    }
    Ok(())
}

impl CompatibilityAccounting {
    /// Construct a compatibility alias adapter bound to the same scope, store, and keys.
    pub fn new(
        store: PgStore,
        scope: TenantScope,
        subscriber: String,
        verifier: Ed25519Verifier,
        signer: Ed25519Signer,
        owner_keys: BTreeMap<String, String>,
    ) -> Result<Self, ProblemCode> {
        if subscriber.is_empty() || subscriber.len() > 200 || subscriber.contains('\0') {
            return Err(ProblemCode::ValidationInvalid);
        }
        validate_owner_keys(&owner_keys)?;
        Ok(Self {
            store,
            scope,
            subscriber,
            verifier,
            signer,
            owner_keys,
        })
    }

    fn envelope(&self, schema: &str) -> Value {
        let (tenant, installation, seller, environment) = self.scope.parts();
        json!({
            "schema": schema,
            "tenantRef": tenant,
            "installationRef": installation,
            "sellerRef": seller,
            "environment": environment,
            "subscriberRef": self.subscriber,
        })
    }

    fn check_ack_scope(
        &self,
        tenant: &str,
        installation: &str,
        seller: &str,
        environment: &str,
        subscriber: &str,
    ) -> Result<(), ProblemCode> {
        if (tenant, installation, seller, environment) != self.scope.parts()
            || subscriber != self.subscriber
        {
            return Err(ProblemCode::AuthDenied);
        }
        Ok(())
    }
}

#[derive(Clone)]
struct ObserveState {
    installation: InstallationKey,
    monitor: LegacyRouteMonitor,
}

/// Mount the canonical seller accounting router and monitor hits to the three historical paths.
/// When `seller_routes_only` is `false`, mount guarded compatibility aliases backed by the same
/// store and admission gate; when `true`, the three paths return `404` without redirects.
pub fn accounting_export_router(
    subscriber: Arc<AccountingSubscriber>,
    compat: Arc<CompatibilityAccounting>,
    seller_routes_only: bool,
    monitor: LegacyRouteMonitor,
) -> Router {
    let mut router = accounting_router(subscriber);
    if !seller_routes_only {
        let aliases = Router::new()
            .route(
                LegacyRoute::Facts.path(),
                get(read_legacy).layer(Extension(LegacyRoute::Facts)),
            )
            .route(
                LegacyRoute::Balance.path(),
                get(read_legacy).layer(Extension(LegacyRoute::Balance)),
            )
            .route(LegacyRoute::CursorAck.path(), post(ack_legacy))
            .with_state(compat.clone());
        router = router.merge(aliases);
    }
    let observe = ObserveState {
        installation: InstallationKey::from_scope(&compat.scope),
        monitor,
    };
    router.layer(middleware::from_fn_with_state(
        observe,
        observe_legacy_route,
    ))
}

async fn observe_legacy_route(
    State(observe): State<ObserveState>,
    req: Request,
    next: Next,
) -> Response {
    let matched = LegacyRoute::from_request(req.method().as_str(), req.uri().path());
    if let Some(route) = matched {
        let now = UtcTimestamp::parse(&format!("{:.6}", jiff::Timestamp::now())).ok();
        if let Some(at) = now {
            let _ = observe
                .monitor
                .record_call(&observe.installation, route, at);
        }
    }
    let mut response = next.run(req).await;
    if matched.is_some() {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
    }
    response
}

fn unique<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ProblemCode> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .map(|v| v.to_str())
        .transpose()
        .map_err(|_| ProblemCode::AuthUnauthenticated)?;
    if values.next().is_some() {
        return Err(ProblemCode::AuthUnauthenticated);
    }
    Ok(value)
}

enum AuthInput {
    Get(String),
    Post(usize),
}

async fn authenticate(
    req: Request,
    compat: &CompatibilityAccounting,
    input: AuthInput,
) -> Result<(String, StrictJson), ProblemDetails> {
    let denied = ProblemCode::AuthUnauthenticated;
    let (parts, body) = req.into_parts();
    let sig = unique(&parts.headers, WIRE_SIGNATURE_HEADER)?.ok_or(denied)?;
    let idempotency_key = unique(&parts.headers, "idempotency-key")?;
    let nonce = unique(&parts.headers, NONCE_HEADER)?.ok_or(denied)?;
    let expiry = unique(&parts.headers, EXPIRY_HEADER)?.ok_or(denied)?;
    let expires_at = UtcTimestamp::parse(expiry).map_err(|_| denied)?;
    let now = jiff::Timestamp::now();
    if expires_at.inner() <= now
        || expires_at.inner().as_microsecond() - now.as_microsecond() > 60_000_000
    {
        return Err(denied.into());
    }
    let bytes = match input {
        AuthInput::Post(limit) => to_bytes(body, limit)
            .await
            .map_err(|_| ProblemCode::ValidationInvalid)?,
        AuthInput::Get(context) => {
            if parts.method != "GET" || to_bytes(body, 0).await.is_err() {
                return Err(denied.into());
            }
            context.into()
        }
    };
    let document = scan_json_strict(&bytes).map_err(|_| ProblemCode::ValidationInvalid)?;
    let canonical = document
        .canonical_bytes()
        .map_err(|_| ProblemCode::ValidationInvalid)?;
    let (tenant, installation, seller, environment) = compat.scope.parts();
    let frame = json!({
        "schema": "billium.http.request.v1",
        "tenantRef": tenant,
        "installationRef": installation,
        "sellerRef": seller,
        "environment": environment,
        "method": parts.method.as_str(),
        "target": parts.uri.path_and_query().ok_or(denied)?.as_str(),
        "idempotencyKey": idempotency_key,
        "requestSha256": sha256_digest(&canonical),
        "expiresAt": expiry,
        "nonce": nonce,
    });
    let (kid, _) =
        verify_json(&compat.verifier, sig, frame.to_string().as_bytes()).map_err(|_| denied)?;
    compat
        .store
        .dispatch(&compat.scope, nonce, ReserveHttpNonce(expires_at))
        .await?;
    Ok((kid.to_owned(), document))
}

fn sign_outcome(signer: &Ed25519Signer, outcome: Result<(u16, Value), ProblemDetails>) -> Response {
    let (status, mime, value) = match outcome {
        Ok((s, v)) => (s, "application/json", v),
        Err(mut p) => {
            if p.code() == ProblemCode::ReferenceUnknown {
                p = ProblemCode::AuthDenied.into();
            }
            (
                p.code().policy().status,
                "application/problem+json",
                json!(p),
            )
        }
    };
    let Ok(bytes) =
        scan_json_strict(value.to_string().as_bytes()).and_then(|d| d.canonical_bytes())
    else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Ok(signature) = sign_json(signer, &bytes) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Ok(code) = StatusCode::from_u16(status) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    (
        code,
        [
            (header::CONTENT_TYPE.as_str(), mime),
            (WIRE_SIGNATURE_HEADER, signature.as_str()),
            (header::CACHE_CONTROL.as_str(), "no-store"),
        ],
        bytes,
    )
        .into_response()
}

async fn read_legacy(
    Extension(route): Extension<LegacyRoute>,
    State(compat): State<Arc<CompatibilityAccounting>>,
    req: Request,
) -> Response {
    let outcome = async {
        let uri = req.uri().clone();
        let mut context = compat.envelope("billium.accounting.request.v1");
        context["method"] = json!("GET");
        context["target"] = json!(uri.path_and_query().map(|pq| pq.as_str()));
        authenticate(req, &compat, AuthInput::Get(context.to_string())).await?;
        if route == LegacyRoute::Balance {
            let Query(query) = Query::<ReadBalance>::try_from_uri(&uri)
                .map_err(|_| ProblemCode::ValidationInvalid)?;
            let query = query.validate()?;
            let snapshot = compat.store.execute(&compat.scope, query).await?;
            return Ok((200, json!(snapshot)));
        }
        let Query(query) =
            Query::<ReadFacts>::try_from_uri(&uri).map_err(|_| ProblemCode::ValidationInvalid)?;
        let query = query.validate()?;
        let page = compat.store.execute(&compat.scope, query).await?;
        page.validate(query)?;
        let mut response = compat.envelope("billium.accounting.page.v1");
        response["afterCursor"] = json!(query.after_cursor.to_string());
        response["throughCursor"] = json!(page.through.to_string());
        response["limit"] = json!(query.limit);
        response["count"] = json!(page.envelopes.len());
        let facts: Result<Vec<Value>, _> = page
            .envelopes
            .iter()
            .map(|row| serde_json::from_slice(row))
            .collect();
        response["facts"] = json!(facts.map_err(|_| ProblemCode::LookupUnavailable)?);
        Ok((200, response))
    }
    .await;
    sign_outcome(&compat.signer, outcome)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AckV1 {
    #[expect(
        dead_code,
        reason = "validated by schema discriminator before decoding"
    )]
    schema: String,
    tenant_ref: String,
    installation_ref: String,
    seller_ref: String,
    environment: String,
    subscriber_ref: String,
    acked_cursor_seq: DecimalId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AckV2 {
    #[expect(
        dead_code,
        reason = "validated by schema discriminator before decoding"
    )]
    schema: String,
    tenant_ref: String,
    installation_ref: String,
    seller_ref: String,
    environment: String,
    subscriber_ref: String,
    owner_ref: String,
    generation: DecimalId,
    attempt_ref: String,
    acked_cursor_seq: DecimalId,
}

async fn ack_legacy(State(compat): State<Arc<CompatibilityAccounting>>, req: Request) -> Response {
    let outcome = async {
        let idempotency_header = unique(req.headers(), "idempotency-key")?.map(str::to_owned);
        let (kid, doc) = authenticate(req, &compat, AuthInput::Post(BODY_LIMIT)).await?;
        let raw: Value = doc.decode().map_err(|_| ProblemCode::ValidationInvalid)?;
        let schema = raw
            .get("schema")
            .and_then(Value::as_str)
            .ok_or(ProblemCode::ValidationInvalid)?;
        match schema {
            "billium.accounting.ack.v1" => {
                let ack: AckV1 =
                    serde_json::from_value(raw).map_err(|_| ProblemCode::ValidationInvalid)?;
                compat.check_ack_scope(
                    &ack.tenant_ref,
                    &ack.installation_ref,
                    &ack.seller_ref,
                    &ack.environment,
                    &ack.subscriber_ref,
                )?;
                let through = compat
                    .store
                    .dispatch(
                        &compat.scope,
                        &ack.acked_cursor_seq.to_string(),
                        AckFacts {
                            subscriber: ack.subscriber_ref,
                            through: ack.acked_cursor_seq,
                        },
                    )
                    .await?;
                if through.get() < ack.acked_cursor_seq.get() {
                    return Err(ProblemCode::LookupUnavailable.into());
                }
                let mut receipt = compat.envelope("billium.accounting.ack_receipt.v1");
                receipt["ackedCursorSeq"] = json!(through);
                Ok((200, receipt))
            }
            "billium.accounting.ack.v2" => {
                let ack: AckV2 =
                    serde_json::from_value(raw).map_err(|_| ProblemCode::ValidationInvalid)?;
                compat.check_ack_scope(
                    &ack.tenant_ref,
                    &ack.installation_ref,
                    &ack.seller_ref,
                    &ack.environment,
                    &ack.subscriber_ref,
                )?;
                if !valid_reference(&ack.owner_ref)
                    || !valid_reference(&ack.attempt_ref)
                    || idempotency_header
                        .as_deref()
                        .is_some_and(|hdr| hdr != ack.attempt_ref)
                {
                    return Err(ProblemCode::ValidationInvalid.into());
                }
                if compat.owner_keys.get(&kid).map(String::as_str) != Some(ack.owner_ref.as_str()) {
                    return Err(ProblemCode::AuthDenied.into());
                }
                let saved = compat
                    .store
                    .dispatch(
                        &compat.scope,
                        &ack.attempt_ref,
                        AdmittedAckFacts {
                            subscriber: ack.subscriber_ref,
                            owner_ref: ack.owner_ref,
                            generation: ack.generation.get(),
                            through: ack.acked_cursor_seq,
                        },
                    )
                    .await?;
                let mut receipt = compat.envelope("billium.accounting.ack_receipt.v2");
                receipt["attemptRef"] = json!(saved.attempt_ref);
                receipt["ownerRef"] = json!(saved.owner_ref);
                receipt["generation"] = json!(saved.generation.to_string());
                receipt["requestedSeq"] = json!(saved.requested_seq.to_string());
                receipt["acceptedSeq"] = json!(saved.accepted_seq.to_string());
                Ok((200, receipt))
            }
            _ => Err(ProblemCode::SchemaUnsupported.into()),
        }
    }
    .await;
    sign_outcome(&compat.signer, outcome)
}
