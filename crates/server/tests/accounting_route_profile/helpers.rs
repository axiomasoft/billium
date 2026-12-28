//! Integration regression helpers for route profile retirement and compatibility checks.
use billium_api::AccountingSubscriber;
use billium_core::{PrefixedUlid, UtcTimestamp};
use billium_finbridge::FactProjector;
use billium_ports::CommandBus;
use billium_server::{CompatibilityAccounting, LegacyRouteMonitor, accounting_export_router};
use billium_store_pg::{AckAdmissionAction, AckTransitionCommand, PgStore, TenantScope};
use billium_wire::{Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, verify_json};
use ed25519_dalek::{SigningKey, VerifyingKey};
use reqwest::header::{CACHE_CONTROL, LOCATION};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    error::Error,
    process::Command,
    sync::Arc,
};
use tokio::net::TcpListener;

use super::{INST_MAIN, SELLER, SUBSCRIBER, signed_request, support};

pub(super) type TestResult<T = ()> = Result<T, Box<dyn Error>>;
pub(super) const MAIN_SCOPE: (&str, &str, &str, &str) =
    (support::TENANT, INST_MAIN, SELLER, "test");

pub(super) fn utc_offset(secs: i64) -> TestResult<UtcTimestamp> {
    let shifted = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(secs);
    Ok(UtcTimestamp::parse(&format!("{shifted:.6}"))?)
}

pub(super) fn signer_pair(kid: &str, seed: u8) -> (Ed25519Signer, VerifyingKey) {
    let key = SigningKey::from_bytes(&[seed; 32]);
    let verifying = key.verifying_key();
    (Ed25519Signer::new(kid.into(), key), verifying)
}

pub(super) async fn seed_fact_and_balance(
    store: &PgStore,
    scope: &TenantScope,
    cursor: u64,
    cash_delta: i64,
    unapplied_cash: i64,
) -> TestResult {
    let examples: Vec<Value> = serde_json::from_slice(include_bytes!(
        "../../../../contracts/finbridge/fact_v1_examples.json"
    ))?;
    let mut draft = examples
        .into_iter()
        .find(|f| f["factType"] == "payment.captured")
        .ok_or("missing payment.captured fixture")?;
    for field in ["schema", "sourceFactRef", "digest"] {
        draft
            .as_object_mut()
            .ok_or("expected object")?
            .remove(field);
    }
    let (_, installation, seller, environment) = scope.parts();
    draft["installationRef"] = json!(installation);
    draft["sellerRef"] = json!(seller);
    draft["environment"] = json!(environment);
    draft["cursorSeq"] = json!(cursor.to_string());
    draft["aggregateRef"] = json!(format!("pay_route_{cursor}"));
    draft["revision"] = json!(1);
    let fact = FactProjector::new()?.project(&serde_json::to_vec(&draft)?)?;
    let cmd_id = PrefixedUlid::from_parts("cmd", 0, 0, cursor)?;
    let fct_id = PrefixedUlid::from_parts("fct", 0, 0, cursor)?;
    let evt_id = PrefixedUlid::from_parts("evt", 0, 0, cursor)?;
    let mut tx = store.begin_write(scope).await?;
    sqlx::query(
        "INSERT INTO billium_idempotency_receipt (id,command_kind,command_key,digest)
         VALUES ($1,'payment.captured',$2,$3)",
    )
    .bind(cmd_id.as_str())
    .bind(format!("route-seed-{cursor}"))
    .bind(fact.digest())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO billium_accounting_fact
         (id,receipt_id,event_id,cursor_seq,fact_type,aggregate_ref,source_fact_ref,digest,economic_sha256,envelope)
         VALUES ($1,$2,$3,$4,'payment.captured',$5,$6,$7,$8,$9)",
    )
    .bind(fct_id.as_str())
    .bind(cmd_id.as_str())
    .bind(evt_id.as_str())
    .bind(i64::try_from(cursor)?)
    .bind(draft["aggregateRef"].as_str())
    .bind(fact.source_fact_ref())
    .bind(fact.digest())
    .bind(fact.economic_content_sha256())
    .bind(fact.canonical_bytes())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO billium_balance_checkpoint
         (currency,cursor_seq,ar_delta,cash_delta,exposure_delta,open_ar,unapplied_cash,open_exposure)
         VALUES ('RUB',$1,0,$2,0,0,$3,0)",
    )
    .bind(i64::try_from(cursor)?)
    .bind(cash_delta)
    .bind(unapplied_cash)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn transition(
    store: &PgStore,
    scope: &TenantScope,
    op_ref: &str,
    action: AckAdmissionAction,
    expected_generation: i64,
    owner_ref: Option<&str>,
) -> TestResult {
    store
        .dispatch(
            scope,
            op_ref,
            AckTransitionCommand {
                subscriber: SUBSCRIBER.into(),
                action,
                expected_generation,
                owner_ref: owner_ref.map(str::to_owned),
            },
        )
        .await
        .map_err(|p| p.title)?;
    Ok(())
}

