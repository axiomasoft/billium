use crate::adapters::{HttpProfile, ledger_routes, ledger_tests::test_host};
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use billium_collection::{
    CollectionConsentGuard, CollectionNotification, CollectionNotificationPort, ConsentKey,
    HostConsentAuthority,
};
use billium_core::ProblemCode;
use billium_ports::PortFuture;
use billium_store_pg::{ExecutionContext, FinancialContext, PgCollection, PgDunning};
use billium_wire::{WIRE_SIGNATURE_HEADER, sign_json};
use serde_json::json;
use std::{error::Error, sync::Arc};
use tower::ServiceExt;

struct Host;
impl CollectionConsentGuard<FinancialContext> for Host {
    fn current_authority<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a ConsentKey,
    ) -> PortFuture<'a, HostConsentAuthority> {
        Box::pin(async { Err(ProblemCode::AuthDenied.into()) })
    }
}
impl CollectionNotificationPort<FinancialContext> for Host {
    fn deliver<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a CollectionNotification,
    ) -> PortFuture<'a, ()> {
        Box::pin(async { Err(ProblemCode::AuthDenied.into()) })
    }
}

#[tokio::test]
async fn signed_collection_routes_enforce_scope_and_management_before_database_access()
-> Result<(), Box<dyn Error>> {
    let (host, signer) = test_host()?;
    let context = ExecutionContext::new(host.context.financial.clone(), "payments", false)?;
    let services = (
        PgCollection::new(host.store.clone(), Arc::new(Host)),
        PgDunning::new(host.store.clone(), Arc::new(Host)),
        context,
    );
    let app = super::collection::routes(ledger_routes(HttpProfile::LedgerOnly), services)
        .with_state(Arc::new(host));
    for (route, payload) in [
        (
            "collection-queries",
            json!({"query":{"caseRef":"dnc_00000000000000000000000001"}}),
        ),
        (
            "collection-commands",
            json!({"commandKey":"manage","command":{"operation":"dunning","input":{"action":"evaluate_signals","input":{"caseRef":"dnc_00000000000000000000000001","asOf":"2026-12-01T00:00:00Z"}}}}),
        ),
    ] {
        for seller in ["seller-a", "other"] {
            let mut body = json!({"schema":if route.ends_with("queries") {"collection.host.query.v1"} else {"collection.host.command.v1"},"installationRef":"inst-test","environment":"test","sellerRef":"seller-a"});
            body.as_object_mut()
                .ok_or("object")?
                .extend(payload.as_object().ok_or("object")?.clone());
            let body = body.to_string();
            let signature = sign_json(&signer, body.as_bytes())?;
            let request = Request::builder()
                .method("POST")
                .uri(format!("/billium/v1/sellers/{seller}/{route}"))
                .header("content-type", "application/json")
                .header(WIRE_SIGNATURE_HEADER, signature)
                .body(Body::from(body))?;
            let response = app.clone().oneshot(request).await?;
            assert_eq!(response.status(), 403);
            let body: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 8192).await?)?;
            assert_eq!(body["code"], "billium.auth.denied");
        }
    }
    Ok(())
}
