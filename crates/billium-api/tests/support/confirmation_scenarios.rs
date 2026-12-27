use std::sync::Arc;

use billium_core::UtcTimestamp;
use billium_execution::PaymentAction;
use billium_ledger::{
    Allocate, AllocationSource, DeclareSettlementIntent, PaymentObservationCommand,
    PaymentObservationResult, ReadInvoice, ReadPaymentStatus, prepare_command,
};
use billium_platform::ObservationGrant;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{
    ExecutionContext, FinancialContext, ObservationContext, PaymentObservationContext, PgExecution,
    PgFinancialRunner, PgPaymentObservations, PgStore, ReceivableHandler, TenantScope,
};
use billium_testkit::TestPg19;
use billium_wire::{Ed25519Signer, Ed25519Verifier};
use serde_json::{Value, json};

use super::cf::{VerifyingProvider, archive_and_reduce, make_charge, reserve_and_start};
use super::pf::{NS, Res, SELLER_P, accepted, id, make_router, post_exec, rub};

#[expect(
    clippy::too_many_arguments,
    reason = "test Z54 partial settlement helper"
)]
pub(super) async fn check_z54_partial_settlement(
    store: &PgStore,
    scope_p: &TenantScope,
    fin_p: &FinancialContext,
    exec_cmd: &PgExecution,
    ctx_cmd: &ExecutionContext,
    app_p: &axum::Router,
    cs: &Ed25519Signer,
    sv: &Ed25519Verifier,
    tenant: &str,
    provider: &VerifyingProvider,
    at: UtcTimestamp,
    dl: UtcTimestamp,
) -> Res {
    let (_, att_split) = reserve_and_start(
        exec_cmd,
        ctx_cmd,
        provider,
        140,
        "int-split",
        "op-split",
        "inv-split",
        PaymentAction::Execute,
        true,
        at,
        dl,
    )
    .await?;
    provider.ok(
        "arc-split",
        make_charge(
            "evt-split-1",
            "eff-split",
            "op-split",
            "int-split",
            "inv-split",
            att_split,
            PaymentAction::Execute,
            12_000,
            12_000,
            1,
            at,
        )?,
    );
    let (st, split_obs) = archive_and_reduce(
        app_p,
        cs,
        sv,
        tenant,
        "split",
        "arc-split",
        "evt-split-1",
        "merchant-p",
    )
    .await?;
    assert_eq!(
        (
            st,
            split_obs["result"]["requested"]["amount"].as_str(),
            split_obs["result"]["capturedTotal"]["amount"].as_str()
        ),
        (200, Some("315.00"), Some("120.00"))
    );
    assert!(split_obs["result"].get("discrepancy").is_none());
    let (st, split_view) = post_exec(
        app_p,
        cs,
        sv,
        tenant,
        SELLER_P,
        "execution-queries",
        "execution.host.query.v1",
        None,
        json!({"query": {"operation": "readInvoicePayment", "input": {"billingAccountRef": "acct-p", "invoiceRef": "inv-split"}}}),
    )
    .await?;
    assert_eq!(st, 200);
    let split_q: Vec<&Value> = split_view["result"]["quarantinedCallbacks"]
        .as_array()
        .ok_or("missing quarantinedCallbacks")?
        .iter()
        .filter(|v| v["operationRef"].as_str() == Some("op-split"))
        .collect();
    assert!(
        split_q.is_empty(),
        "authorized partial payment must not be quarantined: {split_q:?}"
    );
    assert_eq!(
        split_view["result"]["verifiedResponses"][0]["money"]["minor"],
        "12000"
    );

    let obs_bus = PgPaymentObservations::new(store.clone(), at, vec![])?;
    let obs_ctx = PaymentObservationContext {
        stream: ObservationContext {
            financial: fin_p.clone(),
            grant: ObservationGrant {
                channel: "payment.observation".into(),
                source: "remote-billium".into(),
                lineage: split_obs["result"]["sourceLineage"]
                    .as_str()
                    .ok_or("missing sourceLineage")?
                    .into(),
                partition: split_obs["result"]["partitionRef"]
                    .as_str()
                    .ok_or("missing partitionRef")?
                    .into(),
                origin: None,
            },
        },
        proof: None,
    };
    PgFinancialRunner::new(
        store.clone(),
        ReceivableHandler::<DeclareSettlementIntent>::new(at),
    )
    .dispatch(
        fin_p,
        "sti-split",
        prepare_command(
            id("cmd", 150)?,
            &DeclareSettlementIntent {
                billing_account_ref: "acct-p".into(),
                business_intent_ref: "int-split".into(),
                currency: "RUB".parse()?,
                policy_version: "pro_rata_open/1".into(),
                obligation_refs: vec!["obl-sa".into(), "obl-sb".into()],
            },
        )?,
    )
    .await
    .map_err(|p| p.title)?;
    assert!(matches!(
        obs_bus
            .dispatch(
                &obs_ctx,
                id("ibx", 151)?.as_str(),
                PaymentObservationCommand::Receive {
                    bytes: split_obs["result"].to_string()
                }
            )
            .await
            .map_err(|p| p.title)?,
        PaymentObservationResult::Applied(_)
    ));
    let ps = store
        .execute(
            scope_p,
            ReadPaymentStatus {
                source_authority: "remote-billium".into(),
                operation_ref: "op-split".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!((ps.captured.minor, ps.allocated.minor), (12_000, 0));

    let partial_q = |policy: &str| json!({"query": {"operation": "readPartialSettlement", "input": {"billingAccountRef": "acct-p", "invoiceRef": "inv-split", "splitPolicy": policy}}});
    let (st, before_alloc) = post_exec(
        app_p,
        cs,
        sv,
        tenant,
        SELLER_P,
        "execution-queries",
        "execution.host.query.v1",
        None,
        partial_q("allow_per_line"),
    )
    .await?;
    assert_eq!(
        (
            st,
            before_alloc["result"]["issuanceAllowed"].as_bool(),
            before_alloc["result"]["reason"].as_str()
        ),
        (200, Some(false), Some("missing_allocation_basis"))
    );

    accepted(
        &PgFinancialRunner::new(store.clone(), ReceivableHandler::<Allocate>::new(at))
            .dispatch(
                fin_p,
                "alc-sa",
                prepare_command(
                    id("cmd", 152)?,
                    &Allocate {
                        billing_account_ref: "acct-p".into(),
                        obligation_ref: "obl-sa".into(),
                        allocation_ref: "alc-sa".into(),
                        money: rub(12_000)?,
                        cause: "z54".into(),
                        source: AllocationSource::Payment {
                            source_authority: "remote-billium".into(),
                            operation_ref: "op-split".into(),
                        },
                    },
                )?,
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    let inv_s = store
        .execute(
            scope_p,
            ReadInvoice {
                account: "acct-p".into(),
                reference: "inv-split".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        (inv_s.status.as_str(), inv_s.open.minor),
        ("partially_paid", 19_500)
    );
    let (_, split_ok) = post_exec(
        app_p,
        cs,
        sv,
        tenant,
        SELLER_P,
        "execution-queries",
        "execution.host.query.v1",
        None,
        partial_q("allow_per_line"),
    )
    .await?;
    assert_eq!(
        (
            split_ok["result"]["issuanceAllowed"].as_bool(),
            split_ok["result"]["eligibleLines"].clone(),
            split_ok["result"]["waitingLines"].clone(),
            split_ok["result"]["invoiceRemaining"]["minor"].as_str()
        ),
        (
            Some(true),
            json!(["obl-sa"]),
            json!(["obl-sb"]),
            Some("19500")
        )
    );
    let (_, full_wait) = post_exec(
        app_p,
        cs,
        sv,
        tenant,
        SELLER_P,
        "execution-queries",
        "execution.host.query.v1",
        None,
        partial_q("require_full_invoice"),
    )
    .await?;
    assert_eq!(
        (
            full_wait["result"]["issuanceAllowed"].as_bool(),
            full_wait["result"]["waitingLines"].clone(),
            full_wait["result"]["reason"].as_str()
        ),
        (
            Some(false),
            json!(["obl-sa", "obl-sb"]),
            Some("full_payment_required")
        )
    );
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "test PG19 restart assertion helper"
)]
pub(super) async fn check_restart_history(
    pg: &TestPg19,
    fx: &super::support::Fixture,
    scope_p: TenantScope,
    fin_p: FinancialContext,
    provider: &Arc<VerifyingProvider>,
    cs: &Ed25519Signer,
    sv: &Ed25519Verifier,
    tenant: &str,
) -> Res {
    pg.restart()?;
    let (_, store_r) = fx.connect().await?;
    let mut tx = store_r.begin_read(&scope_p).await?;
    let q8_effects: (i64, i64) = sqlx::query_as(
        "SELECT count(*), coalesce(sum(c.actual_minor),0)::bigint
         FROM billium_execution_cash_effect c JOIN billium_execution_attempt a ON a.id=c.attempt_ref
         WHERE a.operation_ref='op-q8'",
    )
    .fetch_one(tx.conn())
    .await?;
    let auth_effects: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM billium_execution_cash_effect c
         JOIN billium_execution_attempt a ON a.id=c.attempt_ref WHERE a.operation_ref='op-auth'",
    )
    .fetch_one(tx.conn())
    .await?;
    let split_effects: (i64, i64) = sqlx::query_as(
        "SELECT count(*), coalesce(sum(c.actual_minor),0)::bigint
         FROM billium_execution_cash_effect c JOIN billium_execution_attempt a ON a.id=c.attempt_ref
         WHERE a.operation_ref='op-split'",
    )
    .fetch_one(tx.conn())
    .await?;
    let q8_obs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM billium_outbox_event
         WHERE type='payment.observation.v1' AND payload::jsonb->>'operationRef'='op-q8'",
    )
    .fetch_one(tx.conn())
    .await?;
    let q_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM billium_execution_callback_quarantine")
            .fetch_one(tx.conn())
            .await?;
    tx.commit().await?;
    assert_eq!(
        (q8_effects, auth_effects, split_effects, q8_obs, q_count),
        ((1, 31_500), 0, (1, 12_000), 1, 11)
    );
    let exec_rb = PgExecution::new(store_r.clone(), None)
        .with_driver(provider.clone())
        .with_callback_verifier(provider.clone())
        .with_allowed_methods(vec!["card".into(), "sbp".into()]);
    let app_rb = make_router(
        store_r,
        scope_p,
        exec_rb,
        ExecutionContext::new(fin_p, NS, false)?,
        41,
        42,
    )?;
    let (st, q8_view) = post_exec(
        &app_rb,
        cs,
        sv,
        tenant,
        SELLER_P,
        "execution-queries",
        "execution.host.query.v1",
        None,
        json!({"query": {"operation": "readInvoicePayment", "input": {"billingAccountRef": "acct-p", "invoiceRef": "inv-q8"}}}),
    )
    .await?;
    assert_eq!(
        (st, q8_view["result"]["reconciliationRequired"].as_bool()),
        (200, Some(true))
    );
    let reasons: Vec<&str> = q8_view["result"]["quarantinedCallbacks"]
        .as_array()
        .ok_or("missing quarantinedCallbacks")?
        .iter()
        .filter_map(|v| v["reason"].as_str())
        .collect();
    for want in [
        "signature_invalid",
        "amount_mismatch",
        "environment_mismatch",
        "seller_mismatch",
        "currency_mismatch",
        "order_mismatch",
        "invoice_mismatch",
        "attempt_mismatch",
        "payer_mismatch",
        "capture_required",
    ] {
        assert!(
            reasons.contains(&want),
            "missing quarantine reason {want} in {reasons:?}"
        );
    }
    assert!(
        !q8_view["result"]["verifiedResponses"]
            .as_array()
            .ok_or("missing verifiedResponses")?
            .is_empty()
    );
    Ok(())
}
