#![cfg(test)]
//! Real callback lifecycle and independent exceptional accounting facts.

use billium_core::{Money, ProblemCode};
use billium_execution::{
    ArchivedCallback, CallbackVerifier, DispatchPayment, MerchantRevision, PaymentAction,
    PaymentAttempt, PaymentDriver, ProviderOperation, ProviderOutcome, ReduceCallback,
    RegisterMerchant, Reservation, VerifiedCharge,
};
use billium_platform::JsonObject;
use billium_ports::{CommandBus, PortFuture};
use billium_store_pg::{ExecutionContext, FinancialContext, PgExecution};
use execution_fixture::{QualifiedHost, command, installation};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    error::Error,
    sync::{Arc, Mutex},
};

#[path = "support/active_session.rs"]
mod active_session;
#[path = "support/execution.rs"]
mod execution_fixture;
#[path = "support/receivables.rs"]
mod fixture;
use fixture as ledger_fixture;
#[path = "support/ledger.rs"]
mod ledger;
mod support;

#[path = "callback_states/accounting.rs"]
mod accounting;
#[path = "support/callback_states.rs"]
mod lifecycle;
use lifecycle::{Provider, Snapshot, reduce, start};

#[tokio::test]
async fn partial_effects_late_refunds_and_noncash_exposure_survive_restart()
-> Result<(), Box<dyn Error>> {
    let pg = billium_testkit::TestPg19::shared()?;
    let (fixture, store, scope, operator, writer, intent, lease) = installation(pg).await?;
    let tax =
        JsonObject::encode(&json!({"taxabilityClass":"STANDARD_TAXABLE","priceIncludesVat":true}))?;
    let store = store.with_accounting_export(scope.clone(), tax.clone())?;
    let ledger = ledger::Ledger {
        store: store.clone(),
        ctx: fixture::context(&scope)?,
        at: command(1, ()).at,
    };
    fixture::accepted(
        &ledger
            .dispatch(
                100,
                "obligation",
                &billium_ledger::RecordObligation {
                    billing_account_ref: "account-a".into(),
                    obligation_ref: "debt-a".into(),
                    basis_ref: "basis-a".into(),
                    customer_ref: "buyer-a".into(),
                    component_ref: "line".into(),
                    money: intent.money,
                    terms_digest: format!("sha256:{}", "ab".repeat(32)),
                    price_version_ref: None,
                    tax_snapshot_ref: None,
                    due_policy: None,
                },
            )
            .await?,
    )?;
    fixture::accepted(
        &ledger
            .dispatch(
                101,
                "settlement",
                &billium_ledger::DeclareSettlementIntent {
                    billing_account_ref: "account-a".into(),
                    business_intent_ref: intent.intent_ref.clone(),
                    currency: intent.money.currency,
                    obligation_refs: vec!["debt-a".into()],
                    policy_version: "pro_rata_open/1".into(),
                },
            )
            .await?,
    )?;
    let host = Arc::new(QualifiedHost(lease.clone()));
    let provider = Arc::new(Provider::default());
    let execution = PgExecution::new(store.clone(), Some(host.clone()))
        .with_driver(provider.clone())
        .with_callback_verifier(provider.clone());
    fixture::accepted(
        &execution
            .dispatch(
                &operator,
                "merchant",
                command(
                    1,
                    RegisterMerchant {
                        previous_revision_ref: None,
                        merchant: lease.merchant,
                        capacity: intent.money,
                    },
                ),
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    let reserved = execution
        .dispatch(&writer, "reserve", command(2, intent.clone()))
        .await
        .map_err(|problem| problem.title)?;
    let root: Reservation = fixture::accepted(&reserved)?.decode()?;
    start(
        &execution,
        &writer,
        &root,
        10,
        "root-a",
        PaymentAction::Execute,
        100,
    )
    .await?;
    let (pending, pending_work) = reduce(
        &execution,
        &writer,
        &provider,
        20,
        Snapshot {
            operation: "root-a",
            state: "pending",
            revision: 1,
            amount: 0,
            captured: 0,
            refunded: 0,
        },
    )
    .await?;
    assert_eq!(pending["state"], "pending");
    assert_eq!(pending["requested"]["amount"], "1.00");
    let (unknown, _) = reduce(
        &execution,
        &writer,
        &provider,
        22,
        Snapshot {
            operation: "root-a",
            state: "unknown",
            revision: 2,
            amount: 0,
            captured: 0,
            refunded: 0,
        },
    )
    .await?;
    assert_eq!(unknown["state"], "accepted-unknown");
    let mut tx = store.begin_read(&scope).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM billium_execution_cash_effect")
            .fetch_one(tx.conn())
            .await?,
        0
    );
    tx.commit().await?;
    let (success, _) = reduce(
        &execution,
        &writer,
        &provider,
        24,
        Snapshot {
            operation: "root-a",
            state: "succeeded",
            revision: 3,
            amount: 80,
            captured: 80,
            refunded: 0,
        },
    )
    .await?;
    assert_eq!(success["capturedTotal"]["amount"], "0.80");
    assert_eq!(success["requested"]["amount"], "1.00");
    let stale = execution
        .dispatch(&writer, "stale-pending", command(26, pending_work))
        .await
        .map_err(|problem| problem.title)?;
    assert_eq!(fixture::accepted(&stale)?.decode::<Value>()?, success);
    let mut tx = store.begin_read(&scope).await?;
    let actual: (i64, i64) = sqlx::query_as(
        "SELECT a.actual_minor,c.held_minor FROM billium_execution_attempt a
        CROSS JOIN billium_execution_capacity c WHERE a.operation_ref='root-a'",
    )
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(actual, (80, 80));
    tx.commit().await?;
    start(
        &execution,
        &writer,
        &root,
        30,
        "refund-first",
        PaymentAction::Refund,
        70,
    )
    .await?;
    let (failed, _) = reduce(
        &execution,
        &writer,
        &provider,
        32,
        Snapshot {
            operation: "refund-first",
            state: "failed",
            revision: 4,
            amount: 0,
            captured: 80,
            refunded: 0,
        },
    )
    .await?;
    assert_eq!(failed["state"], "failed-terminal");
    assert_eq!(failed["capturedTotal"]["amount"], "0.00");
    start(
        &execution,
        &writer,
        &root,
        40,
        "refund-replacement",
        PaymentAction::Refund,
        70,
    )
    .await?;
    reduce(
        &execution,
        &writer,
        &provider,
        42,
        Snapshot {
            operation: "refund-replacement",
            state: "succeeded",
            revision: 5,
            amount: 70,
            captured: 80,
            refunded: 70,
        },
    )
    .await?;
    drop(execution);
    let (_, restarted) = fixture.connect().await?;
    let restarted = restarted.with_accounting_export(scope.clone(), tax)?;
    let execution = PgExecution::new(restarted.clone(), Some(host))
        .with_driver(provider.clone())
        .with_callback_verifier(provider.clone());
    let (late, work) = reduce(
        &execution,
        &writer,
        &provider,
        50,
        Snapshot {
            operation: "refund-first",
            state: "succeeded",
            revision: 6,
            amount: 70,
            captured: 80,
            refunded: 140,
        },
    )
    .await?;
    assert_eq!(late["discrepancy"]["kind"], "over_refund");
    let (first, second) = tokio::join!(
        execution.dispatch(&writer, "late-replay-a", command(52, work.clone())),
        execution.dispatch(&writer, "late-replay-b", command(53, work))
    );
    for result in [first, second] {
        assert_eq!(
            fixture::accepted(&result.map_err(|problem| problem.title)?)?.decode::<Value>()?,
            late
        );
    }
    let mut tx = restarted.begin_read(&scope).await?;
    let effects: Vec<(String, i64)> = sqlx::query_as(
        "SELECT a.action,c.actual_minor FROM billium_execution_cash_effect c
        JOIN billium_execution_attempt a ON a.id=c.attempt_ref ORDER BY a.operation_ref",
    )
    .fetch_all(tx.conn())
    .await?;
    assert_eq!(
        effects,
        vec![
            ("refund".into(), 70),
            ("refund".into(), 70),
            ("execute".into(), 80)
        ]
    );
    let facts: Vec<(String,String)> = sqlx::query_as("SELECT fact_type,convert_from(envelope,'UTF8')::jsonb->'money'->>'amount'
        FROM billium_accounting_fact WHERE fact_type IN ('payment.captured','refund.succeeded','exposure.over_refund') ORDER BY cursor_seq")
        .fetch_all(tx.conn()).await?;
    assert_eq!(
        facts,
        vec![
            ("payment.captured".into(), "0.80".into()),
            ("refund.succeeded".into(), "0.70".into()),
            ("refund.succeeded".into(), "0.70".into()),
            ("exposure.over_refund".into(), "0.60".into())
        ]
    );
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT financial_hold FROM billium_execution_capacity")
            .fetch_one(tx.conn())
            .await?
    );
    tx.commit().await?;
    let result = execution
        .dispatch(
            &writer,
            "blocked-refund",
            DispatchPayment {
                command: command(
                    60,
                    ProviderOperation {
                        reservation_ref: root.reservation_ref.clone(),
                        operation_ref: "blocked-refund".into(),
                        action: PaymentAction::Refund,
                        money: Money::new(1, intent.money.currency),
                    },
                ),
                outcome_id: fixture::id(61)?,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(result.code(), ProblemCode::RecoveryRequired);
    lifecycle::fiscal_provenance(restarted.clone(), &operator).await?;
    let mut tx = restarted.begin_read(&scope).await?;
    let frontier: String = sqlx::query_scalar("SELECT evidence_ref FROM billium_execution_callback_material ORDER BY provider_revision DESC LIMIT 1")
        .fetch_one(tx.conn()).await?;
    tx.commit().await?;
    let mut resolution = billium_execution::ResolveExecutionHold {
        resolution_ref: "investigation-one".into(),
        evidence_ref: "operator-proof".into(),
        material_refs: vec![billium_core::PrefixedUlid::parse(&frontier)?],
        acknowledge_exceptional: false,
    };
    assert_eq!(
        execution
            .dispatch(&writer, "unauthorized", command(62, resolution.clone()))
            .await
            .unwrap_err()
            .code(),
        ProblemCode::AuthDenied
    );
    let refused = execution
        .dispatch(&operator, "unacknowledged", command(63, resolution.clone()))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ProblemCode::RecoveryRequired);
    resolution.acknowledge_exceptional = true;
    let original_refs = resolution.material_refs.clone();
    resolution.material_refs = vec![fixture::id(99)?];
    let stale = execution
        .dispatch(&operator, "stale-proof", command(64, resolution.clone()))
        .await
        .map_err(|problem| problem.title)?;
    assert!(matches!(
        stale.result,
        billium_platform::ReceiptResult::Refused(_)
    ));
    resolution.material_refs = original_refs;
    let resolved = execution
        .dispatch(&operator, "resolve", command(65, resolution.clone()))
        .await
        .map_err(|problem| format!("resolve {}", problem.title))?;
    let repeated = execution
        .dispatch(&operator, "resolve-again", command(66, resolution))
        .await
        .map_err(|problem| format!("replay {}", problem.title))?;
    assert_eq!(
        fixture::accepted(&resolved).expect("resolved"),
        fixture::accepted(&repeated).expect("replayed")
    );
    let mut tx = restarted.begin_read(&scope).await?;
    let hold: (bool, i64) =
        sqlx::query_as("SELECT financial_hold,held_minor FROM billium_execution_capacity")
            .fetch_one(tx.conn())
            .await?;
    assert_eq!(hold, (false, 80));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM billium_execution_hold_resolution")
            .fetch_one(tx.conn())
            .await?,
        1
    );
    tx.commit().await?;
    let foreign = billium_store_pg::TenantScope::new(
        "ten_01J00000000000000000000009",
        "inst",
        "seller-a",
        "test",
    )?;
    let mut tx = restarted.begin_read(&foreign).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM billium_execution_hold_resolution")
            .fetch_one(tx.conn())
            .await?,
        0
    );
    tx.commit().await?;
    accounting::rotate_driver(pg, &fixture, &ledger, &operator, &writer, root, provider).await
}
