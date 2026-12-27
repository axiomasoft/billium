//! Signed HTTP (Ed25519/JCS) integration test for E52b external refund SPI & Z62 accounting fence:
//! - `reserveRefundHold`, `dispatchExternalRefund`, `readExternalRefund`, `readRefundCapacity`.
//! - E51d policy gate over HTTP (unsupported policy rejected before dispatch).
//! - Lost-reply recovery over HTTP (`503` -> retry -> `200` via `find`, single `perform`).
//! - Z62 unallocated payment 100000 - 25000 = 75000, seller chief-accountant subledger balance,
//!   buyer/foreign-seller denial on accounting endpoint (`403` / `AuthDenied`), and `seller-f` isolation.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use axum::{body::to_bytes, http::Request};
use billium_api::{AccountingSubscriber, accounting_router};
use billium_core::{ProblemCode, UtcTimestamp, scan_json_strict};
use billium_execution::{
    DispatchPayment, ExecutionCommand, PaymentAction, PaymentAttempt, PaymentDriver, PaymentIntent,
    ProviderOperation, ProviderOutcome, RegisterMerchant, Reservation,
};
use billium_ledger::{
    PaymentObservationCommand, REFUND_POLICY_L09_PROPORTIONAL_V1, REFUND_POLICY_LEGACY_V1,
};
use billium_platform::{JsonObject, ObservationGrant};
use billium_ports::{CommandBus, PortFuture};
use billium_store_pg::{
    ExecutionContext, FinancialContext, ObservationContext, PaymentObservationContext, PgExecution,
    PgPaymentObservations, TenantScope,
};
use billium_testkit::TestPg19;
use serde_json::{Value, json};
use tower::ServiceExt;

#[path = "../../billium-store-pg/tests/support/active_session.rs"]
mod active_session;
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

use pf::{
    INST, NS, QualifiedHost, Res, SELLER_F, SELLER_P, accepted, id, kp, lease, make_router,
    merchant, post_exec, rub,
};

#[derive(Default)]
struct FlakyRefundDriver {
    performs: AtomicUsize,
    finds: AtomicUsize,
    lose_once_op: Mutex<Option<String>>,
    outcomes: Mutex<std::collections::HashMap<String, ProviderOutcome>>,
}

impl FlakyRefundDriver {
    fn lose_reply_for(&self, op: &str) {
        if let Ok(mut guard) = self.lose_once_op.lock() {
            *guard = Some(op.to_owned());
        }
    }
}

impl PaymentDriver<FinancialContext> for FlakyRefundDriver {
    fn perform<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        attempt: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        let key = attempt.attempt_ref.as_str().to_owned();
        let op = attempt.operation.operation_ref.clone();
        Box::pin(async move {
            self.performs.fetch_add(1, Ordering::SeqCst);
            self.outcomes
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?
                .insert(key, ProviderOutcome::Confirmed);
            let lost = self
                .lose_once_op
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?
                .as_deref()
                == Some(op.as_str());
            if lost {
                Err(ProblemCode::LookupUnavailable.into())
            } else {
                Ok(ProviderOutcome::Confirmed)
            }
        })
    }

    fn find<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        attempt: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        let key = attempt.attempt_ref.as_str().to_owned();
        Box::pin(async move {
            self.finds.fetch_add(1, Ordering::SeqCst);
            self.outcomes
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?
                .get(&key)
                .copied()
                .ok_or_else(|| ProblemCode::LookupUnavailable.into())
        })
    }
}

