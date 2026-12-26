//! Verify H04b balance queries bind the exact target with query string against PG19.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, header},
};
use billium_api::{AccountingSubscriber, accounting_router};
use billium_core::{PrefixedUlid, ProblemCode};
use billium_finbridge::ReadBalance;
use billium_platform::{FinancialTransaction, JsonObject, OutboxEvent};
use billium_ports::SemanticQuery;
use billium_store_pg::{PgStore, TenantScope};
use billium_testkit::TestPg19;
use billium_wire::{Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, verify_json};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use std::{collections::HashMap, error::Error, sync::Arc};
use tower::ServiceExt;

#[path = "support/signed_request.rs"]
mod signed_request;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

const SCOPE: (&str, &str, &str, &str) = (
    support::TENANT,
    "inst_axioma_cloud_ru1",
    "seller_axioma_ooo",
    "test",
);

fn keypair(seed: u8) -> (Ed25519Signer, Ed25519Verifier) {
    let key = SigningKey::from_bytes(&[seed; 32]);
    let verifier = Ed25519Verifier::new(HashMap::from([("key".into(), key.verifying_key())]));
    (Ed25519Signer::new("key".into(), key), verifier)
}

fn sign_get(signer: &Ed25519Signer, target: &str) -> Result<HeaderMap, Box<dyn Error>> {
    let (tenant, installation, seller, environment) = SCOPE;
    let context = json!({
        "schema": "billium.accounting.request.v1",
        "tenantRef": tenant,
        "installationRef": installation,
        "sellerRef": seller,
        "environment": environment,
        "subscriberRef": "books",
        "method": "GET",
        "target": target,
    })
    .to_string();
    signed_request::headers(signer, SCOPE, "GET", target, context.as_bytes(), None)
}

async fn send_get(
    app: &Router,
    uri: &str,
    headers: HeaderMap,
) -> Result<axum::response::Response, Box<dyn Error>> {
    let mut req = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())?;
    req.headers_mut().extend(headers);
    Ok(app.clone().oneshot(req).await?)
}

