//! PG19 + signed HTTP integration checks for E46a (Z52/Z57):
//! single active payment attempt per E44 invoice under lock, concurrent tabs,
//! lost provider response + PG19 restart recovery, rollback keeping lookup alive,
//! confirmed decline unlocking a new command, closed-invoice separate accounting,
//! and started-before-deadline / confirmed-after-deadline hold.

use std::sync::{Arc, atomic::Ordering};

use billium_core::{ProblemCode, UtcTimestamp};
use billium_execution::{
    DispatchPayment, ExecutionCommand, PaymentAction, ProviderOperation, ProviderOutcome,
    RegisterMerchant, Reservation,
};
use billium_platform::ObservationGrant;
use billium_ports::CommandBus;
use billium_store_pg::{
    ExecutionContext, ObservationContext, PaymentObservationContext, PgExecution,
    PgPaymentObservations, TenantScope,
};
use billium_testkit::TestPg19;
use serde_json::{Value, json};

#[path = "../../billium-store-pg/tests/support/active_session.rs"]
mod active_session;
#[path = "support/payment_guards.rs"]
mod guards;
#[path = "support/payment_fixture.rs"]
mod pf;
#[expect(dead_code, reason = "shared test helper module")]
#[path = "../../billium-store-pg/tests/support/receivables.rs"]
mod receivables;
#[path = "support/payment_scenarios.rs"]
mod scenarios;
#[path = "support/signed_request.rs"]
mod signed_request;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

use guards::res_cmd;
use pf::{
    INST, NS, QualifiedHost, Res, SELLER_F, SELLER_P, StubProvider, accepted, id, kp, lease,
    make_router, merchant, post_exec, rub, seed_invoice,
};

fn now_plus(secs: i64) -> Res<UtcTimestamp> {
    Ok(format!(
        "{:.6}",
        jiff::Timestamp::now() + std::time::Duration::from_secs(secs.max(0) as u64)
    )
    .parse()?)
}

fn read_query(invoice: &str, new_calc: Option<i64>) -> Value {
    let mut input = json!({ "billingAccountRef": "acct-p", "invoiceRef": invoice });
    if let Some(m) = new_calc {
        input["newCalculationTotal"] = json!({ "minor": m.to_string(), "currency": "RUB" });
    }
    json!({ "query": { "operation": "readInvoicePayment", "input": input } })
}

