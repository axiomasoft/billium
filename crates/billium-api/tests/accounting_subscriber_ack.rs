//! Verify H04c / J7 per-subscriber ACK preserves the committed maximum watermark against PG19.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use billium_api::{AccountingSubscriber, accounting_router};
use billium_core::{DecimalId, PrefixedUlid, ProblemCode};
use billium_finbridge::AckFacts;
use billium_platform::{FinancialTransaction, JsonObject, OutboxEvent};
use billium_ports::CommandBus;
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

async fn seed_facts(store: &PgStore, scope: &TenantScope) -> Result<(), Box<dyn Error>> {
    let mut tx = store.begin_write(scope).await?;
    for n in [1_u64, 2, 3] {
        let receipt = PrefixedUlid::from_parts("cmd", 0, 0, n)?;
        sqlx::query("INSERT INTO billium_idempotency_receipt (id,command_kind,command_key,digest) VALUES ($1,'payment.captured',$2,$3)")
            .bind(receipt.as_str())
            .bind(format!("ack-seed-{n}"))
            .bind(format!("sha256:{n:064x}"))
            .execute(tx.conn())
            .await?;
        tx.append_event(
            &receipt,
            &OutboxEvent {
                id: PrefixedUlid::from_parts("evt", 0, 0, n)?,
                topic: "payment.captured.v1".into(),
                occurred_at: "2026-12-01T00:00:00Z".parse()?,
                payload: JsonObject::encode(&json!({
                    "providerAccountRef": "merchant",
                    "providerEffectRef": format!("cap-{n}"),
                    "buyerPartyRef": "buyer",
                    "money": {"currency": "RUB", "amount": "100.00"}
                }))?,
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn post_ack(
    app: &Router,
    path: &str,
    body: &Value,
    client: &Ed25519Signer,
    verify: &Ed25519Verifier,
) -> Result<(u16, Value, bool), Box<dyn Error>> {
    let raw = body.to_string();
    let headers = signed_request::headers(client, SCOPE, "POST", path, raw.as_bytes(), None)?;
    let mut req = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(raw))?;
    req.headers_mut().extend(headers);
    let resp = app.clone().oneshot(req).await?;
    let status = resp.status().as_u16();
    let no_store = resp
        .headers()
        .get(header::CACHE_CONTROL)
        .is_some_and(|v| v == "no-store");
    let sig = resp.headers()[WIRE_SIGNATURE_HEADER].to_str()?.to_owned();
    let bytes = to_bytes(resp.into_body(), 16384).await?;
    let decoded: Value = verify_json(verify, &sig, &bytes)?.1.decode()?;
    Ok((status, decoded, no_store))
}

async fn saved_ack(
    store: &PgStore,
    scope: &TenantScope,
    subscriber: &str,
) -> Result<Option<i64>, Box<dyn Error>> {
    let mut tx = store.begin_read(scope).await?;
    let seq: Option<i64> =
        sqlx::query_scalar("SELECT through_seq FROM billium_accounting_ack WHERE subscriber=$1")
            .bind(subscriber)
            .fetch_optional(tx.conn())
            .await?;
    tx.commit().await?;
    Ok(seq)
}

#[tokio::test]
async fn j7_subscriber_ack_preserves_max_and_isolates_subscribers() -> Result<(), Box<dyn Error>> {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let (tenant, installation, seller, environment) = SCOPE;
    let scope = TenantScope::new(tenant, installation, seller, environment)?;
    let store = store.with_accounting_export(
        scope.clone(),
        JsonObject::encode(&json!({"taxabilityClass":"STANDARD_TAXABLE","priceIncludesVat":true}))?,
    )?;
    seed_facts(&store, &scope).await?;

    let (books_client, books_ingress) = keypair(1);
    let (books_signer, books_verify) = keypair(2);
    let books_app = accounting_router(Arc::new(AccountingSubscriber::new(
        store.clone(),
        scope.clone(),
        "books".into(),
        books_ingress,
        books_signer,
    )?));

    let (second_client, second_ingress) = keypair(3);
    let (second_signer, second_verify) = keypair(4);
    let second_app = accounting_router(Arc::new(AccountingSubscriber::new(
        store.clone(),
        scope.clone(),
        "second".into(),
        second_ingress,
        second_signer,
    )?));

    let ack_path = format!("/billium/v1/sellers/{seller}/accounting/cursors/ack");
    let ack_body = |subscriber: &str, seq: &str| {
        json!({
            "schema": "billium.accounting.ack.v1",
            "tenantRef": tenant,
            "installationRef": installation,
            "sellerRef": seller,
            "environment": environment,
            "subscriberRef": subscriber,
            "ackedCursorSeq": seq,
        })
    };

    // Legacy ACK endpoint is not mounted.
    let legacy = books_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/aifina/cursors/ack")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(legacy.status(), 404);

    // Acknowledge existing cursor 2, replay 2, then send lower existing cursor 1.
    for (requested, expected_through) in [("2", "2"), ("2", "2"), ("1", "2")] {
        let (status, receipt, no_store) = post_ack(
            &books_app,
            &ack_path,
            &ack_body("books", requested),
            &books_client,
            &books_verify,
        )
        .await?;
        assert_eq!(status, 200);
        assert!(no_store);
        assert_eq!(receipt["schema"], "billium.accounting.ack_receipt.v1");
        assert_eq!(receipt["subscriberRef"], "books");
        assert_eq!(receipt["ackedCursorSeq"], expected_through);
        // Receipt above local requested position signals reconciliation is required.
        let acked: i64 = receipt["ackedCursorSeq"]
            .as_str()
            .ok_or("missing ackedCursorSeq")?
            .parse()?;
        let req_seq: i64 = requested.parse()?;
        assert_eq!(acked > req_seq, requested == "1");
    }
    assert_eq!(saved_ack(&store, &scope, "books").await?, Some(2));
    // Local port agrees on non-decreasing maximum.
    let local_through = store
        .dispatch(
            &scope,
            "1",
            AckFacts {
                subscriber: "books".into(),
                through: DecimalId::new(1)?,
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(local_through.get(), 2);

    // Missing positive position and malformed cursor values are rejected without changing max.
    for invalid_seq in ["99", "0", "-1", "02"] {
        let (status, body, no_store) = post_ack(
            &books_app,
            &ack_path,
            &ack_body("books", invalid_seq),
            &books_client,
            &books_verify,
        )
        .await?;
        assert_eq!(status, 400, "seq={invalid_seq}");
        assert!(no_store);
        assert_eq!(body["code"], "billium.validation.invalid");
    }
    let mut bad_schema = ack_body("books", "2");
    bad_schema["schema"] = json!("billium.accounting.ack.v99");
    let (status, body, _) = post_ack(
        &books_app,
        &ack_path,
        &bad_schema,
        &books_client,
        &books_verify,
    )
    .await?;
    assert_eq!(status, 400);
    assert_eq!(body["code"], "billium.schema.unsupported");

    // Foreign subscriber and mismatched scope fields are denied without mutating either subscriber.
    let (status, _, _) = post_ack(
        &books_app,
        &ack_path,
        &ack_body("second", "3"),
        &books_client,
        &books_verify,
    )
    .await?;
    assert_eq!(status, 403);
    assert_eq!(saved_ack(&store, &scope, "second").await?, None);

    let wrong_seller_path = "/billium/v1/sellers/other-seller/accounting/cursors/ack";
    let (status, _, _) = post_ack(
        &books_app,
        wrong_seller_path,
        &ack_body("books", "3"),
        &books_client,
        &books_verify,
    )
    .await?;
    assert_eq!(status, 403);

    for (field, value) in [
        ("tenantRef", "other-tenant"),
        ("installationRef", "other-inst"),
        ("sellerRef", "other-seller"),
        ("environment", "prod"),
    ] {
        let mut wrong = ack_body("books", "3");
        wrong[field] = json!(value);
        let (status, body, _) =
            post_ack(&books_app, &ack_path, &wrong, &books_client, &books_verify).await?;
        assert_eq!(status, 403, "field={field}");
        assert_eq!(body["code"], "billium.auth.denied");
    }
    assert_eq!(saved_ack(&store, &scope, "books").await?, Some(2));
    assert_eq!(
        store
            .dispatch(
                &scope,
                "99",
                AckFacts {
                    subscriber: "books".into(),
                    through: DecimalId::new(99)?,
                },
            )
            .await
            .err()
            .ok_or("expected missing cursor error")?
            .code(),
        ProblemCode::ValidationInvalid
    );

    // Independent second subscriber tracks its own watermark without affecting books.
    let (status, receipt, _) = post_ack(
        &second_app,
        &ack_path,
        &ack_body("second", "1"),
        &second_client,
        &second_verify,
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(receipt["ackedCursorSeq"], "1");
    let (status, _, _) = post_ack(
        &second_app,
        &ack_path,
        &ack_body("books", "3"),
        &second_client,
        &second_verify,
    )
    .await?;
    assert_eq!(status, 403);
    assert_eq!(saved_ack(&store, &scope, "books").await?, Some(2));
    assert_eq!(saved_ack(&store, &scope, "second").await?, Some(1));

    // Advancing books to 3 and sending stale 2 leaves books=3 and second=1.
    for (req_seq, expected) in [("3", "3"), ("2", "3")] {
        let (status, receipt, _) = post_ack(
            &books_app,
            &ack_path,
            &ack_body("books", req_seq),
            &books_client,
            &books_verify,
        )
        .await?;
        assert_eq!(status, 200);
        assert_eq!(receipt["ackedCursorSeq"], expected);
    }
    assert_eq!(saved_ack(&store, &scope, "books").await?, Some(3));
    assert_eq!(saved_ack(&store, &scope, "second").await?, Some(1));
    Ok(())
}
