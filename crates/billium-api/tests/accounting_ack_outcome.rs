//! PG19 HTTP tests for `GET /billium/v1/sellers/{sellerRef}/accounting/cursors/ack/outcome`:
//! separates exact attempt receipt from current watermark `A`, proves repeated reads
//! never move `A`, verifies J27/J28 lost-response lookup, auth/scope/RLS isolation, and bounds.
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, header};
use billium_api::{AccountingSubscriber, accounting_router};
use billium_core::DecimalId;
use billium_finbridge::AckFacts;
use billium_ports::CommandBus;
use billium_store_pg::{AckAdmissionAction, PgStore, TenantScope};
use billium_testkit::TestPg19;
use billium_wire::{Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, verify_json};
use ed25519_dalek::VerifyingKey;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use std::{collections::HashMap, sync::Arc};
use tower::ServiceExt;

#[path = "support/accounting_ack_http.rs"]
mod h;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

use h::{
    Result, SCOPE, ack_v2, admitted_ack, post_ack, reach_active_generation, router_for, seed_fact,
    signed_request, signer_for, transition, wait_blocked,
};

async fn get_outcome(
    app: &Router,
    scope: (&str, &str, &str, &str),
    sub: &str,
    (target, signed_target): (&str, &str),
    client: &Ed25519Signer,
    verify: &Ed25519Verifier,
) -> Result<(u16, Value)> {
    let (tenant, inst, seller, env) = scope;
    let ctx = json!({"schema":"billium.accounting.request.v1","tenantRef":tenant,"installationRef":inst,"sellerRef":seller,"environment":env,"subscriberRef":sub,"method":"GET","target":signed_target});
    let hdrs = signed_request::headers(
        client,
        scope,
        "GET",
        target,
        ctx.to_string().as_bytes(),
        None,
    )?;
    let mut req = Request::builder()
        .method("GET")
        .uri(target)
        .body(Body::empty())?;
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

async fn watermark(store: &PgStore, scope: &TenantScope, sub: &str) -> Result<Option<i64>> {
    let mut tx = store.begin_read(scope).await?;
    let seq: Option<i64> =
        sqlx::query_scalar("SELECT through_seq FROM billium_accounting_ack WHERE subscriber = $1")
            .bind(sub)
            .fetch_optional(tx.conn())
            .await?;
    tx.commit().await?;
    Ok(seq)
}

async fn verify_j28_outcome_http(
    pg: &TestPg19,
    (store_a, store_b): (&PgStore, &PgStore),
    scope: &TenantScope,
    keys: &HashMap<String, VerifyingKey>,
    old_c: &Ed25519Signer,
    verify: &Ed25519Verifier,
) -> Result {
    let ack_path = format!("/billium/v1/sellers/{}/accounting/cursors/ack", SCOPE.2);
    let out_base = format!("{ack_path}/outcome");
    let mut admin = PgConnection::connect(&pg.admin_url()).await?;
    let bind = || vec![("old-key".into(), "old".into())];

    // Order 1: ACK 41 commits before freeze(7), response lost -> outcome finds 41 at A=41.
    let app1 = router_for(
        store_b,
        scope,
        "j28-o1",
        keys,
        signer_for("srv", 24).0,
        bind(),
    )?;
    reach_active_generation(store_a, scope, "j28-o1", "old", 7).await?;
    admitted_ack(store_a, scope, "j28-o1", "o1-40", "old", 7, 40).await?;
    let b1 = ack_v2("j28-o1", "old", json!("7"), "o1-41", json!("41"));
    assert_eq!(
        post_ack(&app1, &ack_path, &b1, old_c, verify, Some("o1-41"))
            .await?
            .0,
        200
    );
    transition(
        store_a,
        scope,
        "j28-o1",
        "o1-frz",
        AckAdmissionAction::Freeze,
        7,
        None,
    )
    .await?;
    let q1 = format!("{out_base}?attemptRef=o1-41");
    let (s, o1) = get_outcome(&app1, SCOPE, "j28-o1", (&q1, &q1), old_c, verify).await?;
    assert_eq!(
        (
            s,
            o1["found"].as_bool(),
            o1["outcome"]["requestedSeq"].as_str(),
            o1["outcome"]["acceptedSeq"].as_str(),
            o1["currentThroughSeq"].as_str(),
            o1["admission"]["state"].as_str(),
            o1["admission"]["generation"].as_str(),
        ),
        (
            200,
            Some(true),
            Some("41"),
            Some("41"),
            Some("41"),
            Some("frozen"),
            Some("7")
        )
    );

    // Order 2: freeze(7) wins lock before HTTP ACK 41 -> outcome reports not found at A=40.
    let app2 = router_for(
        store_b,
        scope,
        "j28-o2",
        keys,
        signer_for("srv", 24).0,
        bind(),
    )?;
    reach_active_generation(store_a, scope, "j28-o2", "old", 7).await?;
    admitted_ack(store_a, scope, "j28-o2", "o2-40", "old", 7, 40).await?;
    let mut frz_tx = store_a.begin_write(scope).await?;
    let frz_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(frz_tx.conn())
        .await?;
    sqlx::query("UPDATE billium_accounting_ack_admission SET state='frozen',owner_ref=NULL,previous_owner_ref='old',last_operation_ref='o2-frz' WHERE subscriber='j28-o2'")
        .execute(frz_tx.conn()).await?;
    let mut probe = store_b.begin_read(scope).await?;
    let ack_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(probe.conn())
        .await?;
    probe.commit().await?;
    let b2 = ack_v2("j28-o2", "old", json!("7"), "o2-41", json!("41"));
    let ack_fut = post_ack(&app2, &ack_path, &b2, old_c, verify, Some("o2-41"));
    let rel_fut = async {
        wait_blocked(&mut admin, frz_pid, ack_pid).await?;
        frz_tx.commit().await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (ack_res, rel_res) = tokio::join!(ack_fut, rel_fut);
    rel_res?;
    assert_eq!(ack_res?.0, 403);
    let q2 = format!("{out_base}?attemptRef=o2-41");
    let (s, o2) = get_outcome(&app2, SCOPE, "j28-o2", (&q2, &q2), old_c, verify).await?;
    assert_eq!(
        (
            s,
            o2["found"].as_bool(),
            o2["outcome"].is_null(),
            o2["currentThroughSeq"].as_str(),
            o2["admission"]["state"].as_str()
        ),
        (200, Some(false), true, Some("40"), Some("frozen"))
    );
    Ok(())
}

#[tokio::test]
async fn ack_outcome_separates_receipt_from_watermark_and_never_advances() -> Result {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store_a) = fixture.connect().await?;
    let (_, store_b) = fixture.connect().await?;
    let (tenant, inst, seller, env) = SCOPE;
    let scope = TenantScope::new(tenant, inst, seller, env)?;
    let other_scope = TenantScope::new(tenant, inst, "seller_other_ooo", env)?;
    for c in [40, 41, 42] {
        seed_fact(&store_a, &scope, c, "out").await?;
    }
    let (old_c, old_vk) = signer_for("old-key", 21);
    let (new_c, new_vk) = signer_for("new-key", 22);
    let (srv, srv_vk) = signer_for("srv", 24);
    let verify = Ed25519Verifier::new(HashMap::from([("srv".into(), srv_vk)]));
    let keys = HashMap::from([("old-key".into(), old_vk), ("new-key".into(), new_vk)]);
    let binds = vec![
        ("old-key".into(), "old".into()),
        ("new-key".into(), "new".into()),
    ];
    let app = router_for(&store_a, &scope, "books", &keys, srv, binds)?;
    let empty_app = router_for(
        &store_a,
        &scope,
        "unreg",
        &keys,
        signer_for("srv", 24).0,
        vec![],
    )?;
    let leg_app = router_for(
        &store_a,
        &scope,
        "legacy",
        &keys,
        signer_for("srv", 24).0,
        vec![],
    )?;
    let other_sub = router_for(
        &store_a,
        &scope,
        "other-sub",
        &keys,
        signer_for("srv", 24).0,
        vec![],
    )?;
    let other_seller = accounting_router(Arc::new(AccountingSubscriber::new(
        store_a.clone(),
        other_scope,
        "books".into(),
        Ed25519Verifier::new(keys.clone()),
        signer_for("srv", 24).0,
    )?));
    let ack_path = format!("/billium/v1/sellers/{seller}/accounting/cursors/ack");
    let out_base = format!("{ack_path}/outcome");

    // 1. Empty subscriber and legacy pre-admission subscriber.
    let q_empty = format!("{out_base}?attemptRef=a1");
    let (s, e) = get_outcome(
        &empty_app,
        SCOPE,
        "unreg",
        (&q_empty, &q_empty),
        &old_c,
        &verify,
    )
    .await?;
    assert_eq!(
        (
            s,
            e["found"].as_bool(),
            e["outcome"].is_null(),
            e["currentThroughSeq"].is_null(),
            e["admission"].is_null()
        ),
        (200, Some(false), true, true, true)
    );
    let leg_cmd = AckFacts {
        subscriber: "legacy".into(),
        through: DecimalId::new(40)?,
    };
    store_a
        .dispatch(&scope, "40", leg_cmd)
        .await
        .map_err(|p| p.title)?;
    let (s, l) = get_outcome(
        &leg_app,
        SCOPE,
        "legacy",
        (&q_empty, &q_empty),
        &old_c,
        &verify,
    )
    .await?;
    assert_eq!(
        (
            s,
            l["found"].as_bool(),
            l["currentThroughSeq"].as_str(),
            l["admission"].is_null()
        ),
        (200, Some(false), Some("40"), true)
    );

    // 2. Commit a41 (41), late a40-late (40->41), hand over to gen 8 ("new"), reject old-42, commit a42 (42).
    reach_active_generation(&store_a, &scope, "books", "old", 7).await?;
    assert_eq!(
        post_ack(
            &app,
            &ack_path,
            &ack_v2("books", "old", json!("7"), "a41", json!("41")),
            &old_c,
            &verify,
            Some("a41")
        )
        .await?
        .0,
        200
    );
    assert_eq!(
        post_ack(
            &app,
            &ack_path,
            &ack_v2("books", "old", json!("7"), "a40-late", json!("40")),
            &old_c,
            &verify,
            Some("a40-late")
        )
        .await?
        .0,
        200
    );
    transition(
        &store_a,
        &scope,
        "books",
        "freeze-7",
        AckAdmissionAction::Freeze,
        7,
        None,
    )
    .await?;
    transition(
        &store_a,
        &scope,
        "books",
        "assign-8",
        AckAdmissionAction::Assign,
        7,
        Some("new"),
    )
    .await?;
    assert_eq!(
        post_ack(
            &app,
            &ack_path,
            &ack_v2("books", "old", json!("7"), "old-42", json!("42")),
            &old_c,
            &verify,
            None
        )
        .await?
        .0,
        403
    );
    assert_eq!(
        post_ack(
            &app,
            &ack_path,
            &ack_v2("books", "new", json!("8"), "a42", json!("42")),
            &new_c,
            &verify,
            Some("a42")
        )
        .await?
        .0,
        200
    );

    // 3. J27 after PG19 restart: reading a41 at A=42 returns 41 (NOT 42), repeated reads never move A.
    pg.restart()?;
    let q_a41 = format!("{out_base}?attemptRef=a41");
    let (s, first) = get_outcome(&app, SCOPE, "books", (&q_a41, &q_a41), &old_c, &verify).await?;
    let (s2, second) = get_outcome(&app, SCOPE, "books", (&q_a41, &q_a41), &new_c, &verify).await?;
    assert_eq!((s, s2, &first), (200, 200, &second));
    assert_eq!(first["schema"], "billium.accounting.ack_outcome.v1");
    assert_eq!(
        (
            first["found"].as_bool(),
            first["outcome"]["ownerRef"].as_str(),
            first["outcome"]["generation"].as_str(),
            first["outcome"]["requestedSeq"].as_str(),
            first["outcome"]["acceptedSeq"].as_str()
        ),
        (Some(true), Some("old"), Some("7"), Some("41"), Some("41"))
    );
    assert_eq!(
        (
            first["currentThroughSeq"].as_str(),
            first["admission"]["state"].as_str(),
            first["admission"]["generation"].as_str(),
            first["admission"]["ownerRef"].as_str()
        ),
        (Some("42"), Some("active"), Some("8"), Some("new"))
    );
    assert_eq!(watermark(&store_a, &scope, "books").await?, Some(42));
    let q_late = format!("{out_base}?attemptRef=a40-late");
    let (_, late) = get_outcome(&app, SCOPE, "books", (&q_late, &q_late), &new_c, &verify).await?;
    assert_eq!(
        (
            late["outcome"]["requestedSeq"].as_str(),
            late["outcome"]["acceptedSeq"].as_str(),
            late["currentThroughSeq"].as_str()
        ),
        (Some("40"), Some("41"), Some("42"))
    );
    let q_old42 = format!("{out_base}?attemptRef=old-42");
    let (s, miss) =
        get_outcome(&app, SCOPE, "books", (&q_old42, &q_old42), &old_c, &verify).await?;
    assert_eq!(
        (
            s,
            miss["found"].as_bool(),
            miss["outcome"].is_null(),
            miss["currentThroughSeq"].as_str()
        ),
        (200, Some(false), true, Some("42"))
    );

    // 4. Cross-subscriber & FORCE RLS cross-seller isolation, auth, and query bounds.
    let (s, os) = get_outcome(
        &other_sub,
        SCOPE,
        "other-sub",
        (&q_a41, &q_a41),
        &old_c,
        &verify,
    )
    .await?;
    assert_eq!(
        (s, os["found"].as_bool(), os["currentThroughSeq"].is_null()),
        (200, Some(false), true)
    );
    let other_sc = (tenant, inst, "seller_other_ooo", env);
    let q_rls =
        "/billium/v1/sellers/seller_other_ooo/accounting/cursors/ack/outcome?attemptRef=a41";
    let (s, rls) = get_outcome(
        &other_seller,
        other_sc,
        "books",
        (q_rls, q_rls),
        &old_c,
        &verify,
    )
    .await?;
    assert_eq!(
        (
            s,
            rls["found"].as_bool(),
            rls["currentThroughSeq"].is_null()
        ),
        (200, Some(false), true)
    );
    assert_eq!(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&q_a41)
                    .body(Body::empty())?
            )
            .await?
            .status(),
        401
    );
    assert_eq!(
        get_outcome(&app, SCOPE, "books", (&q_a41, &q_late), &old_c, &verify)
            .await?
            .0,
        401
    );
    assert_eq!(
        get_outcome(&app, SCOPE, "other-sub", (&q_a41, &q_a41), &old_c, &verify)
            .await?
            .0,
        401
    );
    assert_eq!(
        get_outcome(&app, SCOPE, "books", (q_rls, q_rls), &old_c, &verify)
            .await?
            .0,
        403
    );
    for bad in [
        out_base.clone(),
        format!("{out_base}?attemptRef="),
        format!("{out_base}?attemptRef=a41&extra=1"),
        format!("{out_base}?attemptRef={}", "a".repeat(201)),
    ] {
        let (s, err) = get_outcome(&app, SCOPE, "books", (&bad, &bad), &old_c, &verify).await?;
        assert_eq!(
            (s, err["code"].as_str()),
            (400, Some("billium.validation.invalid")),
            "{bad}"
        );
    }

    // 5. J28 both lock orders via HTTP outcome lookup.
    verify_j28_outcome_http(pg, (&store_a, &store_b), &scope, &keys, &old_c, &verify).await
}