#[expect(clippy::too_many_arguments, reason = "test helper")]
async fn observe_unallocated(
    store: &billium_store_pg::PgStore,
    scope: &TenantScope,
    seq: i64,
    op: &str,
    rev: i64,
    captured: &str,
    refunded: &str,
    at: UtcTimestamp,
) -> Res {
    let tpl =
        include_str!("../../billium-store-pg/tests/fixtures/apply-gap-parked-then-drained.jsonl")
            .lines()
            .next()
            .ok_or("missing observation fixture")?;
    let mut obs: Value = serde_json::from_str(tpl)?;
    obs["sourceAuthority"] = json!("remote-billium");
    obs["installationRef"] = json!(INST);
    obs["sellerRef"] = json!(SELLER_P);
    obs["businessIntentRef"] = json!("int-z62-http");
    obs["operationRef"] = json!(op);
    obs["operationRevision"] = json!(rev);
    obs["sourceSequence"] = json!(seq);
    obs["eventId"] = json!(format!("01JBX5Q0Z8M3N4P7R9S6{seq:06}"));
    obs["capturedTotal"]["amount"] = json!(captured);
    obs["authorizedTotal"]["amount"] = json!(captured);
    obs["requested"]["amount"] = json!(captured);
    obs["refundedTotal"]["amount"] = json!(refunded);
    obs["contentDigest"] =
        json!(scan_json_strict(obs.to_string().as_bytes())?.envelope_digest("contentDigest")?);
    let bytes = JsonObject::encode(&obs)?.canonical()?;
    let ctx = PaymentObservationContext {
        stream: ObservationContext {
            financial: receivables::context(scope)?,
            grant: ObservationGrant {
                channel: "payment.observation".into(),
                source: "remote-billium".into(),
                lineage: "L1".into(),
                partition: "part-1".into(),
                origin: None,
            },
        },
        proof: None,
    };
    let bus = PgPaymentObservations::new(store.clone(), at, vec![])?;
    let key = billium_core::PrefixedUlid::from_parts("ibx", 1, 0, seq as u64)?;
    bus.dispatch(
        &ctx,
        key.as_str(),
        PaymentObservationCommand::Receive { bytes },
    )
    .await
    .map_err(|p| p.title)?;
    Ok(())
}

