use super::{Request, to_bytes, verify_json};
use axum::http::HeaderMap;
use billium_core::{
    ProblemCode, ProblemDetails, StrictJson, UtcTimestamp, scan_json_strict, sha256_digest,
};
use billium_ports::CommandBus;
use billium_store_pg::{ReserveHttpNonce, TenantScope};
use billium_wire::{Ed25519Verifier, WIRE_SIGNATURE_HEADER};
use serde_json::json;

pub(super) enum Input {
    Get(String),
    Post(usize),
}

const DENIED: ProblemCode = ProblemCode::AuthUnauthenticated;
const NONCE: &str = "x-billium-nonce";
const EXPIRY: &str = "x-billium-expires-at";

pub(super) fn unique<'a>(
    headers: &'a HeaderMap,
    name: &str,
) -> Result<Option<&'a str>, ProblemCode> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .map(|v| v.to_str())
        .transpose()
        .map_err(|_| DENIED)?;
    if values.next().is_some() {
        return Err(DENIED);
    }
    Ok(value)
}

pub(super) async fn authenticate(
    req: Request,
    verifier: &Ed25519Verifier,
    scope: &TenantScope,
    store: &impl CommandBus<ReserveHttpNonce, Context = TenantScope, Receipt = ()>,
    input: Input,
) -> Result<StrictJson, ProblemDetails> {
    authenticate_with_kid(req, verifier, scope, store, input)
        .await
        .map(|(_, doc)| doc)
}

pub(super) async fn authenticate_with_kid(
    req: Request,
    verifier: &Ed25519Verifier,
    scope: &TenantScope,
    store: &impl CommandBus<ReserveHttpNonce, Context = TenantScope, Receipt = ()>,
    input: Input,
) -> Result<(String, StrictJson), ProblemDetails> {
    let (parts, body) = req.into_parts();
    let sig = unique(&parts.headers, WIRE_SIGNATURE_HEADER)?.ok_or(DENIED)?;
    let idempotency_key = unique(&parts.headers, "idempotency-key")?;
    let nonce = unique(&parts.headers, NONCE)?.ok_or(DENIED)?;
    let expiry = unique(&parts.headers, EXPIRY)?.ok_or(DENIED)?;
    let expires_at = UtcTimestamp::parse(expiry).map_err(|_| DENIED)?;
    let now = jiff::Timestamp::now();
    if expires_at.inner() <= now
        || expires_at.inner().as_microsecond() - now.as_microsecond() > 60_000_000
    {
        return Err(DENIED.into());
    }
    let bytes = match input {
        Input::Post(limit) => to_bytes(body, limit)
            .await
            .map_err(|_| ProblemCode::ValidationInvalid)?,
        Input::Get(context) => {
            if parts.method != "GET" || to_bytes(body, 0).await.is_err() {
                return Err(DENIED.into());
            }
            context.into()
        }
    };
    let document = scan_json_strict(&bytes).map_err(|_| ProblemCode::ValidationInvalid)?;
    let canonical = document
        .canonical_bytes()
        .map_err(|_| ProblemCode::ValidationInvalid)?;
    let (tenant, installation, seller, environment) = scope.parts();
    let frame = json!({
        "schema":"billium.http.request.v1",
        "tenantRef":tenant, "installationRef":installation, "sellerRef":seller, "environment":environment,
        "method":parts.method.as_str(), "target":parts.uri.path_and_query().ok_or(DENIED)?.as_str(),
        "idempotencyKey":idempotency_key,
        "requestSha256":sha256_digest(&canonical), "expiresAt":expiry, "nonce":nonce,
    });
    let (kid, _) = verify_json(verifier, sig, frame.to_string().as_bytes()).map_err(|_| DENIED)?;
    store
        .dispatch(scope, nonce, ReserveHttpNonce(expires_at))
        .await?;
    Ok((kid.to_owned(), document))
}
