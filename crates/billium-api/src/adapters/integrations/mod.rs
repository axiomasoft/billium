//! Published compatibility bindings. New hosts can mount the seller API alone.
use super::accounting::{AccountingSubscriber, View, ack, read, seller_accounting_router};
use axum::{
    Extension, Router,
    routing::{get, post},
};
use serde::Deserialize;
use std::sync::Arc;

/// Named host composition from the packaged module manifest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HttpProfile {
    /// External execution with an optional HTTP server.
    EmbeddedCommerz,
    /// External execution with a dedicated ledger HTTP server.
    #[default]
    LedgerOnly,
    /// Local execution without HTTP delivery.
    StandaloneBillium,
    /// Server-owned execution.
    RemoteBillium,
}

impl HttpProfile {
    /// Embedded execution profile, retaining the serialized legacy spelling.
    pub const EMBEDDED: Self = Self::EmbeddedCommerz;
}

/// Backward-compatible exporter with the three historical subscriber paths.
/// Verify each request against its original signed target, without redirects.
pub fn accounting_router(service: Arc<AccountingSubscriber>) -> Router {
    let aliases = Router::new()
        .route(
            "/api/v1/aifina/facts",
            get(read).layer(Extension(View::Facts)),
        )
        .route(
            "/api/v1/aifina/reconciliation/account-62",
            get(read).layer(Extension(View::Balance)),
        )
        .route("/api/v1/aifina/cursors/ack", post(ack))
        .with_state(service.clone());
    seller_accounting_router(service).merge(aliases)
}