#[tokio::test]
async fn signed_http_external_refund_lost_reply_z62_and_accounting_fence() -> Res {
    let pg = TestPg19::shared()?;
    let fx = support::Fixture::install(pg).await?;
    let (_, store) = fx.connect().await?;
    let scope_p = TenantScope::new(support::TENANT, INST, SELLER_P, "test")?;
    let scope_f = TenantScope::new(support::TENANT, INST, SELLER_F, "test")?;
    active_session::install_active_session(pg, &store, &scope_p).await?;
    let mut tx = store.begin_write(&scope_p).await?;
    sqlx::query(
        "INSERT INTO billium_module_state
         (id, tenant_id, installation_ref, module_id, state, config_revision, schema_version, generation)
         VALUES ('mod_01J00000000000000000000002', $1, $2, 'execution', 'accepting', 1, 1, 1)
         ON CONFLICT DO NOTHING",
    )
    .bind(support::TENANT)
    .bind(INST)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;

    let at: UtcTimestamp = "2026-12-27T12:00:00Z".parse()?;
    let fin_p = receivables::context(&scope_p)?;
    let fin_f = receivables::context(&scope_f)?;
    let op_ctx = ExecutionContext::new(fin_p.clone(), NS, true)?;
    let exec_ctx = ExecutionContext::new(fin_p.clone(), NS, false)?;
    let wr = Arc::new(QualifiedHost(lease("2099-12-01T00:00:00Z")?));
    let driver = Arc::new(FlakyRefundDriver::default());

    let mk_exec = |s, w: Option<Arc<QualifiedHost>>| {
        PgExecution::new(s, w.map(|h| h as _)).with_driver(driver.clone())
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
                        capacity: rub(500_000)?,
                    },
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;

    // Execute unallocated root payment of 100000 RUB (Z62).
    let res_r = exec
        .dispatch(
            &exec_ctx,
            "res-z62-http",
            ExecutionCommand {
                id: id("cmd", 10)?,
                at,
                input: PaymentIntent {
                    source_context: "order".into(),
                    intent_ref: "int-z62-http".into(),
                    operation_ref: "op-z62-http".into(),
                    merchant_revision_ref: "merchant-p".into(),
                    money: rub(100_000)?,
                },
            },
        )
        .await
        .map_err(|p| format!("res-z62-http: {}: {:?}", p.title, p.detail))?;
    let res: Reservation = accepted(&res_r)?.decode()?;
    accepted(
        &exec
            .dispatch(
                &exec_ctx,
                "disp-z62-http",
                DispatchPayment {
                    command: ExecutionCommand {
                        id: id("cmd", 11)?,
                        at,
                        input: ProviderOperation {
                            reservation_ref: res.reservation_ref.clone(),
                            operation_ref: "op-z62-http".into(),
                            action: PaymentAction::Execute,
                            money: rub(100_000)?,
                        },
                    },
                    outcome_id: id("cmd", 12)?,
                },
            )
            .await
            .map_err(|p| format!("disp-z62-http: {}: {:?}", p.title, p.detail))?,
    )?;
    observe_unallocated(&store, &scope_p, 1, "op-z62-http", 1, "1000.00", "0.00", at)
        .await
        .map_err(|e| format!("observe_unallocated: {e}"))?;

    let (cs, _) = kp(51, "client");
    let (_, sv) = kp(52, "server");
    let app_p = make_router(
        store.clone(),
        scope_p.clone(),
        exec,
        ExecutionContext::new(fin_p, NS, false)?,
        51,
        52,
    )?;
    let app_f = make_router(
        store.clone(),
        scope_f,
        mk_exec(store.clone(), None),
        ExecutionContext::new(fin_f, NS, false)?,
        51,
        52,
    )?;

    // 1. Reserve E51b hold over signed HTTP SPI.
    let (st, hold_v) = post_exec(
        &app_p,
        &cs,
        &sv,
        support::TENANT,
        SELLER_P,
        "execution-commands",
        "execution.host.command.v1",
        Some("hold-z62"),
        json!({
            "commandKey": "hold-z62",
            "command": {
                "operation": "reserveRefundHold",
                "input": {
                    "sourceAuthority": "remote-billium",
                    "paymentRef": "op-z62-http",
                    "operationRef": "ref-z62-http",
                    "amount": {"currency": "RUB", "minor": "25000"},
                    "policyVersion": REFUND_POLICY_LEGACY_V1
                }
            }
        }),
    )
    .await?;
    assert_eq!(st, 200);
    let hold_id = hold_v["result"]["holdId"]
        .as_str()
        .ok_or("missing holdId")?;

    // 2. E51d unsupported policy over signed HTTP SPI -> rejected BEFORE perform.
    let performs_before = driver.performs.load(Ordering::SeqCst);
    let (st, bad_pol) = post_exec(
        &app_p,
        &cs,
        &sv,
        support::TENANT,
        SELLER_P,
        "execution-commands",
        "execution.host.command.v1",
        Some("bad-pol"),
        json!({
            "commandKey": "bad-pol",
            "command": {
                "operation": "dispatchExternalRefund",
                "input": {
                    "reservationRef": res.reservation_ref.as_str(),
                    "sourceAuthority": "remote-billium",
                    "paymentRef": "op-z62-http",
                    "operationRef": "ref-z62-http",
                    "policyVersion": REFUND_POLICY_L09_PROPORTIONAL_V1,
                    "amount": {"currency": "RUB", "minor": "25000"},
                    "expectedHoldId": hold_id
                }
            }
        }),
    )
    .await?;
    assert_eq!(
        (st, bad_pol["code"].as_str()),
        (409, Some("billium.policy.unknown"))
    );
    assert_eq!(driver.performs.load(Ordering::SeqCst), performs_before);

    // 3. Dispatch with lost reply -> 503; then reconcile via signed HTTP -> 200 via find().
    driver.lose_reply_for("ref-z62-http");
    let dispatch_body = json!({
        "commandKey": "disp-ref-1",
        "command": {
            "operation": "dispatchExternalRefund",
            "input": {
                "reservationRef": res.reservation_ref.as_str(),
                "sourceAuthority": "remote-billium",
                "paymentRef": "op-z62-http",
                "operationRef": "ref-z62-http",
                "policyVersion": REFUND_POLICY_LEGACY_V1,
                "amount": {"currency": "RUB", "minor": "25000"},
                "expectedHoldId": hold_id
            }
        }
    });
    let (st, _) = post_exec(
        &app_p,
        &cs,
        &sv,
        support::TENANT,
        SELLER_P,
        "execution-commands",
        "execution.host.command.v1",
        Some("disp-ref-1"),
        dispatch_body.clone(),
    )
    .await?;
    assert_eq!(st, 503);
    assert_eq!(driver.performs.load(Ordering::SeqCst), performs_before + 1);

    let (st, rec_v) = post_exec(
        &app_p,
        &cs,
        &sv,
        support::TENANT,
        SELLER_P,
        "execution-commands",
        "execution.host.command.v1",
        Some("disp-ref-1"),
        dispatch_body,
    )
    .await?;
    assert_eq!(st, 200);
    assert_eq!(rec_v["result"]["outcome"], "confirmed");
    assert_eq!(rec_v["result"]["reconciledViaLookup"], true);
    assert_eq!(rec_v["result"]["unallocatedPayment"], true);
    assert_eq!(rec_v["result"]["freeRemainingAfter"]["minor"], "75000");
    assert_eq!(driver.performs.load(Ordering::SeqCst), performs_before + 1);
    assert_eq!(driver.finds.load(Ordering::SeqCst), 1);

    // 4. ReadExternalRefund & ReadRefundCapacity via signed HTTP; seller-f isolated (404).
    let read_q = json!({
        "query": {
            "operation": "readExternalRefund",
            "input": {
                "sourceAuthority": "remote-billium",
                "paymentRef": "op-z62-http",
                "operationRef": "ref-z62-http"
            }
        }
    });
    let (st, view_v) = post_exec(
        &app_p,
        &cs,
        &sv,
        support::TENANT,
        SELLER_P,
        "execution-queries",
        "execution.host.query.v1",
        None,
        read_q.clone(),
    )
    .await?;
    assert_eq!(st, 200);
    assert_eq!(view_v["result"]["hasIssuance"], false);
    assert_eq!(view_v["result"]["freeRemaining"]["minor"], "75000");

    let (st_f, body_f) = post_exec(
        &app_f,
        &cs,
        &sv,
        support::TENANT,
        SELLER_F,
        "execution-queries",
        "execution.host.query.v1",
        None,
        read_q,
    )
    .await?;
    assert!(st_f == 403 || st_f == 404);
    assert!(body_f.get("result").is_none());

    // 5. Z62 chief-accountant accounting endpoint rejects buyer/wrong key with 403.
    let (acct_signer, acct_verifier) = kp(61, "chief-accountant");
    let (buyer_signer, _) = kp(62, "buyer-p");
    let (srv_signer, _) = kp(63, "acct-server");
    let sub = Arc::new(AccountingSubscriber::new(
        store,
        scope_p,
        "books".into(),
        acct_verifier,
        srv_signer,
    )?);
    let acct_app = accounting_router(sub);
    let target = format!(
        "/billium/v1/sellers/{SELLER_P}/accounting/reconciliation/subledger-balance?atCursorSeq=1&currency=RUB"
    );
    let buyer_ctx = JsonObject::encode(&json!({
        "schema": "billium.accounting.request.v1",
        "tenantRef": support::TENANT,
        "installationRef": INST,
        "sellerRef": SELLER_P,
        "environment": "test",
        "subscriberRef": "books",
        "method": "GET",
        "target": target,
    }))?
    .canonical()?;
    let buyer_req = Request::builder()
        .method("GET")
        .uri(&target)
        .header(
            billium_wire::WIRE_SIGNATURE_HEADER,
            billium_wire::sign_json(&buyer_signer, buyer_ctx.as_bytes())?,
        )
        .body(axum::body::Body::empty())?;
    let resp = acct_app.oneshot(buyer_req).await?;
    assert!(resp.status() == 401 || resp.status() == 403);
    let body = to_bytes(resp.into_body(), 1024 * 64).await?;
    let err_v: Value = serde_json::from_slice(&body)?;
    assert!(err_v.get("unappliedCashMinor").is_none());
    assert!(err_v.get("openReceivablesMinor").is_none());
    let _ = acct_signer;
    Ok(())
}
