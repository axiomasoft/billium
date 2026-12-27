//! PG19 + signed HTTP integration checks for E47a (Z52/Z53/Z54):
//! strict callback matching against E46 attempts, duplicate event IDs,
//! field-level tamper quarantine with preserved history, capture vs authorization,
//! and authorized partial payment with explicit line allocation.

use std::sync::Arc;

use billium_core::{ProblemCode, UtcTimestamp};
use billium_execution::{ExecutionCommand, PaymentAction, RegisterMerchant};
use billium_ports::CommandBus;
use billium_store_pg::{ExecutionContext, PgExecution, TenantScope};
use billium_testkit::TestPg19;
use serde_json::json;

#[path = "../../billium-store-pg/tests/support/active_session.rs"]
mod active_session;
#[path = "support/confirmation_fixture.rs"]
mod cf;
#[path = "support/confirmation_scenarios.rs"]
mod cs_mod;
#[expect(dead_code, reason = "shared test helper module")]
#[path = "support/payment_fixture.rs"]
mod pf;
#[expect(dead_code, reason = "shared test helper module")]
#[path = "../../billium-store-pg/tests/support/receivables.rs"]
mod receivables;
#[path = "support/signed_request.rs"]
mod signed_request;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

use cf::{VerifyingProvider, archive_and_reduce, make_charge, now_plus, reserve_and_start};
use pf::{
    INST, NS, QualifiedHost, Res, SELLER_F, SELLER_P, accepted, id, kp, lease, make_router,
    merchant, post_exec, rub, seed_invoice,
};