pub(super) async fn spawn_export(
    store: &PgStore,
    scope: &TenantScope,
    keys: &HashMap<String, VerifyingKey>,
    owner_keys: &BTreeMap<String, String>,
    server_key: &SigningKey,
    seller_routes_only: bool,
    monitor: LegacyRouteMonitor,
) -> TestResult<(tokio::task::JoinHandle<()>, String)> {
    let sub = Arc::new(
        AccountingSubscriber::new(
            store.clone(),
            scope.clone(),
            SUBSCRIBER.into(),
            Ed25519Verifier::new(keys.clone()),
            Ed25519Signer::new("server".into(), server_key.clone()),
        )?
        .with_owner_keys(owner_keys.clone())?,
    );
    let compat = Arc::new(CompatibilityAccounting::new(
        store.clone(),
        scope.clone(),
        SUBSCRIBER.into(),
        Ed25519Verifier::new(keys.clone()),
        Ed25519Signer::new("server".into(), server_key.clone()),
        owner_keys.clone(),
    )?);
    let app = accounting_export_router(sub, compat, seller_routes_only, monitor);
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((task, origin))
}

pub(super) async fn signed_get(
    http: &reqwest::Client,
    origin: &str,
    target: &str,
    signer: &Ed25519Signer,
    verifier: &Ed25519Verifier,
) -> TestResult<(u16, Value)> {
    let (tenant, installation, seller, environment) = MAIN_SCOPE;
    let context = json!({
        "schema": "billium.accounting.request.v1",
        "tenantRef": tenant,
        "installationRef": installation,
        "sellerRef": seller,
        "environment": environment,
        "subscriberRef": SUBSCRIBER,
        "method": "GET",
        "target": target,
    });
    let headers = signed_request::headers(
        signer,
        MAIN_SCOPE,
        "GET",
        target,
        context.to_string().as_bytes(),
        None,
    )?;
    let resp = http
        .get(format!("{origin}{target}"))
        .headers(headers)
        .send()
        .await?;
    let status = resp.status().as_u16();
    assert_eq!(
        resp.headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert!(resp.headers().get(LOCATION).is_none());
    let sig = resp.headers()[WIRE_SIGNATURE_HEADER].to_str()?.to_owned();
    let body = resp.bytes().await?;
    Ok((status, verify_json(verifier, &sig, &body)?.1.decode()?))
}

pub(super) async fn signed_post(
    http: &reqwest::Client,
    origin: &str,
    target: &str,
    body: &Value,
    signer: &Ed25519Signer,
    verifier: &Ed25519Verifier,
    key: Option<&str>,
) -> TestResult<(u16, Value)> {
    let raw = body.to_string();
    let headers = signed_request::headers(signer, MAIN_SCOPE, "POST", target, raw.as_bytes(), key)?;
    let resp = http
        .post(format!("{origin}{target}"))
        .header("content-type", "application/json")
        .headers(headers)
        .body(raw)
        .send()
        .await?;
    let status = resp.status().as_u16();
    assert_eq!(
        resp.headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert!(resp.headers().get(LOCATION).is_none());
    let sig = resp.headers()[WIRE_SIGNATURE_HEADER].to_str()?.to_owned();
    let bytes = resp.bytes().await?;
    Ok((status, verify_json(verifier, &sig, &bytes)?.1.decode()?))
}

pub(super) fn check_config(config: &Value) -> TestResult<std::process::Output> {
    let file = tempfile::NamedTempFile::new()?;
    std::fs::write(file.path(), config.to_string())?;
    Ok(Command::new(env!("CARGO_BIN_EXE_billium-server"))
        .arg("--check-config")
        .env("BILLIUM_HOST_CONFIG", file.path())
        .output()?)
}
