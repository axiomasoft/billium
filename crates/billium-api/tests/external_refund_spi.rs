//! Signed HTTP (Ed25519/JCS) integration test for E52b external refund SPI & Z62 accounting fence:
//! - `reserveRefundHold`, `dispatchExternalRefund`, `readExternalRefund`, `readRefundCapacity`.
//! - E51d policy gate over HTTP (unsupported policy rejected before dispatch).
//! - Lost-reply recovery over HTTP (`503` -> retry -> `200` via `find`, single `perform`).
//! - Z62 unallocated payment 100000 - 25000 = 75000, chief-accountant `subledger-balance`
//!   (`0 / 75000 / 0`), buyer denial in the same valid signing format (`401`/`403`), and `seller-f` isolation.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use billium_core::{ProblemCode, UtcTimestamp};
use billium_execution::{
    ArchivedCallback, CallbackVerifier, DispatchPayment, ExecutionCommand, MerchantRevision,
    PaymentAction, PaymentAttempt, PaymentDriver, PaymentIntent, ProviderOperation,
    ProviderOutcome, RegisterMerchant, Reservation, VerifiedCharge,
};
use billium_ledger::{REFUND_POLICY_L09_PROPORTIONAL_V1, REFUND_POLICY_LEGACY_V1};
use billium_platform::JsonObject;
use billium_ports::{CommandBus, PortFuture};
use billium_store_pg::{ExecutionContext, FinancialContext, PgExecution, TenantScope};
use billium_testkit::TestPg19;
use serde_json::json;

#[path = "external_refund_spi/accounting_z62.rs"]
mod accounting_z62;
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

use accounting_z62::{observe_unallocated, seed_z62_buyer_intent, verify_z62_accounting_fence};
use pf::{
    INST, NS, QualifiedHost, Res, SELLER_F, SELLER_P, accepted, id, kp, lease, make_router,
    merchant, post_exec, rub,
};

#[derive(Default)]
pub(crate) struct FlakyRefundDriver {
    performs: AtomicUsize,
    finds: AtomicUsize,
    lose_once_op: Mutex<Option<String>>,
    outcomes: Mutex<HashMap<String, ProviderOutcome>>,
    callbacks: Mutex<HashMap<String, VerifiedCharge>>,
}

impl FlakyRefundDriver {
    fn lose_reply_for(&self, op: &str) {
        if let Ok(mut guard) = self.lose_once_op.lock() {
            *guard = Some(op.to_owned());
        }
    }

    pub(crate) fn archive(&self, key: &str, charge: VerifiedCharge) {
        if let Ok(mut guard) = self.callbacks.lock() {
            guard.insert(key.to_owned(), charge);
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

impl CallbackVerifier<FinancialContext> for FlakyRefundDriver {
    fn verify_charge<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a MerchantRevision,
        evidence: &'a ArchivedCallback,
    ) -> PortFuture<'a, VerifiedCharge> {
        let key = evidence.secure_payload_ref.clone();
        Box::pin(async move {
            self.callbacks
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?
                .get(&key)
                .cloned()
                .ok_or_else(|| ProblemCode::AuthDenied.into())
        })
    }
}

#[tokio::test]
async fn signed_http_external_refund_lost_reply_z62_and_accounting_fence() -> Res {
    let pg = TestPg19::shared()?;
    let fx = support::Fixture::install(pg).await?;
    let (_, store) = fx.connect().await?;
    let scope_p = TenantScope::new(support::TENANT, INST, SELLER_P, "test")?;
    let scope_f = TenantScope::new(support::TENANT, INST, SELLER_F, "test")?;
    let store = store.with_accounting_export(
        scope_p.clone(),
        JsonObject::encode(&json!({
            "taxabilityClass": "STANDARD_TAXABLE",
            "priceIncludesVat": true
        }))?,
    )?;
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
    seed_z62_buyer_intent(&store, &scope_p, at).await?;

    let fin_p = receivables::context(&scope_p)?;
    let fin_f = receivables::context(&scope_f)?;
    let op_ctx = ExecutionContext::new(fin_p.clone(), NS, true)?;
    let exec_ctx = ExecutionContext::new(fin_p.clone(), NS, false)?;
    let wr = Arc::new(QualifiedHost(lease("2099-12-01T00:00:00Z")?));
    let driver = Arc::new(FlakyRefundDriver::default());

    let mk_exec = |s, w: Option<Arc<QualifiedHost>>| {
        PgExecution::new(s, w.map(|h| h as _))
            .with_driver(driver.clone())
            .with_callback_verifier(driver.clone())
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
        ExecutionContext::new(fin_p.clone(), NS, false)?,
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

    // 4. ReadExternalRefund via signed HTTP; seller-f isolated (403/404).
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

    // 5. Z62 callbacks + chief-accountant subledger-balance (0/75000/0) vs buyer 401/403.
    let exec_cb = mk_exec(store.clone(), Some(wr));
    let ctx_cb = ExecutionContext::new(fin_p, NS, false)?;
    verify_z62_accounting_fence(store, scope_p, &exec_cb, &ctx_cb, &driver, at).await
}
