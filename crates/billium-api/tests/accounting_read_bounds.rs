//! Verify H03 local (PgStore) and network (HTTP) read bounds against real PostgreSQL 19.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use billium_api::{AccountingSubscriber, accounting_router};
use billium_core::ProblemCode;
use billium_finbridge::{ReadBalance, ReadFacts, parse_archive_ndjson};
use billium_platform::{FinancialTransaction, JsonObject, OutboxEvent};
use billium_ports::SemanticQuery;
use billium_store_pg::TenantScope;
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

async fn get_signed(
    app: &Router,
    path: &str,
    signer: &Ed25519Signer,
) -> Result<axum::response::Response, Box<dyn Error>> {
    let (tenant, installation, seller, environment) = SCOPE;
    let context = json!({
        "schema": "billium.accounting.request.v1",
        "tenantRef": tenant,
        "installationRef": installation,
        "sellerRef": seller,
        "environment": environment,
        "subscriberRef": "books",
        "method": "GET",
        "target": path,
    })
    .to_string();
    let headers = signed_request::headers(signer, SCOPE, "GET", path, context.as_bytes(), None)?;
    let mut request = Request::builder()
        .method("GET")
        .uri(path)
        .body(Body::empty())?;
    request.headers_mut().extend(headers);
    Ok(app.clone().oneshot(request).await?)
}