#[tokio::test]
async fn z52_and_z57_invoice_payment_lifecycle() -> Res {
    let pg = TestPg19::shared()?;
    let fx = support::Fixture::install(pg).await?;
    let (_, store) = fx.connect().await?;
    let (_, store_b) = fx.connect().await?;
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
    let deadline = now_plus(3600)?;
    let expired: UtcTimestamp = "2020-01-01T00:00:00Z".parse()?;
    let fin_p = receivables::context(&scope_p)?;
    let fin_f = receivables::context(&scope_f)?;
    let op_ctx = ExecutionContext::new(fin_p.clone(), NS, true)?;
    let exec_ctx = ExecutionContext::new(fin_p.clone(), NS, false)?;
    let exec_ctx_f = ExecutionContext::new(fin_f, NS, false)?;

    // Seed E44 issued invoice q8 (31500 = 12000 + 19500) + draft + retry + late + closed.
    seed_invoice(
        &store,
        &fin_p,
        at,
        10,
        "inv-q8",
        &[("obl-a", 12_000), ("obl-b", 19_500)],
        true,
        Some(deadline),
    )
    .await?;
    seed_invoice(
        &store,
        &fin_p,
        at,
        30,
        "inv-draft",
        &[("obl-d", 31_500)],
        false,
        None,
    )
    .await?;
    seed_invoice(
        &store,
        &fin_p,
        at,
        50,
        "inv-retry",
        &[("obl-r", 31_500)],
        true,
        Some(deadline),
    )
    .await?;
    seed_invoice(
        &store,
        &fin_p,
        at,
        70,
        "inv-closed",
        &[("obl-c", 31_500)],
        true,
        None,
    )
    .await?;

    let wr = Arc::new(QualifiedHost(lease("2099-12-01T00:00:00Z")?));
    let provider = Arc::new(StubProvider::default());
    let methods = vec!["card".to_owned(), "sbp".to_owned()];
    let mk_exec = |s, w: Option<Arc<QualifiedHost>>| {
        PgExecution::new(s, w.map(|h| h as _))
            .with_driver(provider.clone())
            .with_callback_verifier(provider.clone())
            .with_allowed_methods(methods.clone())
    };
    let exec_a = mk_exec(store.clone(), Some(wr.clone()));
    let exec_b = mk_exec(store_b, Some(wr.clone()));
    accepted(
        &exec_a
            .dispatch(
                &op_ctx,
                "reg-p",
                ExecutionCommand {
                    id: id("cmd", 1)?,
                    at,
                    input: RegisterMerchant {
                        previous_revision_ref: None,
                        merchant: merchant()?,
                        capacity: rub(200_000)?,
                    },
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;

    let (client_sign, _) = kp(31, "client");
    let (_, srv_ver) = kp(32, "server");
    let app_p = make_router(
        store.clone(),
        scope_p.clone(),
        exec_a,
        ExecutionContext::new(fin_p.clone(), NS, false)?,
        31,
        32,
    )?;
    let app_f = make_router(
        store.clone(),
        scope_f.clone(),
        mk_exec(store.clone(), None),
        exec_ctx_f,
        31,
        32,
    )?;
    let app_b = make_router(
        store.clone(),
        scope_p.clone(),
        exec_b,
        ExecutionContext::new(fin_p.clone(), NS, false)?,
        31,
        32,
    )?;

    // Negative boundary guards over signed HTTP.
    guards::assert_negative_guards(
        &app_p,
        &client_sign,
        &srv_ver,
        support::TENANT,
        deadline,
        expired,
    )
    .await?;

    // Z52: Two concurrent processes/tabs race to reserve inv-q8 with distinct keys.
    let (r1, r2) = tokio::join!(
        post_exec(
            &app_p,
            &client_sign,
            &srv_ver,
            support::TENANT,
            SELLER_P,
            "execution-commands",
            "execution.host.command.v1",
            Some("tab-1"),
            json!({ "commandKey": "tab-1", "command": res_cmd("int-q8-1", "op-q8-1", "inv-q8", "card", 31_500, "RUB", deadline) }),
        ),
        post_exec(
            &app_b,
            &client_sign,
            &srv_ver,
            support::TENANT,
            SELLER_P,
            "execution-commands",
            "execution.host.command.v1",
            Some("tab-2"),
            json!({ "commandKey": "tab-2", "command": res_cmd("int-q8-2", "op-q8-2", "inv-q8", "card", 31_500, "RUB", deadline) }),
        ),
    );
    let pair = [r1?, r2?];
    let ok = pair.iter().filter(|(s, _)| *s == 200).count();
    let held = pair
        .iter()
        .filter(|(s, v)| *s == 423 && v["code"] == "billium.recovery.required")
        .count();
    assert_eq!((ok, held), (1, 1));
    let (_, win_body) = pair.iter().find(|(s, _)| *s == 200).ok_or("no winner")?;
    let winner: Reservation = serde_json::from_value(win_body["result"].clone())?;

    // Exact replay returns the same reservation without adding held capacity.
    let (st, rep) = post_exec(&app_p, &client_sign, &srv_ver, support::TENANT, SELLER_P,
        "execution-commands", "execution.host.command.v1", Some("tab-replay"),
        json!({ "commandKey": "tab-replay", "command": res_cmd(&winner.intent.intent_ref, &winner.intent.operation_ref, "inv-q8", "card", 31_500, "RUB", deadline) })).await?;
    assert_eq!(
        (st, rep["result"]["reservationRef"].as_str()),
        (200, Some(winner.reservation_ref.as_str()))
    );

    // Dispatch payment -> lose provider response (LookupUnavailable). Reserve must stay held!
    provider.lose_response.store(true, Ordering::SeqCst);
    let disp_op = ProviderOperation {
        reservation_ref: winner.reservation_ref.clone(),
        operation_ref: winner.intent.operation_ref.clone(),
        action: PaymentAction::Execute,
        money: rub(31_500)?,
    };
    let disp_err = mk_exec(store.clone(), Some(wr.clone()))
        .dispatch(
            &exec_ctx,
            "disp-q8",
            DispatchPayment {
                command: ExecutionCommand {
                    id: id("cmd", 100)?,
                    at,
                    input: disp_op.clone(),
                },
                outcome_id: id("cmd", 101)?,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(disp_err.code(), ProblemCode::LookupUnavailable);
    assert_eq!(provider.perform_calls.load(Ordering::SeqCst), 1);

    // Check payment while unknown: checkPaymentAllowed=true, newAttempt/debit/issuance=false.
    let (st, view) = post_exec(
        &app_p,
        &client_sign,
        &srv_ver,
        support::TENANT,
        SELLER_P,
        "execution-queries",
        "execution.host.query.v1",
        None,
        read_query("inv-q8", None),
    )
    .await?;
    assert_eq!(st, 200);
    let att_ref = view["result"]["attemptRef"].as_str().unwrap().to_owned();
    assert_eq!(view["result"]["state"], "pending");
    assert_eq!(view["result"]["checkPaymentAllowed"], true);
    assert_eq!(view["result"]["newAttemptAllowed"], false);
    assert_eq!(view["result"]["debitAllowed"], false);
    assert_eq!(view["result"]["issuanceAllowed"], false);

    // Foreign seller F sees null with zero leaked details.
    let (st, fv) = post_exec(
        &app_f,
        &client_sign,
        &srv_ver,
        support::TENANT,
        SELLER_F,
        "execution-queries",
        "execution.host.query.v1",
        None,
        read_query("inv-q8", None),
    )
    .await?;
    assert_eq!((st, fv["result"].is_null()), (200, true));

    // PG19 restart + ROLLBACK MODE (writer = None, sending closed!).
    pg.restart()?;
    let (_, store_r) = fx.connect().await?;
    let rollback_exec = mk_exec(store_r.clone(), None);
    let app_rb = make_router(
        store_r.clone(),
        scope_p.clone(),
        mk_exec(store_r.clone(), None),
        ExecutionContext::new(fin_p.clone(), NS, false)?,
        31,
        32,
    )?;
    let (st, new_blocked) = post_exec(&app_rb, &client_sign, &srv_ver, support::TENANT, SELLER_P,
        "execution-commands", "execution.host.command.v1", Some("rb-new"),
        json!({ "commandKey": "rb-new", "command": res_cmd("int-q8-rb", "op-q8-rb", "inv-q8", "card", 31_500, "RUB", deadline) })).await?;
    assert_eq!(
        (st, new_blocked["code"].as_str()),
        (423, Some("billium.recovery.required"))
    );

    // Same attempt recovered after restart and resolved ONLY via find() (never second perform()).
    let (st, after_restart) = post_exec(
        &app_rb,
        &client_sign,
        &srv_ver,
        support::TENANT,
        SELLER_P,
        "execution-queries",
        "execution.host.query.v1",
        None,
        read_query("inv-q8", None),
    )
    .await?;
    assert_eq!(
        (st, after_restart["result"]["attemptRef"].as_str()),
        (200, Some(att_ref.as_str()))
    );
    let mut read_tx = store_r.begin_read(&scope_p).await?;
    let held_before: i64 = sqlx::query_scalar(
        "SELECT held_minor FROM billium_execution_capacity WHERE namespace='checkout'",
    )
    .fetch_one(read_tx.conn())
    .await?;
    read_tx.commit().await?;
    assert_eq!(held_before, 31_500);

    provider.lose_response.store(false, Ordering::SeqCst);
    if let Ok(mut guard) = provider.find_outcome.lock() {
        *guard = Some(ProviderOutcome::Confirmed);
    }
    accepted(
        &rollback_exec
            .dispatch(
                &exec_ctx,
                "disp-q8",
                DispatchPayment {
                    command: ExecutionCommand {
                        id: id("cmd", 102)?,
                        at,
                        input: disp_op,
                    },
                    outcome_id: id("cmd", 103)?,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    assert_eq!(provider.perform_calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.find_calls.load(Ordering::SeqCst), 1);

    // Settle 31500 onto inv-q8 (12000 A + 19500 B) -> open = 0, paid, further attempt rejected.
    let grant = ObservationGrant {
        channel: "payment.observation".into(),
        source: "remote-billium".into(),
        lineage: "L1".into(),
        partition: "p1".into(),
        origin: None,
    };
    let obs_bus = PgPaymentObservations::new(store_r.clone(), at, vec![])?;
    let obs_ctx = PaymentObservationContext {
        stream: ObservationContext {
            financial: fin_p.clone(),
            grant: grant.clone(),
        },
        proof: None,
    };
    scenarios::settle_q8(&store_r, &scope_p, &fin_p, &obs_bus, &obs_ctx, &winner, at).await?;

    // Z57 (case 1): Closed invoice view with new calculation 33000 -> supplementary due 1500, options, no auto.
    let (st, z57_view) = post_exec(
        &app_rb,
        &client_sign,
        &srv_ver,
        support::TENANT,
        SELLER_P,
        "execution-queries",
        "execution.host.query.v1",
        None,
        read_query("inv-q8", Some(33_000)),
    )
    .await?;
    assert_eq!(st, 200);
    assert_eq!(
        z57_view["result"]["arrivalDisposition"]["disposition"],
        "closed_basis_held"
    );
    assert_eq!(
        z57_view["result"]["arrivalDisposition"]["supplementaryDue"]["minor"],
        "1500"
    );
    assert_eq!(
        z57_view["result"]["arrivalDisposition"]["autoCharge"],
        false
    );
    assert_eq!(z57_view["result"]["arrivalDisposition"]["autoIssue"], false);

    // Z57 (case 1b): Closed-intent payment held separately, never allocated.
    scenarios::check_closed_intent(&store_r, &scope_p, &fin_p, &obs_bus, obs_ctx, at).await?;

    // Confirmed decline unlocks a new command on inv-retry after re-reading debt.
    let active_exec = mk_exec(store_r.clone(), Some(wr.clone()));
    scenarios::check_decline_unlocks_new_attempt(&active_exec, &exec_ctx, &provider, at, deadline)
        .await?;

    // Z57 (case 2): Started before deadline, confirmed after deadline -> held for settlements.
    scenarios::check_late_confirmation_hold(
        &store_r,
        &scope_p,
        &fin_p,
        &active_exec,
        &exec_ctx,
        &provider,
        at,
        now_plus(30)?,
        now_plus(60)?,
    )
    .await?;
    Ok(())
}
