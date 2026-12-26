//! PG19 HTTP tests for owner- and generation-bound ACK v2, strict v1 rejection,
//! J27 stale-owner denial across all surfaces, J28 both lock orders over HTTP,
//! and rollback recovery at generation 9.
use axum::{body::Body, http::Request};
use billium_api::AccountingSubscriber;
use billium_core::{DecimalId, ProblemCode};
use billium_finbridge::AckFacts;
use billium_ports::CommandBus;
use billium_store_pg::{AckAdmissionAction, PgStore, TenantScope};
use billium_testkit::TestPg19;
use billium_wire::{Ed25519Signer, Ed25519Verifier};
use ed25519_dalek::VerifyingKey;
use serde_json::json;
use sqlx::{Connection, PgConnection};
use std::collections::HashMap;
use tower::ServiceExt;

#[path = "support/accounting_ack_http.rs"]
mod h;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

use h::{
    Result, SCOPE, ack_v1, ack_v2, admitted_ack, assert_frozen, outcome, post_ack,
    reach_active_generation, receipt_count, router_for, seed_fact, signer_for, transition,
    wait_blocked,
};

async fn verify_j28_http(
    pg: &TestPg19,
    (store_a, store_b): (&PgStore, &PgStore),
    scope: &TenantScope,
    path: &str,
    old_c: &Ed25519Signer,
    keys: &HashMap<String, VerifyingKey>,
    verify: &Ed25519Verifier,
) -> Result {
    let mut admin = PgConnection::connect(&pg.admin_url()).await?;
    let bind = || vec![("old-key".into(), "old".into())];
    // Order 1: HTTP v2 ACK 41 commits before freeze(7) -> A=41 while C=40, receipt found.
    let app1 = router_for(
        store_b,
        scope,
        "j28-h1",
        keys,
        signer_for("srv", 14).0,
        bind(),
    )?;
    reach_active_generation(store_a, scope, "j28-h1", "old", 7).await?;
    admitted_ack(store_a, scope, "j28-h1", "h1-40", "old", 7, 40).await?;
    let b1 = ack_v2("j28-h1", "old", json!("7"), "h1-41", json!("41"));
    let (s, r) = post_ack(&app1, path, &b1, old_c, verify, Some("h1-41")).await?;
    assert_eq!(
        (s, r["requestedSeq"].as_str(), r["acceptedSeq"].as_str()),
        (200, Some("41"), Some("41"))
    );
    transition(
        store_a,
        scope,
        "j28-h1",
        "h1-frz",
        AckAdmissionAction::Freeze,
        7,
        None,
    )
    .await?;
    let o1 = outcome(store_a, scope, "j28-h1", "h1-41").await?;
    assert_eq!(o1.current_through_seq, Some(41));
    assert_eq!(
        o1.receipt
            .as_ref()
            .map(|x| (x.requested_seq, x.accepted_seq, x.generation)),
        Some((41, 41, 7))
    );
    assert_frozen(&o1, 7);

    // Order 2: freeze(7) holds FOR UPDATE lock ahead of HTTP v2 ACK 41 -> A=40, 403 AuthDenied.
    let app2 = router_for(
        store_b,
        scope,
        "j28-h2",
        keys,
        signer_for("srv", 14).0,
        bind(),
    )?;
    reach_active_generation(store_a, scope, "j28-h2", "old", 7).await?;
    admitted_ack(store_a, scope, "j28-h2", "h2-40", "old", 7, 40).await?;
    let mut frz_tx = store_a.begin_write(scope).await?;
    let frz_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(frz_tx.conn())
        .await?;
    sqlx::query("UPDATE billium_accounting_ack_admission SET state='frozen',owner_ref=NULL,previous_owner_ref='old',last_operation_ref='h2-frz' WHERE subscriber='j28-h2'")
        .execute(frz_tx.conn())
        .await?;
    let mut probe = store_b.begin_read(scope).await?;
    let ack_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(probe.conn())
        .await?;
    probe.commit().await?;
    let b2 = ack_v2("j28-h2", "old", json!("7"), "h2-41", json!("41"));
    let ack_fut = post_ack(&app2, path, &b2, old_c, verify, Some("h2-41"));
    let rel_fut = async {
        wait_blocked(&mut admin, frz_pid, ack_pid).await?;
        frz_tx.commit().await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (ack_res, rel_res) = tokio::join!(ack_fut, rel_fut);
    rel_res?;
    let (s, err) = ack_res?;
    assert_eq!(
        (s, err["code"].as_str()),
        (403, Some("billium.auth.denied"))
    );
    let o2 = outcome(store_a, scope, "j28-h2", "h2-41").await?;
    assert_eq!(
        (o2.receipt.as_ref(), o2.current_through_seq),
        (None, Some(40))
    );
    assert_frozen(&o2, 7);
    Ok(())
}

#[tokio::test]
async fn ack_admission_binds_http_and_rejects_stale_and_untyped_requests() -> Result {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store_a) = fixture.connect().await?;
    let (_, store_b) = fixture.connect().await?;
    let (tenant, inst, seller, env) = SCOPE;
    let scope = TenantScope::new(tenant, inst, seller, env)?;
    for c in [40, 41, 42, 43] {
        seed_fact(&store_a, &scope, c, "http").await?;
    }
    let (old_c, old_vk) = signer_for("old-key", 11);
    let (new_c, new_vk) = signer_for("new-key", 12);
    let (unb_c, unb_vk) = signer_for("unbound-key", 13);
    let (srv, srv_vk) = signer_for("srv", 14);
    let verify = Ed25519Verifier::new(HashMap::from([("srv".into(), srv_vk)]));
    let keys = HashMap::from([
        ("old-key".into(), old_vk),
        ("new-key".into(), new_vk),
        ("unbound-key".into(), unb_vk),
    ]);
    let bindings = vec![
        ("old-key".into(), "old".into()),
        ("new-key".into(), "new".into()),
    ];
    let app = router_for(&store_a, &scope, "books", &keys, srv, bindings)?;
    let unb_app = router_for(
        &store_a,
        &scope,
        "books",
        &keys,
        signer_for("srv", 14).0,
        vec![],
    )?;
    let leg_app = router_for(
        &store_a,
        &scope,
        "legacy",
        &keys,
        signer_for("srv", 14).0,
        vec![],
    )?;
    let path = format!("/billium/v1/sellers/{seller}/accounting/cursors/ack");

    // 1. Pre-admission: v1 rejects extra fields, legacy v1 works, v2 fails without admission.
    for extra in ["generation", "ownerRef", "attemptRef", "extra"] {
        let mut ext = ack_v1("books", "40");
        ext[extra] = json!("1");
        let (s, b) = post_ack(&app, &path, &ext, &old_c, &verify, None).await?;
        assert_eq!(
            (s, b["code"].as_str()),
            (400, Some("billium.validation.invalid")),
            "{extra}"
        );
    }
    let (s, lr) = post_ack(
        &leg_app,
        &path,
        &ack_v1("legacy", "40"),
        &old_c,
        &verify,
        None,
    )
    .await?;
    assert_eq!((s, lr["ackedCursorSeq"].as_str()), (200, Some("40")));
    let v2_pre = ack_v2("books", "old", json!("1"), "pre-adm", json!("40"));
    let (s, b) = post_ack(&app, &path, &v2_pre, &old_c, &verify, None).await?;
    assert_eq!((s, b["code"].as_str()), (403, Some("billium.auth.denied")));
    let conflict = AccountingSubscriber::new(
        store_a.clone(),
        scope.clone(),
        "books".into(),
        Ed25519Verifier::new(keys.clone()),
        signer_for("srv", 14).0,
    )?
    .with_owner_keys(vec![
        ("old-key".into(), "old".into()),
        ("old-key".into(), "other".into()),
    ]);
    assert!(conflict.is_err());

    // 2. Enable admission at gen 7 ("old"). v1 is denied; v2 validates shape & kid->owner binding.
    reach_active_generation(&store_a, &scope, "books", "old", 7).await?;
    let (s, b) = post_ack(&app, &path, &ack_v1("books", "40"), &old_c, &verify, None).await?;
    assert_eq!((s, b["code"].as_str()), (403, Some("billium.auth.denied")));
    for (g, q) in [
        (json!("0"), json!("40")),
        (json!("-1"), json!("40")),
        (json!("07"), json!("40")),
        (json!(7), json!("40")),
        (json!("7"), json!(40)),
        (json!("7"), json!("0")),
        (json!("7"), json!("999")),
    ] {
        let body = ack_v2("books", "old", g, "bad-shape", q);
        let (s, b) = post_ack(&app, &path, &body, &old_c, &verify, None).await?;
        assert_eq!(
            (s, b["code"].as_str()),
            (400, Some("billium.validation.invalid"))
        );
    }
    let mut v2_extra = ack_v2("books", "old", json!("7"), "ext-v2", json!("40"));
    v2_extra["unexpected"] = json!(true);
    assert_eq!(
        post_ack(&app, &path, &v2_extra, &old_c, &verify, None)
            .await?
            .0,
        400
    );
    let hdr_bad = ack_v2("books", "old", json!("7"), "hdr-bad", json!("40"));
    assert_eq!(
        post_ack(&app, &path, &hdr_bad, &old_c, &verify, Some("other"))
            .await?
            .0,
        400
    );
    let spoof = ack_v2("books", "old", json!("7"), "spoof", json!("40"));
    assert_eq!(
        post_ack(&app, &path, &spoof, &new_c, &verify, None)
            .await?
            .0,
        403
    );
    assert_eq!(
        post_ack(&app, &path, &spoof, &unb_c, &verify, None)
            .await?
            .0,
        403
    );
    assert_eq!(
        post_ack(&unb_app, &path, &spoof, &old_c, &verify, None)
            .await?
            .0,
        403
    );

    // 3. Commit 41, idempotent replay, conflict, and lower-seq receipt distinction.
    let a41 = ack_v2("books", "old", json!("7"), "a41", json!("41"));
    let (s, r1) = post_ack(&app, &path, &a41, &old_c, &verify, Some("a41")).await?;
    assert_eq!(
        (
            s,
            r1["schema"].as_str(),
            r1["ownerRef"].as_str(),
            r1["generation"].as_str(),
            r1["requestedSeq"].as_str(),
            r1["acceptedSeq"].as_str()
        ),
        (
            200,
            Some("billium.accounting.ack_receipt.v2"),
            Some("old"),
            Some("7"),
            Some("41"),
            Some("41")
        )
    );
    assert_eq!(
        post_ack(&app, &path, &a41, &old_c, &verify, Some("a41")).await?,
        (200, r1)
    );
    assert_eq!(receipt_count(&store_a, &scope, "books").await?, 1);
    let clash = ack_v2("books", "old", json!("7"), "a41", json!("40"));
    let (s, b) = post_ack(&app, &path, &clash, &old_c, &verify, Some("a41")).await?;
    assert_eq!(
        (s, b["code"].as_str()),
        (409, Some("billium.idempotency.conflict"))
    );
    let late = ack_v2("books", "old", json!("7"), "a40-late", json!("40"));
    let (s, rl) = post_ack(&app, &path, &late, &old_c, &verify, Some("a40-late")).await?;
    assert_eq!(
        (s, rl["requestedSeq"].as_str(), rl["acceptedSeq"].as_str()),
        (200, Some("40"), Some("41"))
    );

    // 4. J27 after handover (freeze 7, assign 8 to "new") and PG19 restart.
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
    pg.restart()?;
    for (case, body, signer) in [
        ("saved-41", a41, &old_c),
        (
            "old-42",
            ack_v2("books", "old", json!("7"), "old-42", json!("42")),
            &old_c,
        ),
        (
            "forge-g8",
            ack_v2("books", "old", json!("8"), "forge-42", json!("42")),
            &old_c,
        ),
        (
            "forge-own",
            ack_v2("books", "new", json!("8"), "forge-own", json!("42")),
            &old_c,
        ),
        ("v1-41", ack_v1("books", "41"), &old_c),
        ("v1-42", ack_v1("books", "42"), &new_c),
    ] {
        let (s, err) = post_ack(&app, &path, &body, signer, &verify, None).await?;
        assert_eq!(
            (s, err["code"].as_str()),
            (403, Some("billium.auth.denied")),
            "{case}"
        );
    }
    let retired = Request::builder()
        .method("POST")
        .uri("/api/v1/aifina/cursors/ack")
        .body(Body::empty())?;
    assert_eq!(app.clone().oneshot(retired).await?.status(), 404);
    let leg_err = store_a
        .dispatch(
            &scope,
            "42",
            AckFacts {
                subscriber: "books".into(),
                through: DecimalId::new(42)?,
            },
        )
        .await
        .err()
        .map(|p| p.code());
    assert_eq!(leg_err, Some(ProblemCode::AuthDenied));
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "direct-42", "old", 7, 42).await,
        Err(ProblemCode::AuthDenied)
    );
    let j27 = outcome(&store_a, &scope, "books", "old-42").await?;
    assert_eq!((j27.receipt, j27.current_through_seq), (None, Some(41)));
    assert!(
        outcome(&store_a, &scope, "books", "a41")
            .await?
            .receipt
            .is_some()
    );

    // New owner advances to 42; rollback to old at gen 9 advances to 43 while preserving a41.
    let (s, r42) = post_ack(
        &app,
        &path,
        &ack_v2("books", "new", json!("8"), "a42", json!("42")),
        &new_c,
        &verify,
        Some("a42"),
    )
    .await?;
    assert_eq!((s, r42["acceptedSeq"].as_str()), (200, Some("42")));
    transition(
        &store_a,
        &scope,
        "books",
        "freeze-8",
        AckAdmissionAction::Freeze,
        8,
        None,
    )
    .await?;
    transition(
        &store_a,
        &scope,
        "books",
        "assign-9",
        AckAdmissionAction::Assign,
        8,
        Some("old"),
    )
    .await?;
    assert_eq!(
        post_ack(
            &app,
            &path,
            &ack_v2("books", "new", json!("8"), "g8-43", json!("43")),
            &new_c,
            &verify,
            None
        )
        .await?
        .0,
        403
    );
    let (s, r43) = post_ack(
        &app,
        &path,
        &ack_v2("books", "old", json!("9"), "g9-43", json!("43")),
        &old_c,
        &verify,
        Some("g9-43"),
    )
    .await?;
    assert_eq!(
        (s, r43["generation"].as_str(), r43["acceptedSeq"].as_str()),
        (200, Some("9"), Some("43"))
    );
    assert_eq!(
        outcome(&store_a, &scope, "books", "a41")
            .await?
            .current_through_seq,
        Some(43)
    );

    // 5. J28 both lock orders over real HTTP v2.
    verify_j28_http(
        pg,
        (&store_a, &store_b),
        &scope,
        &path,
        &old_c,
        &keys,
        &verify,
    )
    .await
}
