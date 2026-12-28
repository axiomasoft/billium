//! Guarded compatibility alias router for the three historical accounting paths.
//! Delegates auth, replay protection, and the durable `AckAdmission` gate directly
//! to [`AccountingSubscriber`] so canonical and legacy routes share one implementation.
use super::accounting_routes::{InstallationKey, LegacyRoute, LegacyRouteMonitor};
use axum::{
    Extension, Router,
    extract::{Request, State},
    http::header,
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use billium_api::{AccountingSubscriber, accounting_router};
use billium_core::{ProblemCode, UtcTimestamp};
use billium_platform::valid_reference;
use billium_store_pg::{PgStore, TenantScope};
use billium_wire::{Ed25519Signer, Ed25519Verifier};
use std::{collections::BTreeMap, sync::Arc};

/// Server-side state backing the three opt-in compatibility aliases when `seller_routes_only = false`.
pub struct CompatibilityAccounting {
    scope: TenantScope,
    inner: AccountingSubscriber,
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
        validate_owner_keys(&owner_keys)?;
        let inner = AccountingSubscriber::new(store, scope.clone(), subscriber, verifier, signer)?
            .with_owner_keys(owner_keys)?;
        Ok(Self { scope, inner })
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

async fn read_legacy(
    Extension(route): Extension<LegacyRoute>,
    State(compat): State<Arc<CompatibilityAccounting>>,
    req: Request,
) -> Response {
    match route {
        LegacyRoute::Balance => compat.inner.handle_balance(req).await,
        LegacyRoute::Facts => compat.inner.handle_facts(req).await,
        LegacyRoute::CursorAck => compat.inner.handle_ack(req).await,
    }
}

async fn ack_legacy(State(compat): State<Arc<CompatibilityAccounting>>, req: Request) -> Response {
    compat.inner.handle_ack(req).await
}
