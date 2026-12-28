//! Shared PG19 + HTTP helpers for owner- and generation-bound accounting ACK tests.
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, header};
use billium_api::{AccountingSubscriber, accounting_router};
use billium_core::{DecimalId, PrefixedUlid, ProblemCode};
use billium_finbridge::FactProjector;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{
    AckAdmissionAction, AckAdmissionState, AckOutcome, AckReceipt, AckTransitionCommand,
    AdmittedAckFacts, PgStore, ReadAckOutcome, TenantScope,
};
use billium_wire::{Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, verify_json};
use ed25519_dalek::{SigningKey, VerifyingKey};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{collections::HashMap, error::Error, sync::Arc, time::Duration};
use tower::ServiceExt;

#[path = "signed_request.rs"]
pub(super) mod signed_request;

pub(super) type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

pub(super) const SCOPE: (&str, &str, &str, &str) = (
    super::support::TENANT,
    "inst_axioma_cloud_ru1",
    "seller_axioma_ooo",
    "test",
);

pub(super) fn signer_for(kid: &str, seed: u8) -> (Ed25519Signer, VerifyingKey) {
    let key = SigningKey::from_bytes(&[seed; 32]);
    let vk = key.verifying_key();
    (Ed25519Signer::new(kid.into(), key), vk)
}

#[allow(dead_code)]
pub(super) fn ack_v1(sub: &str, seq: &str) -> Value {
    let (t, i, s, e) = SCOPE;
    json!({"schema":"billium.accounting.ack.v1","tenantRef":t,"installationRef":i,"sellerRef":s,"environment":e,"subscriberRef":sub,"ackedCursorSeq":seq})
}

pub(super) fn ack_v2(
    sub: &str,
    owner: &str,
    generation: Value,
    attempt: &str,
    seq: Value,
) -> Value {
    let (t, i, s, e) = SCOPE;
    json!({"schema":"billium.accounting.ack.v2","tenantRef":t,"installationRef":i,"sellerRef":s,"environment":e,"subscriberRef":sub,"ownerRef":owner,"generation":generation,"attemptRef":attempt,"ackedCursorSeq":seq})
}

pub(super) fn router_for(
    store: &PgStore,
    scope: &TenantScope,
    sub: &str,
    keys: &HashMap<String, VerifyingKey>,
    srv: Ed25519Signer,
    bindings: Vec<(String, String)>,
) -> Result<Router> {
    let svc = AccountingSubscriber::new(
        store.clone(),
        scope.clone(),
        sub.into(),
        Ed25519Verifier::new(keys.clone()),
        srv,
    )?
    .with_owner_keys(bindings)?;
    Ok(accounting_router(Arc::new(svc)))
}

pub(super) async fn post_ack(
    app: &Router,
    path: &str,
    body: &Value,
    client: &Ed25519Signer,
    verify: &Ed25519Verifier,
    key: Option<&str>,
) -> Result<(u16, Value)> {
    let raw = body.to_string();
    let hdrs = signed_request::headers(client, SCOPE, "POST", path, raw.as_bytes(), key)?;
    let mut req = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(raw))?;
    req.headers_mut().extend(hdrs);
    let resp = app.clone().oneshot(req).await?;
    let status = resp.status().as_u16();
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let sig = resp.headers()[WIRE_SIGNATURE_HEADER].to_str()?.to_owned();
    let bytes = to_bytes(resp.into_body(), 16384).await?;
    Ok((status, verify_json(verify, &sig, &bytes)?.1.decode()?))
}

