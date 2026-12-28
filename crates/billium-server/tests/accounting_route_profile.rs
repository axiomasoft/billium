//! Integration regression test for route profile retirement, single-call blocking,
//! generation preservation across `seller_routes_only` switches, historical receipt
//! reads, rollback equivalence, and binary configuration checks on real PostgreSQL 19.
use billium_core::DecimalId;
use billium_ports::CommandBus;
use billium_server::{
    InstallationKey, LegacyRoute, LegacyRouteMonitor, ObservationWindow, RetirementBlockReason,
    RetirementDecision,
};
use billium_store_pg::{AckAdmissionAction, AdmittedAckFacts, TenantScope};
use billium_testkit::TestPg19;
use billium_wire::Ed25519Verifier;
use ed25519_dalek::SigningKey;
use reqwest::header::{CACHE_CONTROL, LOCATION};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

#[path = "../../billium-store-pg/tests/support/active_session.rs"]
mod active_session;
#[path = "accounting_route_profile/helpers.rs"]
mod helpers;
mod http_server;
#[path = "../../billium-api/tests/support/signed_request.rs"]
mod signed_request;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

use helpers::{
    TestResult, check_config, seed_fact_and_balance, signed_get, signed_post, signer_pair,
    spawn_export, transition, utc_offset,
};

const SUBSCRIBER: &str = "books";
const INST_MAIN: &str = "inst-main";
const INST_RARE: &str = "inst-rare";
const SELLER: &str = "seller-a";
const ENV: &str = "test";