async fn seed_capture(
    store: &PgStore,
    scope: &TenantScope,
    seq: u64,
    amount: &str,
) -> Result<(), Box<dyn Error>> {
    let mut tx = store.begin_write(scope).await?;
    let receipt = PrefixedUlid::from_parts("cmd", 0, 0, seq)?;
    sqlx::query("INSERT INTO billium_idempotency_receipt (id,command_kind,command_key,digest) VALUES ($1,'payment.captured',$2,$3)")
        .bind(receipt.as_str())
        .bind(format!("bal-{seq}"))
        .bind(format!("sha256:{seq:064x}"))
        .execute(tx.conn())
        .await?;
    tx.append_event(
        &receipt,
        &OutboxEvent {
            id: PrefixedUlid::from_parts("evt", 0, 0, seq)?,
            topic: "payment.captured.v1".into(),
            occurred_at: "2026-12-01T00:00:00Z".parse()?,
            payload: JsonObject::encode(&json!({
                "providerAccountRef": "merchant",
                "providerEffectRef": format!("cap-{seq}"),
                "buyerPartyRef": "buyer",
                "money": {"currency": "RUB", "amount": amount}
            }))?,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn fetch_verified(
    app: &Router,
    signer: &Ed25519Signer,
    verify: &Ed25519Verifier,
    target: &str,
) -> Result<(u16, String, Value), Box<dyn Error>> {
    let resp = send_get(app, target, sign_get(signer, target)?).await?;
    let status = resp.status().as_u16();
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let sig = resp.headers()[WIRE_SIGNATURE_HEADER].to_str()?.to_owned();
    let body = to_bytes(resp.into_body(), 16384).await?;
    let value: Value = verify_json(verify, &sig, &body)?.1.decode()?;
    Ok((status, content_type, value))
}

#[tokio::test]
async fn j5_and_j6_balance_exact_target_query_and_historical_snapshots()
-> Result<(), Box<dyn Error>> {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let (tenant, installation, seller, environment) = SCOPE;
    let scope = TenantScope::new(tenant, installation, seller, environment)?;
    let store = store.with_accounting_export(
        scope.clone(),
        JsonObject::encode(&json!({"taxabilityClass":"STANDARD_TAXABLE","priceIncludesVat":true}))?,
    )?;
    seed_capture(&store, &scope, 1, "100.00").await?;
    seed_capture(&store, &scope, 2, "250.50").await?;

    let (client, ingress) = keypair(1);
    let (signer, verify) = keypair(2);
    let service = Arc::new(AccountingSubscriber::new(
        store.clone(),
        scope.clone(),
        "books".into(),
        ingress,
        signer,
    )?);
    let app = accounting_router(service);
    let balance = |query: &str| {
        format!("/billium/v1/sellers/{seller}/accounting/reconciliation/subledger-balance?{query}")
    };

    // Exact parity between local PgStore and HTTP for cursor 0, positive RUB, and positive EUR.
    let mut saved = HashMap::new();
    for (cursor, currency, expected_cash) in
        [(0_i64, "RUB", "0"), (2, "RUB", "35050"), (2, "EUR", "0")]
    {
        let target = balance(&format!("atCursorSeq={cursor}&currency={currency}"));
        let (status, ct, http_val) = fetch_verified(&app, &client, &verify, &target).await?;
        assert_eq!(status, 200);
        assert_eq!(ct, "application/json");
        let local_val = serde_json::to_value(
            store
                .execute(
                    &scope,
                    ReadBalance {
                        at_cursor_seq: cursor,
                        currency: currency.parse()?,
                    },
                )
                .await
                .map_err(|p| p.title)?,
        )?;
        assert_eq!(http_val, local_val);
        assert_eq!(http_val["openReceivablesMinor"], "0");
        assert_eq!(http_val["unappliedCashMinor"], expected_cash);
        assert_eq!(http_val["openExposuresMinor"], "0");
        saved.insert((cursor, currency), http_val);
    }

    // Missing positive position (99), negative (-1), leading zero, lowercase currency, unknown param -> 400.
    for bad_query in [
        "atCursorSeq=99&currency=RUB",
        "atCursorSeq=-1&currency=RUB",
        "atCursorSeq=02&currency=RUB",
        "atCursorSeq=2&currency=rub",
        "atCursorSeq=2&currency=RUB&extra=1",
    ] {
        let (status, ct, body) =
            fetch_verified(&app, &client, &verify, &balance(bad_query)).await?;
        assert_eq!(status, 400, "query={bad_query}");
        assert_eq!(ct, "application/problem+json");
        assert_eq!(body["code"], "billium.validation.invalid");
    }
    assert_eq!(
        store
            .execute(
                &scope,
                ReadBalance {
                    at_cursor_seq: 99,
                    currency: "RUB".parse()?,
                },
            )
            .await
            .err()
            .ok_or("expected missing balance error")?
            .code(),
        ProblemCode::ValidationInvalid
    );

    // J6: mutating the query of a prepared request fails with 401 and no redirect Location.
    let prepared_target = balance("atCursorSeq=0&currency=RUB");
    for mutated in [
        balance("atCursorSeq=2&currency=RUB"),
        balance("atCursorSeq=0&currency=EUR"),
        balance("currency=RUB&atCursorSeq=0"),
        balance("atCursorSeq=0&currency=RUB&extra=1"),
        balance("atCursorSeq=%30&currency=RUB"),
    ] {
        let resp = send_get(&app, &mutated, sign_get(&client, &prepared_target)?).await?;
        assert_eq!(resp.status(), 401, "mutated={mutated}");
        assert!(resp.headers().get(header::LOCATION).is_none());
    }

    // Different sellerRef in path -> 403 without redirect; legacy path -> 404 without redirect.
    let wrong_seller = "/billium/v1/sellers/other-seller/accounting/reconciliation/subledger-balance?atCursorSeq=0&currency=RUB";
    let resp = send_get(&app, wrong_seller, sign_get(&client, wrong_seller)?).await?;
    assert_eq!(resp.status(), 403);
    assert!(resp.headers().get(header::LOCATION).is_none());

    let legacy = send_get(
        &app,
        "/api/v1/aifina/reconciliation/account-62?atCursorSeq=0&currency=RUB",
        HeaderMap::new(),
    )
    .await?;
    assert_eq!(legacy.status(), 404);
    assert!(legacy.headers().get(header::LOCATION).is_none());

    // Historical snapshots at 0 and 2 remain identical after appending cursor 3.
    seed_capture(&store, &scope, 3, "500.00").await?;
    for (cursor, currency) in [(0_i64, "RUB"), (2, "RUB")] {
        let target = balance(&format!("atCursorSeq={cursor}&currency={currency}"));
        let (status, _, replayed) = fetch_verified(&app, &client, &verify, &target).await?;
        assert_eq!(status, 200);
        assert_eq!(replayed, saved[&(cursor, currency)]);
    }
    let (status, _, latest) = fetch_verified(
        &app,
        &client,
        &verify,
        &balance("atCursorSeq=3&currency=RUB"),
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(latest["unappliedCashMinor"], "85050");

    // Read-only B3 comparison writes zero ACKs.
    let mut rtx = store.begin_read(&scope).await?;
    let ack_count: i64 = sqlx::query_scalar("SELECT count(*) FROM billium_accounting_ack")
        .fetch_one(rtx.conn())
        .await?;
    rtx.commit().await?;
    assert_eq!(ack_count, 0);
    Ok(())
}