#[tokio::test]
async fn j4_and_j5_local_pg_and_http_match_and_reject_invalid_bounds() -> Result<(), Box<dyn Error>>
{
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let (tenant, installation, seller, environment) = SCOPE;
    let scope = TenantScope::new(tenant, installation, seller, environment)?;
    let store = store.with_accounting_export(
        scope.clone(),
        JsonObject::encode(&json!({"taxabilityClass":"STANDARD_TAXABLE","priceIncludesVat":true}))?,
    )?;

    // Seed two facts in sequence (cursor 1 and 2).
    let mut tx = store.begin_write(&scope).await?;
    for n in [1_u64, 2] {
        let receipt = billium_core::PrefixedUlid::from_parts("cmd", 0, 0, n)?;
        sqlx::query("INSERT INTO billium_idempotency_receipt (id,command_kind,command_key,digest) VALUES ($1,'payment.captured',$2,$3)")
            .bind(receipt.as_str())
            .bind(format!("k-{n}"))
            .bind(format!("sha256:{n:064x}"))
            .execute(tx.conn())
            .await?;
        tx.append_event(
            &receipt,
            &OutboxEvent {
                id: billium_core::PrefixedUlid::from_parts("evt", 0, 0, n)?,
                topic: "payment.captured.v1".into(),
                occurred_at: "2026-12-01T00:00:00Z".parse()?,
                payload: JsonObject::encode(&json!({
                    "providerAccountRef": "merchant",
                    "providerEffectRef": format!("cap-{n}"),
                    "buyerPartyRef": "buyer",
                    "money": {"currency": "RUB", "amount": if n == 1 { "100.00" } else { "250.50" }}
                }))?,
            },
        )
        .await?;
    }
    tx.commit().await?;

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
    let root = format!("/billium/v1/sellers/{seller}/accounting");

    // J4: valid reads match across local PgStore, HTTP JSON page, and HTTP NDJSON archive.
    for (after, limit, expected_through, expected_count) in [
        (0_i64, 1_u16, 1_i64, 1_usize),
        (0, 100, 2, 2),
        (2, 100, 2, 0),
    ] {
        let query = ReadFacts {
            after_cursor: after,
            limit,
        };
        let local = store.execute(&scope, query).await.map_err(|p| p.title)?;
        assert_eq!(local.through, expected_through);
        assert_eq!(local.envelopes.len(), expected_count);
        assert_eq!(local.validate(query)?.len(), expected_count);

        let path = format!("{root}/facts?afterCursor={after}&limit={limit}");
        let resp = get_signed(&app, &path, &client).await?;
        assert_eq!(resp.status(), 200);
        let sig = resp.headers()[WIRE_SIGNATURE_HEADER].to_str()?.to_owned();
        let body = to_bytes(resp.into_body(), 65536).await?;
        let page: Value = verify_json(&verify, &sig, &body)?.1.decode()?;
        assert_eq!(page["afterCursor"], after.to_string());
        assert_eq!(page["throughCursor"], expected_through.to_string());
        assert_eq!(page["count"], expected_count);
        let http_facts = page["facts"].as_array().ok_or("missing facts")?;
        assert_eq!(http_facts.len(), expected_count);
        for (local_bytes, http_fact) in local.envelopes.iter().zip(http_facts) {
            let local_val: Value = serde_json::from_slice(local_bytes)?;
            assert_eq!(&local_val, http_fact);
        }

        let arch_path = format!("{root}/facts.jcs.ndjson?afterCursor={after}&limit={limit}");
        let arch_resp = get_signed(&app, &arch_path, &client).await?;
        assert_eq!(arch_resp.status(), 200);
        assert_eq!(
            arch_resp.headers()["content-type"].to_str()?,
            "application/x-ndjson"
        );
        let manifest_raw =
            URL_SAFE_NO_PAD.decode(arch_resp.headers()["x-billium-manifest"].as_bytes())?;
        let manifest: Value = verify_json(
            &verify,
            arch_resp.headers()[WIRE_SIGNATURE_HEADER].to_str()?,
            &manifest_raw,
        )?
        .1
        .decode()?;
        assert_eq!(manifest["schema"], "billium.accounting.archive.v1");
        assert_eq!(manifest["afterCursor"], after.to_string());
        assert_eq!(manifest["throughCursor"], expected_through.to_string());
        assert_eq!(manifest["limit"], limit);
        assert_eq!(manifest["count"], expected_count);
        let manifest_sha = manifest["sha256"].as_str().ok_or("missing sha256")?;
        let arch_bytes = to_bytes(arch_resp.into_body(), 65536).await?;
        let parsed = parse_archive_ndjson(query, &arch_bytes, Some(manifest_sha))?;
        assert_eq!(parsed, local);
    }

    // J4: invalid cursor (-1) and limits (0, 101) rejected on both local and HTTP ports.
    for (after, limit) in [(-1_i64, 1_u16), (0, 0), (0, 101)] {
        let local_err = store
            .execute(
                &scope,
                ReadFacts {
                    after_cursor: after,
                    limit,
                },
            )
            .await
            .err()
            .ok_or("expected local rejection")?;
        assert_eq!(local_err.code(), ProblemCode::ValidationInvalid);

        let path = format!("{root}/facts?afterCursor={after}&limit={limit}");
        let resp = get_signed(&app, &path, &client).await?;
        assert_eq!(resp.status(), 400);
    }

    // J5: balance at 0 (three zeros), existing positive (2), missing positive (99), negative (-1).
    let zero_resp = get_signed(
        &app,
        &format!("{root}/reconciliation/subledger-balance?atCursorSeq=0&currency=RUB"),
        &client,
    )
    .await?;
    assert_eq!(zero_resp.status(), 200);
    let sig = zero_resp.headers()[WIRE_SIGNATURE_HEADER]
        .to_str()?
        .to_owned();
    let zero_http: Value =
        verify_json(&verify, &sig, &to_bytes(zero_resp.into_body(), 4096).await?)?
            .1
            .decode()?;
    let zero_local = serde_json::to_value(
        store
            .execute(
                &scope,
                ReadBalance {
                    at_cursor_seq: 0,
                    currency: "RUB".parse()?,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    assert_eq!(zero_http, zero_local);
    assert_eq!(zero_http["openReceivablesMinor"], "0");
    assert_eq!(zero_http["unappliedCashMinor"], "0");
    assert_eq!(zero_http["openExposuresMinor"], "0");

    let pos_local = serde_json::to_value(
        store
            .execute(
                &scope,
                ReadBalance {
                    at_cursor_seq: 2,
                    currency: "RUB".parse()?,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    assert_eq!(pos_local["unappliedCashMinor"], "35050");

    for missing in [-1_i64, 99] {
        let local_err = store
            .execute(
                &scope,
                ReadBalance {
                    at_cursor_seq: missing,
                    currency: "RUB".parse()?,
                },
            )
            .await
            .err()
            .ok_or("expected missing balance rejection")?;
        assert_eq!(local_err.code(), ProblemCode::ValidationInvalid);
        let resp = get_signed(
            &app,
            &format!("{root}/reconciliation/subledger-balance?atCursorSeq={missing}&currency=RUB"),
            &client,
        )
        .await?;
        assert_eq!(resp.status(), 400);
    }

    // J5: archive truncated mid-line or missing trailing LF rejected; full retry succeeds.
    let archive_path = format!("{root}/facts.jcs.ndjson?afterCursor=0&limit=100");
    let archive_resp = get_signed(&app, &archive_path, &client).await?;
    assert_eq!(archive_resp.status(), 200);
    let manifest_raw =
        URL_SAFE_NO_PAD.decode(archive_resp.headers()["x-billium-manifest"].as_bytes())?;
    let manifest: Value = verify_json(
        &verify,
        archive_resp.headers()[WIRE_SIGNATURE_HEADER].to_str()?,
        &manifest_raw,
    )?
    .1
    .decode()?;
    let manifest_sha = manifest["sha256"].as_str().ok_or("missing sha256")?;
    let archive_bytes = to_bytes(archive_resp.into_body(), 65536).await?;
    let query = ReadFacts {
        after_cursor: 0,
        limit: 100,
    };
    let mid_line = &archive_bytes[..archive_bytes.len() - 10];
    let missing_lf = &archive_bytes[..archive_bytes.len() - 1];
    assert_eq!(
        parse_archive_ndjson(query, mid_line, None),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(
        parse_archive_ndjson(query, mid_line, Some(manifest_sha)),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(
        parse_archive_ndjson(query, missing_lf, None),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(
        parse_archive_ndjson(query, missing_lf, Some(manifest_sha)),
        Err(ProblemCode::ValidationInvalid)
    );
    let retried = parse_archive_ndjson(query, &archive_bytes, Some(manifest_sha))?;
    assert_eq!(retried.through, 2);
    assert_eq!(retried.envelopes.len(), 2);

    // Mismatched seller (403) and mismatched subscriber (401) are rejected on both views.
    let other_root = "/billium/v1/sellers/other-seller/accounting";
    for suffix in [
        "facts?afterCursor=0&limit=100",
        "facts.jcs.ndjson?afterCursor=0&limit=100",
    ] {
        let wrong_seller = format!("{other_root}/{suffix}");
        assert_eq!(
            get_signed(&app, &wrong_seller, &client).await?.status(),
            403
        );
        let right_path = format!("{root}/{suffix}");
        let wrong_sub = json!({
            "schema": "billium.accounting.request.v1",
            "tenantRef": tenant,
            "installationRef": installation,
            "sellerRef": seller,
            "environment": environment,
            "subscriberRef": "other-subscriber",
            "method": "GET",
            "target": right_path,
        })
        .to_string();
        let headers = signed_request::headers(
            &client,
            SCOPE,
            "GET",
            &right_path,
            wrong_sub.as_bytes(),
            None,
        )?;
        let mut req = Request::builder()
            .method("GET")
            .uri(&right_path)
            .body(Body::empty())?;
        req.headers_mut().extend(headers);
        assert_eq!(app.clone().oneshot(req).await?.status(), 401);
        assert_eq!(get_signed(&app, &right_path, &client).await?.status(), 200);
    }

    // Read-only B3 comparison writes zero ACKs.
    let mut rtx = store.begin_read(&scope).await?;
    let ack_count: i64 = sqlx::query_scalar("SELECT count(*) FROM billium_accounting_ack")
        .fetch_one(rtx.conn())
        .await?;
    rtx.commit().await?;
    assert_eq!(ack_count, 0);
    Ok(())
}
