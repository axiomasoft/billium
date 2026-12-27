use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use billium_api::{AccountingSubscriber, accounting_router};
use billium_core::{DecimalId, UtcTimestamp, scan_json_strict};
use billium_execution::{
    ArchivedCallback, CallbackState, ExecutionCommand, PaymentAction, ReduceCallback,
    VerifiedCharge, VerifiedMaterial,
};
use billium_ledger::{
    DeclareSettlementIntent, PaymentObservationCommand, RecordObligation, prepare_command,
};
use billium_platform::{JsonObject, ObservationGrant};
use billium_ports::CommandBus;
use billium_store_pg::{
    ExecutionContext, ObservationContext, PaymentObservationContext, PgExecution,
    PgFinancialRunner, PgPaymentObservations, PgStore, ReceivableHandler, TenantScope,
};
use billium_wire::{WIRE_SIGNATURE_HEADER, verify_json};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{
    FlakyRefundDriver,
    pf::{INST, Res, SELLER_P, accepted, id, kp, rub},
    receivables, signed_request, support,
};

/// Bind buyer party to `int-z62-http` without issuing an invoice or creating allocations
/// so FinBridge projects `payment.captured` and `refund.succeeded` with openReceivablesMinor=0.
pub(super) async fn seed_z62_buyer_intent(
    store: &PgStore,
    scope: &TenantScope,
    at: UtcTimestamp,
) -> Res {
    let fin = receivables::context(scope)?;
    let cmd = prepare_command(
        id("cmd", 2)?,
        &RecordObligation {
            billing_account_ref: "acct-z62-buyer".into(),
            obligation_ref: "obl-z62-unissued".into(),
            basis_ref: "basis-z62".into(),
            customer_ref: "buyer-p".into(),
            component_ref: "prepay".into(),
            money: rub(100_000)?,
            terms_digest: format!("sha256:{}", "ab".repeat(32)),
            price_version_ref: None,
            tax_snapshot_ref: None,
            due_policy: None,
        },
    )?;
    accepted(
        &PgFinancialRunner::new(
            store.clone(),
            ReceivableHandler::<RecordObligation>::new(at),
        )
        .dispatch(&fin, "z62-obl", cmd)
        .await
        .map_err(|p| p.title)?,
    )?;
    let cmd = prepare_command(
        id("cmd", 3)?,
        &DeclareSettlementIntent {
            billing_account_ref: "acct-z62-buyer".into(),
            business_intent_ref: "int-z62-http".into(),
            currency: rub(100_000)?.currency,
            obligation_refs: vec!["obl-z62-unissued".into()],
            policy_version: "pro_rata_open/1".into(),
        },
    )?;
    accepted(
        &PgFinancialRunner::new(
            store.clone(),
            ReceivableHandler::<DeclareSettlementIntent>::new(at),
        )
        .dispatch(&fin, "z62-intent", cmd)
        .await
        .map_err(|p| p.title)?,
    )?;
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "test helper")]
pub(super) async fn observe_unallocated(
    store: &PgStore,
    scope: &TenantScope,
    seq: i64,
    op: &str,
    rev: i64,
    captured: &str,
    refunded: &str,
    at: UtcTimestamp,
) -> Res {
    let tpl = include_str!(
        "../../../billium-store-pg/tests/fixtures/apply-gap-parked-then-drained.jsonl"
    )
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

#[expect(clippy::too_many_arguments, reason = "test helper")]
async fn deliver_callback(
    exec: &PgExecution,
    ctx: &ExecutionContext,
    driver: &FlakyRefundDriver,
    seq: u64,
    archive_ref: &str,
    event_id: &str,
    charge: VerifiedCharge,
    at: UtcTimestamp,
) -> Res {
    driver.archive(archive_ref, charge);
    let q = exec
        .dispatch(
            ctx,
            &format!("arc-{seq}"),
            ExecutionCommand {
                id: id("cmd", seq)?,
                at,
                input: ArchivedCallback {
                    merchant_revision_ref: "merchant-p".into(),
                    secure_payload_ref: archive_ref.into(),
                    payload_digest: format!("sha256:{seq:064x}"),
                    provider_event_id: event_id.into(),
                },
            },
        )
        .await
        .map_err(|p| p.title)?;
    let work: ReduceCallback = accepted(&q)?.decode()?;
    let red = exec
        .dispatch(
            ctx,
            &format!("red-{seq}"),
            ExecutionCommand {
                id: id("cmd", seq + 1)?,
                at,
                input: work,
            },
        )
        .await
        .map_err(|p| p.title)?;
    accepted(&red)?;
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "test helper")]
fn make_charge(
    event_id: &str,
    effect_id: &str,
    op_ref: &str,
    action: PaymentAction,
    amount: i64,
    captured: i64,
    refunded: i64,
    rev: i64,
    at: UtcTimestamp,
) -> Res<VerifiedCharge> {
    Ok(VerifiedCharge {
        provider_event_id: event_id.into(),
        stable_effect_id: effect_id.into(),
        operation_ref: op_ref.into(),
        merchant_account_ref: "account-p".into(),
        environment: None,
        seller_ref: None,
        payer_ref: None,
        order_ref: None,
        invoice_ref: None,
        attempt_ref: None,
        money: rub(amount)?,
        observed_at: at,
        material: VerifiedMaterial {
            state: CallbackState::Succeeded,
            action,
            provider_revision: DecimalId::new(rev)?,
            authorized_total: rub(captured)?,
            captured_total: rub(captured)?,
            refunded_total: rub(refunded)?,
            voided_total: rub(0)?,
        },
    })
}