#[tokio::test]
async fn z53_tamper_quarantine_duplicate_events_and_z54_partial_settlement() -> Res {
    let pg = TestPg19::shared()?;
    let fx = support::Fixture::install(pg).await?;
    let (_, store) = fx.connect().await?;
    let scope_p = TenantScope::new(support::TENANT, INST, SELLER_P, "test")?;
    let scope_f = TenantScope::new(support::TENANT, INST, SELLER_F, "test")?;
    active_session::install_active_session(pg, &store, &scope_p).await?;
    let mut setup = store.begin_write(&scope_p).await?;
    sqlx::query(
        "INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
         VALUES ('mod_01J00000000000000000000002',$1,'inst','execution','accepting',1,1,1)",
    )
    .bind(support::TENANT)
    .execute(setup.conn())
    .await?;
    setup.commit().await?;

    let at: UtcTimestamp = "2026-12-27T10:00:00Z".parse()?;
    let dl = now_plus(3600)?;
    let fin_p = receivables::context(&scope_p)?;
    let fin_f = receivables::context(&scope_f)?;
    let op_ctx = ExecutionContext::new(fin_p.clone(), NS, true)?;
    let exec_ctx = ExecutionContext::new(fin_p.clone(), NS, false)?;

    for (base, inv, lines) in [
        (10, "inv-q8", &[("obl-a", 12_000), ("obl-b", 19_500)][..]),
        (30, "inv-auth", &[("obl-auth", 31_500)][..]),
        (
            50,
            "inv-split",
            &[("obl-sa", 12_000), ("obl-sb", 19_500)][..],
        ),
    ] {
        seed_invoice(&store, &fin_p, at, base, inv, lines, true, Some(dl)).await?;
    }

    let wr = Arc::new(QualifiedHost(lease("2099-12-01T00:00:00Z")?));
    let provider = Arc::new(VerifyingProvider::default());
    let mk_exec = |s, w: Option<Arc<QualifiedHost>>| {
        PgExecution::new(s, w.map(|h| h as _))
            .with_driver(provider.clone())
            .with_callback_verifier(provider.clone())
            .with_allowed_methods(vec!["card".into(), "sbp".into()])
    };
    let exec = mk_exec(store.clone(), Some(wr.clone()));
    accepted(
        &exec
            .dispatch(
                &op_ctx,
                "reg-p",
                ExecutionCommand {
                    id: id("cmd", 1)?,
                    at,
                    input: RegisterMerchant {
                        previous_revision_ref: None,
                        merchant: merchant()?,
                        capacity: rub(300_000)?,
                    },
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;

    let (cs, _) = kp(41, "client");
    let (_, sv) = kp(42, "server");
    let app_p = make_router(store.clone(), scope_p.clone(), exec, exec_ctx, 41, 42)?;
    let app_f = make_router(
        store.clone(),
        scope_f,
        mk_exec(store.clone(), None),
        ExecutionContext::new(fin_f, NS, false)?,
        41,
        42,
    )?;
    let exec_cmd = mk_exec(store.clone(), Some(wr));
    let ctx_cmd = ExecutionContext::new(fin_p.clone(), NS, false)?;

    let (_, att_q8) = reserve_and_start(
        &exec_cmd,
        &ctx_cmd,
        &provider,
        100,
        "int-q8",
        "op-q8",
        "inv-q8",
        PaymentAction::Execute,
        false,
        at,
        dl,
    )
    .await?;

    provider.reject("arc-bad-sig", ProblemCode::AuthDenied);
    let (st, _) = archive_and_reduce(
        &app_p,
        &cs,
        &sv,
        support::TENANT,
        "bad-sig",
        "arc-bad-sig",
        "evt-bad-sig",
        "merchant-p",
    )
    .await?;
    assert_eq!(st, 403);
    cf::check_z53_tampers(&app_p, &cs, &sv, support::TENANT, &provider, &att_q8, at).await?;

    let valid = make_charge(
        "evt-q8-1",
        "eff-q8",
        "op-q8",
        "int-q8",
        "inv-q8",
        att_q8,
        PaymentAction::Execute,
        31_500,
        31_500,
        1,
        at,
    )?;
    provider.ok("arc-ok-1", valid.clone());
    let (st, obs1) = archive_and_reduce(
        &app_p,
        &cs,
        &sv,
        support::TENANT,
        "ok-1",
        "arc-ok-1",
        "evt-q8-1",
        "merchant-p",
    )
    .await?;
    assert_eq!(
        (st, obs1["result"]["capturedTotal"]["amount"].as_str()),
        (200, Some("315.00"))
    );
    let (st, obs_dup) = archive_and_reduce(
        &app_p,
        &cs,
        &sv,
        support::TENANT,
        "ok-dup",
        "arc-ok-1",
        "evt-q8-1",
        "merchant-p",
    )
    .await?;
    assert_eq!(
        (st, obs_dup["result"].clone()),
        (200, obs1["result"].clone())
    );

    let mut bad_same_id = valid.clone();
    bad_same_id.money = rub(31_499)?;
    bad_same_id.material.captured_total = rub(31_499)?;
    bad_same_id.material.authorized_total = rub(31_499)?;
    provider.ok("arc-same-bad", bad_same_id);
    let (st, bad_v) = archive_and_reduce(
        &app_p,
        &cs,
        &sv,
        support::TENANT,
        "same-bad",
        "arc-same-bad",
        "evt-q8-1",
        "merchant-p",
    )
    .await?;
    assert_eq!(
        (st, bad_v["detail"].as_str()),
        (409, Some("amount_mismatch"))
    );

    let mut new_id_ok = valid;
    new_id_ok.provider_event_id = "evt-q8-2".into();
    provider.ok("arc-ok-2", new_id_ok);
    let (st, obs2) = archive_and_reduce(
        &app_p,
        &cs,
        &sv,
        support::TENANT,
        "ok-2",
        "arc-ok-2",
        "evt-q8-2",
        "merchant-p",
    )
    .await?;
    assert_eq!((st, obs2["result"].clone()), (200, obs1["result"].clone()));

    let (st, fv) = post_exec(
        &app_f,
        &cs,
        &sv,
        support::TENANT,
        SELLER_F,
        "execution-queries",
        "execution.host.query.v1",
        None,
        json!({"query": {"operation": "readInvoicePayment", "input": {"billingAccountRef": "acct-p", "invoiceRef": "inv-q8"}}}),
    )
    .await?;
    assert_eq!((st, fv["result"].is_null()), (200, true));

    let (_, att_auth) = reserve_and_start(
        &exec_cmd,
        &ctx_cmd,
        &provider,
        120,
        "int-auth",
        "op-auth",
        "inv-auth",
        PaymentAction::Authorize,
        false,
        at,
        dl,
    )
    .await?;
    provider.ok(
        "arc-auth",
        make_charge(
            "evt-auth-1",
            "eff-auth",
            "op-auth",
            "int-auth",
            "inv-auth",
            att_auth,
            PaymentAction::Authorize,
            31_500,
            0,
            1,
            at,
        )?,
    );
    let (st, auth_res) = archive_and_reduce(
        &app_p,
        &cs,
        &sv,
        support::TENANT,
        "auth",
        "arc-auth",
        "evt-auth-1",
        "merchant-p",
    )
    .await?;
    assert_eq!(
        (st, auth_res["result"]["capturedTotal"]["amount"].as_str()),
        (200, Some("0.00"))
    );

    cs_mod::check_z54_partial_settlement(
        &store,
        &scope_p,
        &fin_p,
        &exec_cmd,
        &ctx_cmd,
        &app_p,
        &cs,
        &sv,
        support::TENANT,
        &provider,
        at,
        dl,
    )
    .await?;
    cs_mod::check_restart_history(
        pg,
        &fx,
        scope_p,
        fin_p,
        &provider,
        &cs,
        &sv,
        support::TENANT,
    )
    .await
}