pub(super) async fn seed_fact(
    store: &PgStore,
    scope: &TenantScope,
    cursor: u64,
    effect: &str,
) -> Result {
    let examples: Vec<Value> = serde_json::from_slice(include_bytes!(
        "../../../../contracts/finbridge/fact_v1_examples.json"
    ))?;
    let mut draft = examples
        .into_iter()
        .find(|f| f["factType"] == "payment.captured")
        .ok_or("missing payment.captured fixture")?;
    for field in ["schema", "sourceFactRef", "digest"] {
        draft.as_object_mut().ok_or("not object")?.remove(field);
    }
    let (_, installation, seller, environment) = scope.parts();
    draft["installationRef"] = json!(installation);
    draft["sellerRef"] = json!(seller);
    draft["environment"] = json!(environment);
    draft["cursorSeq"] = json!(cursor.to_string());
    draft["aggregateRef"] = json!(format!("pay_effect_{cursor}_{effect}"));
    draft["revision"] = json!(1);
    let fact = FactProjector::new()?.project(&serde_json::to_vec(&draft)?)?;
    let (cmd_id, fct_id, evt_id) = (
        PrefixedUlid::from_parts("cmd", 0, 0, cursor)?,
        PrefixedUlid::from_parts("fct", 0, 0, cursor)?,
        PrefixedUlid::from_parts("evt", 0, 0, cursor)?,
    );
    let mut tx = store.begin_write(scope).await?;
    sqlx::query("INSERT INTO billium_idempotency_receipt (id,command_kind,command_key,digest) VALUES ($1,'payment.captured',$2,$3)")
        .bind(cmd_id.as_str()).bind(format!("seed-{cursor}-{effect}")).bind(fact.digest()).execute(tx.conn()).await?;
    sqlx::query("INSERT INTO billium_accounting_fact (id,receipt_id,event_id,cursor_seq,fact_type,aggregate_ref,source_fact_ref,digest,economic_sha256,envelope) VALUES ($1,$2,$3,$4,'payment.captured',$5,$6,$7,$8,$9)")
        .bind(fct_id.as_str()).bind(cmd_id.as_str()).bind(evt_id.as_str()).bind(i64::try_from(cursor)?)
        .bind(draft["aggregateRef"].as_str()).bind(fact.source_fact_ref()).bind(fact.digest())
        .bind(fact.economic_content_sha256()).bind(fact.canonical_bytes()).execute(tx.conn()).await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn transition(
    store: &PgStore,
    scope: &TenantScope,
    subscriber: &str,
    op_ref: &str,
    action: AckAdmissionAction,
    expected_generation: i64,
    owner_ref: Option<&str>,
) -> std::result::Result<(), ProblemCode> {
    store
        .dispatch(
            scope,
            op_ref,
            AckTransitionCommand {
                subscriber: subscriber.to_owned(),
                action,
                expected_generation,
                owner_ref: owner_ref.map(str::to_owned),
            },
        )
        .await
        .map(|_| ())
        .map_err(|p| p.code())
}

pub(super) async fn admitted_ack(
    store: &PgStore,
    scope: &TenantScope,
    subscriber: &str,
    attempt_ref: &str,
    owner_ref: &str,
    generation: i64,
    through: i64,
) -> std::result::Result<AckReceipt, ProblemCode> {
    let through = DecimalId::new(through).map_err(|_| ProblemCode::ValidationInvalid)?;
    store
        .dispatch(
            scope,
            attempt_ref,
            AdmittedAckFacts {
                subscriber: subscriber.to_owned(),
                owner_ref: owner_ref.to_owned(),
                generation,
                through,
            },
        )
        .await
        .map_err(|p| p.code())
}

pub(super) async fn reach_active_generation(
    store: &PgStore,
    scope: &TenantScope,
    sub: &str,
    owner: &str,
    target: i64,
) -> Result {
    transition(
        store,
        scope,
        sub,
        &format!("{sub}-open"),
        AckAdmissionAction::OpenClosed,
        0,
        None,
    )
    .await?;
    for g in 0..target {
        transition(
            store,
            scope,
            sub,
            &format!("{sub}-a{}", g + 1),
            AckAdmissionAction::Assign,
            g,
            Some(owner),
        )
        .await?;
        if g + 1 < target {
            transition(
                store,
                scope,
                sub,
                &format!("{sub}-f{}", g + 1),
                AckAdmissionAction::Freeze,
                g + 1,
                None,
            )
            .await?;
        }
    }
    Ok(())
}

#[allow(dead_code)]
pub(super) async fn outcome(
    store: &PgStore,
    scope: &TenantScope,
    sub: &str,
    att: &str,
) -> Result<AckOutcome> {
    let q = ReadAckOutcome {
        subscriber: sub.into(),
        attempt_ref: att.into(),
    };
    Ok(store.execute(scope, q).await.map_err(|p| p.title)?)
}

#[allow(dead_code)]
pub(super) async fn receipt_count(store: &PgStore, scope: &TenantScope, sub: &str) -> Result<i64> {
    let mut tx = store.begin_read(scope).await?;
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM billium_accounting_ack_receipt WHERE subscriber = $1",
    )
    .bind(sub)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(n)
}

pub(super) async fn wait_blocked(admin: &mut PgConnection, blocker: i32, waiter: i32) -> Result {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let blocked: bool = sqlx::query_scalar("SELECT $1 = ANY(pg_blocking_pids($2))")
                .bind(blocker)
                .bind(waiter)
                .fetch_one(&mut *admin)
                .await?;
            if blocked {
                return Ok::<_, Box<dyn Error>>(());
            }
            tokio::task::yield_now().await;
        }
    })
    .await??;
    Ok(())
}

#[allow(dead_code)]
pub(super) fn assert_frozen(o: &AckOutcome, expected_gen: i64) {
    assert_eq!(
        o.admission.as_ref().map(|a| (a.state, a.generation)),
        Some((AckAdmissionState::Frozen, expected_gen))
    );
}