/// Deliver Z62 paid (100000) & refunded (25000) callbacks + replays, verify 2 cash_effects and
/// 2 accounting facts (0 allocations), then verify chief-accountant HTTP 200 (0/75000/0) vs
/// buyer HTTP 401/403 in the exact same valid `signed_request::headers` format.
pub(super) async fn verify_z62_accounting_fence(
    store: PgStore,
    scope_p: TenantScope,
    exec_cb: &PgExecution,
    ctx_cb: &ExecutionContext,
    driver: &FlakyRefundDriver,
    at: UtcTimestamp,
) -> Res {
    let paid = make_charge(
        "evt-z62-http-p",
        "eff-z62-http-p",
        "op-z62-http",
        PaymentAction::Execute,
        100_000,
        100_000,
        0,
        1,
        at,
    )?;
    let refunded = make_charge(
        "evt-z62-http-r",
        "eff-z62-http-r",
        "ref-z62-http",
        PaymentAction::Refund,
        25_000,
        100_000,
        25_000,
        2,
        at,
    )?;
    deliver_callback(
        exec_cb,
        ctx_cb,
        driver,
        70,
        "arc-p1",
        "evt-z62-http-p",
        paid.clone(),
        at,
    )
    .await?;
    deliver_callback(
        exec_cb,
        ctx_cb,
        driver,
        72,
        "arc-r1",
        "evt-z62-http-r",
        refunded.clone(),
        at,
    )
    .await?;
    deliver_callback(
        exec_cb,
        ctx_cb,
        driver,
        74,
        "arc-p2",
        "evt-z62-http-p",
        paid,
        at,
    )
    .await?;
    deliver_callback(
        exec_cb,
        ctx_cb,
        driver,
        76,
        "arc-r2",
        "evt-z62-http-r",
        refunded,
        at,
    )
    .await?;

    let mut tx = store.begin_read(&scope_p).await?;
    let (fx_cnt, fact_cnt, alloc_cnt, head): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_execution_cash_effect
                 WHERE stable_effect_id IN ('eff-z62-http-p', 'eff-z62-http-r')),
                (SELECT count(*) FROM billium_accounting_fact),
                (SELECT count(*) FROM billium_allocation),
                (SELECT coalesce(max(cursor_seq), 0)::bigint FROM billium_accounting_fact)",
    )
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!((fx_cnt, fact_cnt, alloc_cnt), (2, 2, 0));
    assert!(head > 0);

    let (acct_signer, acct_verifier) = kp(61, "chief-accountant");
    let (buyer_signer, _) = kp(62, "buyer-p");
    let (srv_signer, srv_verifier) = kp(63, "acct-server");
    let sub = Arc::new(AccountingSubscriber::new(
        store,
        scope_p,
        "books".into(),
        acct_verifier,
        srv_signer,
    )?);
    let acct_app = accounting_router(sub);
    let target = format!(
        "/billium/v1/sellers/{SELLER_P}/accounting/reconciliation/subledger-balance?atCursorSeq={head}&currency=RUB"
    );
    let req_ctx = json!({
        "schema": "billium.accounting.request.v1",
        "tenantRef": support::TENANT,
        "installationRef": INST,
        "sellerRef": SELLER_P,
        "environment": "test",
        "subscriberRef": "books",
        "method": "GET",
        "target": target,
    })
    .to_string();
    let scope_tuple = (support::TENANT, INST, SELLER_P, "test");

    // 1. Chief accountant -> 200, valid server Ed25519(JCS) signature, 0 / 75000 / 0.
    let acct_headers = signed_request::headers(
        &acct_signer,
        scope_tuple,
        "GET",
        &target,
        req_ctx.as_bytes(),
        None,
    )?;
    let mut acct_req = Request::builder()
        .method("GET")
        .uri(&target)
        .body(Body::empty())?;
    acct_req.headers_mut().extend(acct_headers);
    let acct_resp = acct_app.clone().oneshot(acct_req).await?;
    assert_eq!(acct_resp.status(), 200);
    let sig = acct_resp.headers()[WIRE_SIGNATURE_HEADER]
        .to_str()?
        .to_owned();
    let acct_bytes = to_bytes(acct_resp.into_body(), 1024 * 64).await?;
    let bal: Value = verify_json(&srv_verifier, &sig, &acct_bytes)?.1.decode()?;
    assert_eq!(bal["openReceivablesMinor"], "0");
    assert_eq!(bal["unappliedCashMinor"], "75000");
    assert_eq!(bal["openExposuresMinor"], "0");
    assert_eq!(bal["currency"], "RUB");

    // 2. Buyer with the exact same valid signed_request::headers format -> 401/403, no data.
    let buyer_headers = signed_request::headers(
        &buyer_signer,
        scope_tuple,
        "GET",
        &target,
        req_ctx.as_bytes(),
        None,
    )?;
    let mut buyer_req = Request::builder()
        .method("GET")
        .uri(&target)
        .body(Body::empty())?;
    buyer_req.headers_mut().extend(buyer_headers);
    let buyer_resp = acct_app.oneshot(buyer_req).await?;
    assert!(buyer_resp.status() == 401 || buyer_resp.status() == 403);
    let err_bytes = to_bytes(buyer_resp.into_body(), 1024 * 64).await?;
    let err_v: Value = serde_json::from_slice(&err_bytes)?;
    assert!(err_v.get("unappliedCashMinor").is_none());
    assert!(err_v.get("openReceivablesMinor").is_none());
    assert!(err_v.get("openExposuresMinor").is_none());
    Ok(())
}