#[tokio::test]
async fn route_profile_blocks_on_single_legacy_call_and_preserves_generation_and_receipts()
-> TestResult {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let scope = TenantScope::new(support::TENANT, INST_MAIN, SELLER, ENV)?;
    let main_key = InstallationKey::from_scope(&scope);
    let rare_key = InstallationKey {
        tenant: support::TENANT.into(),
        installation: INST_RARE.into(),
        seller: SELLER.into(),
        environment: ENV.into(),
    };
    active_session::install_active_session(pg, &store, &scope).await?;
    seed_fact_and_balance(&store, &scope, 40, 0, 0).await?;
    seed_fact_and_balance(&store, &scope, 41, 100_000, 100_000).await?;
    seed_fact_and_balance(&store, &scope, 42, -25_000, 75_000).await?;

    // Advance admission: open(0) -> old(1..7) -> freeze(7) -> new(8), commit a41 and a42.
    let open = AckAdmissionAction::OpenClosed;
    transition(&store, &scope, "open-0", open, 0, None).await?;
    for g in 0..7 {
        let (a_op, f_op) = (format!("old-a{}", g + 1), format!("old-f{}", g + 1));
        transition(
            &store,
            &scope,
            &a_op,
            AckAdmissionAction::Assign,
            g,
            Some("old"),
        )
        .await?;
        transition(
            &store,
            &scope,
            &f_op,
            AckAdmissionAction::Freeze,
            g + 1,
            None,
        )
        .await?;
    }
    let assign = AckAdmissionAction::Assign;
    transition(&store, &scope, "new-a8", assign, 7, Some("new")).await?;
    for (attempt, seq) in [("a41", 41), ("a42", 42)] {
        let cmd = AdmittedAckFacts {
            subscriber: SUBSCRIBER.into(),
            owner_ref: "new".into(),
            generation: 8,
            through: DecimalId::new(seq)?,
        };
        store
            .dispatch(&scope, attempt, cmd)
            .await
            .map_err(|p| p.title)?;
    }

    let (old_signer, old_vk) = signer_pair("old-kid", 31);
    let (new_signer, new_vk) = signer_pair("new-kid", 41);
    let server_key = SigningKey::from_bytes(&[51; 32]);
    let srv_vk = server_key.verifying_key();
    let server_verify = Ed25519Verifier::new(HashMap::from([("server".into(), srv_vk)]));
    let keys = HashMap::from([("old-kid".into(), old_vk), ("new-kid".into(), new_vk)]);
    let owner_keys = BTreeMap::from([
        ("old-kid".into(), "old".into()),
        ("new-kid".into(), "new".into()),
    ]);
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()?;

    // Phase 1a: Dedicated monitor proves one single call from rare installation blocks retirement.
    let window_rare = ObservationWindow::new(utc_offset(-60)?, utc_offset(60)?)?;
    let monitor_rare = LegacyRouteMonitor::new(window_rare);
    monitor_rare.confirm_updated(main_key.clone());
    monitor_rare.register_installation(rare_key.clone());
    monitor_rare.record_call(&rare_key, LegacyRoute::Facts, utc_offset(0)?)?;
    assert_eq!(monitor_rare.total_calls(), 1);
    assert!(matches!(
        monitor_rare.evaluate_retirement(utc_offset(61)?)?,
        RetirementDecision::Blocked {
            seller_routes_only: false,
            reason: RetirementBlockReason::LegacyRouteObserved,
            ref blocking,
            ..
        } if blocking.len() == 1
            && blocking[0].installation == rare_key
            && blocking[0].route_counts == ["1", "0", "0"]
    ));

    // Phase 1b: Compatibility profile equivalence and admission gate enforcement.
    let monitor_compat = LegacyRouteMonitor::open();
    let (compat_task, compat_origin) = spawn_export(
        &store,
        &scope,
        &keys,
        &owner_keys,
        &server_key,
        false,
        monitor_compat.clone(),
    )
    .await?;
    let legacy_facts = "/api/v1/aifina/facts?afterCursor=40&limit=10";
    let seller_facts = "/billium/v1/sellers/seller-a/accounting/facts?afterCursor=40&limit=10";
    let (st_l, body_l) = signed_get(
        &http,
        &compat_origin,
        legacy_facts,
        &new_signer,
        &server_verify,
    )
    .await?;
    let (st_s, body_s) = signed_get(
        &http,
        &compat_origin,
        seller_facts,
        &new_signer,
        &server_verify,
    )
    .await?;
    assert_eq!((st_l, st_s), (200, 200));
    assert_eq!(body_l, body_s);

    let legacy_bal = "/api/v1/aifina/reconciliation/account-62?atCursorSeq=42&currency=RUB";
    let seller_bal = "/billium/v1/sellers/seller-a/accounting/reconciliation/subledger-balance?atCursorSeq=42&currency=RUB";
    let (st_lb, bal_l) = signed_get(
        &http,
        &compat_origin,
        legacy_bal,
        &new_signer,
        &server_verify,
    )
    .await?;
    let (st_sb, bal_s) = signed_get(
        &http,
        &compat_origin,
        seller_bal,
        &new_signer,
        &server_verify,
    )
    .await?;
    assert_eq!((st_lb, st_sb), (200, 200));
    assert_eq!(bal_l, bal_s);
    assert_eq!(bal_s["unappliedCashMinor"], "75000");

    let ack_path = LegacyRoute::CursorAck.path();
    let unsigned = http
        .post(format!("{compat_origin}{ack_path}"))
        .send()
        .await?;
    assert_eq!(unsigned.status(), 401);
    let base = json!({
        "tenantRef": support::TENANT, "installationRef": INST_MAIN,
        "sellerRef": SELLER, "environment": ENV, "subscriberRef": SUBSCRIBER,
        "ackedCursorSeq": "42"
    });
    let mut ack_v1 = base.clone();
    ack_v1["schema"] = json!("billium.accounting.ack.v1");
    let mut stale_v2 = base.clone();
    stale_v2["schema"] = json!("billium.accounting.ack.v2");
    stale_v2["ownerRef"] = json!("old");
    stale_v2["generation"] = json!("7");
    stale_v2["attemptRef"] = json!("stale-old");
    let mut forged_v2 = base;
    forged_v2["schema"] = json!("billium.accounting.ack.v2");
    forged_v2["ownerRef"] = json!("new");
    forged_v2["generation"] = json!("8");
    forged_v2["attemptRef"] = json!("forged-new");
    for (label, body, signer) in [
        ("v1", &ack_v1, &new_signer),
        ("old-7", &stale_v2, &old_signer),
        ("forged-new", &forged_v2, &old_signer),
    ] {
        let (st, err) = signed_post(
            &http,
            &compat_origin,
            ack_path,
            body,
            signer,
            &server_verify,
            None,
        )
        .await?;
        assert_eq!(
            (st, err["code"].as_str()),
            (403, Some("billium.auth.denied")),
            "{label}"
        );
    }
    let replay_v2 = json!({
        "schema": "billium.accounting.ack.v2", "tenantRef": support::TENANT,
        "installationRef": INST_MAIN, "sellerRef": SELLER, "environment": ENV,
        "subscriberRef": SUBSCRIBER, "ownerRef": "new", "generation": "8",
        "attemptRef": "a42", "ackedCursorSeq": "42"
    });
    let (st_rep, rep) = signed_post(
        &http,
        &compat_origin,
        ack_path,
        &replay_v2,
        &new_signer,
        &server_verify,
        None,
    )
    .await?;
    assert_eq!(st_rep, 200);
    assert_eq!(
        (rep["generation"].as_str(), rep["acceptedSeq"].as_str()),
        (Some("8"), Some("42"))
    );
    assert!(monitor_compat.total_calls() >= 6);
    compat_task.abort();

    // Phase 2: All installations updated and zero calls on all 3 routes in agreed new interval.
    let window_clean = ObservationWindow::new(utc_offset(-10)?, utc_offset(1)?)?;
    let monitor_clean = LegacyRouteMonitor::new(window_clean);
    monitor_clean.confirm_updated(main_key);
    monitor_clean.confirm_updated(rare_key);
    assert!(matches!(
        monitor_clean.evaluate_retirement(utc_offset(2)?)?,
        RetirementDecision::Allowed {
            seller_routes_only: true,
            installations_checked: 2,
            routes_checked: 3,
            ..
        }
    ));

    // Phase 3: Switch to seller_routes_only = true; legacy paths return 404 (no redirect),
    // hits are still recorded, generation stays 8, and historical receipts remain readable.
    let monitor_post = LegacyRouteMonitor::open();
    let (seller_task, seller_origin) = spawn_export(
        &store,
        &scope,
        &keys,
        &owner_keys,
        &server_key,
        true,
        monitor_post.clone(),
    )
    .await?;
    for route in LegacyRoute::ALL {
        let req = match route.method() {
            "GET" => http.get(format!("{seller_origin}{}", route.path())),
            _ => http.post(format!("{seller_origin}{}", route.path())),
        };
        let resp = req.send().await?;
        assert_eq!(resp.status(), 404, "{}", route.path());
        assert_eq!(
            resp.headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert!(resp.headers().get(LOCATION).is_none());
    }
    assert_eq!(monitor_post.total_calls(), 3);
    for (attempt, seq) in [("a41", "41"), ("a42", "42")] {
        let target = format!(
            "/billium/v1/sellers/{SELLER}/accounting/cursors/ack/outcome?attemptRef={attempt}"
        );
        let (st, out) =
            signed_get(&http, &seller_origin, &target, &new_signer, &server_verify).await?;
        assert_eq!(st, 200);
        assert_eq!(out["found"], true);
        assert_eq!(out["outcome"]["ownerRef"], "new");
        assert_eq!(out["outcome"]["generation"], "8");
        assert_eq!(out["outcome"]["requestedSeq"], seq);
        assert_eq!(out["outcome"]["acceptedSeq"], seq);
        assert_eq!(out["currentThroughSeq"], "42");
        assert_eq!(out["admission"]["state"], "active");
        assert_eq!(out["admission"]["generation"], "8");
    }
    seller_task.abort();

    // Phase 4: Rollback to seller_routes_only = false preserves generation 8 & receipts.
    let (rb_task, rb_origin) = spawn_export(
        &store,
        &scope,
        &keys,
        &owner_keys,
        &server_key,
        false,
        LegacyRouteMonitor::open(),
    )
    .await?;
    let (st_rb_bal, rb_bal) =
        signed_get(&http, &rb_origin, legacy_bal, &new_signer, &server_verify).await?;
    assert_eq!(
        (st_rb_bal, rb_bal["unappliedCashMinor"].as_str()),
        (200, Some("75000"))
    );
    let (st_rb_old, _) = signed_post(
        &http,
        &rb_origin,
        ack_path,
        &stale_v2,
        &old_signer,
        &server_verify,
        None,
    )
    .await?;
    assert_eq!(st_rb_old, 403);
    let out_target =
        format!("/billium/v1/sellers/{SELLER}/accounting/cursors/ack/outcome?attemptRef=a41");
    let (st_rb_out, rb_out) =
        signed_get(&http, &rb_origin, &out_target, &new_signer, &server_verify).await?;
    assert_eq!(
        (st_rb_out, rb_out["admission"]["generation"].as_str()),
        (200, Some("8"))
    );
    rb_task.abort();

    // Phase 5: Binary --check-config and live subprocess profile flag parity.
    let mut cfg = json!({
        "listen": "127.0.0.1:0", "profile": "ledger-only", "schema": "billing_test",
        "tenant": support::TENANT, "installation": INST_MAIN, "seller": SELLER,
        "environment": ENV, "client_kid": "new-kid",
        "client_key": hex::encode(new_vk.as_bytes()), "server_kid": "server",
        "source": "embedded-commerz", "lineage": "L1", "partition": "part-1",
        "owner_session_ref": "owner-1", "deployment_generation": 1,
        "attachment_generation": 1, "authority_epoch": 1, "epoch": 1,
        "certificate": "certificate:1", "expires_at": "2099-12-01T00:00:00Z",
        "accounting_subscriber": {
            "subscriber": SUBSCRIBER, "kid": "new-kid",
            "public_key": hex::encode(new_vk.as_bytes())
        }
    });
    assert!(check_config(&cfg)?.status.success());
    cfg["accounting_subscriber"]["seller_routes_only"] = json!(true);
    cfg["accounting_subscriber"]["owner_keys"] = json!({"new-kid": "new"});
    assert!(check_config(&cfg)?.status.success());
    let mut bad = cfg.clone();
    bad["accounting_subscriber"]["owner_keys"] = json!({"bad;kid": "new"});
    assert!(!check_config(&bad)?.status.success());
    let mut unconfigured_owner = cfg.clone();
    unconfigured_owner["accounting_subscriber"]["owner_keys"] = json!({"old-kid": "old"});
    assert!(!check_config(&unconfigured_owner)?.status.success());
    let mut bad_pubkey = cfg.clone();
    bad_pubkey["accounting_subscriber"]["public_key"] = json!("not-hex");
    assert!(!check_config(&bad_pubkey)?.status.success());
    let mut multi_key = cfg.clone();
    multi_key["accounting_subscriber"]["additional_keys"] =
        json!({"old-kid": hex::encode(old_vk.as_bytes())});
    multi_key["accounting_subscriber"]["owner_keys"] = json!({"new-kid": "new", "old-kid": "old"});
    assert!(check_config(&multi_key)?.status.success());
    let mut unknown = cfg.clone();
    unknown["accounting_subscriber"]["legacy_alias"] = json!(true);
    assert!(!check_config(&unknown)?.status.success());

    let (_srv_only, base_only) = http_server::start(pg, &cfg, &server_key)?;
    let r404 = http
        .get(format!("{base_only}/api/v1/aifina/facts"))
        .send()
        .await?;
    assert_eq!(r404.status(), 404);
    let r401 = http
        .get(format!(
            "{base_only}/billium/v1/sellers/{SELLER}/accounting/facts"
        ))
        .send()
        .await?;
    assert_eq!(r401.status(), 401);

    cfg["accounting_subscriber"]["seller_routes_only"] = json!(false);
    let (_srv_compat, base_compat) = http_server::start(pg, &cfg, &server_key)?;
    let resp = http
        .get(format!("{base_compat}/api/v1/aifina/facts"))
        .send()
        .await?;
    assert_eq!(resp.status(), 401);
    assert_eq!(
        resp.headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert!(resp.headers().get(LOCATION).is_none());
    Ok(())
}
