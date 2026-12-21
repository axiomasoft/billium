#![cfg(test)]
//! Exceptional voids and contradictory aggregates cannot erase actual cash capacity.
use billium_core::{Money, ProblemCode};
use billium_execution::{
    ArchivedCallback, CallbackVerifier, DispatchPayment, MerchantRevision, PaymentAction,
    PaymentAttempt, PaymentDriver, ProviderOperation, ProviderOutcome, ReduceCallback,
    RegisterMerchant, Reservation, ResolveExecutionHold, VerifiedCharge,
};
use billium_platform::JsonObject;
use billium_ports::{CommandBus, PortFuture};
use billium_store_pg::{ExecutionContext, FinancialContext, PgExecution, PgStore, TenantScope};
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
#[path = "support/callback_states.rs"]
#[expect(
    dead_code,
    reason = "Shared qualified provider and dispatch helpers; other scenarios exercise fiscal and status helpers"
)]
mod lifecycle;
mod support;
use lifecycle::{Provider, start};

struct ConfirmCancellation;

impl PaymentDriver<FinancialContext> for ConfirmCancellation {
    fn perform<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        attempt: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        assert_eq!(attempt.operation.action, PaymentAction::Cancel);
        Box::pin(async { Ok(ProviderOutcome::Confirmed) })
    }

    fn find<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        namespace: &'a str,
        attempt: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        self.perform(ctx, namespace, attempt)
    }
}

fn payment(
    root: &Reservation,
    number: u64,
    operation: &str,
    action: PaymentAction,
    minor: i64,
) -> DispatchPayment {
    DispatchPayment {
        command: command(
            number,
            ProviderOperation {
                reservation_ref: root.reservation_ref.clone(),
                operation_ref: operation.into(),
                action,
                money: Money::new(minor, root.intent.money.currency),
            },
        ),
        outcome_id: fixture::id(number + 1).unwrap(),
    }
}

struct Snapshot<'a> {
    operation: &'a str,
    action: &'a str,
    revision: i64,
    amount: i64,
    captured: i64,
    refunded: i64,
    voided: i64,
}

async fn reduce(
    service: &PgExecution,
    writer: &ExecutionContext,
    provider: &Provider,
    number: u64,
    snapshot: Snapshot<'_>,
) -> Result<Value, Box<dyn Error>> {
    let money = |minor: i64| json!({"minor":minor.to_string(),"currency":"RUB"});
    let reference = format!("evidence-{number}");
    let evidence=JsonObject::encode(&json!({"providerEventId":reference,"stableEffectId":format!("cash-{}",snapshot.operation),
        "operationRef":snapshot.operation,"merchantAccountRef":"account-a","money":money(snapshot.amount),
        "observedAt":"2026-11-17T00:00:00Z","material":{"action":snapshot.action,"state":"succeeded",
        "providerRevision":snapshot.revision.to_string(),"authorizedTotal":money(100),
        "capturedTotal":money(snapshot.captured),"refundedTotal":money(snapshot.refunded),"voidedTotal":money(snapshot.voided)}}))?.decode()?;
    provider.archive(reference.clone(), evidence);
    let receipt = service
        .dispatch(
            writer,
            &reference,
            command(
                number,
                ArchivedCallback {
                    merchant_revision_ref: "merchant-a".into(),
                    secure_payload_ref: reference.clone(),
                    payload_digest: format!("sha256:{}", "ab".repeat(32)),
                    provider_event_id: reference.clone(),
                },
            ),
        )
        .await
        .map_err(|problem| problem.title)?;
    let work: ReduceCallback = fixture::accepted(&receipt)?.decode()?;
    let result = service
        .dispatch(writer, &reference, command(number + 1, work))
        .await
        .map_err(|problem| problem.title)?;
    Ok(fixture::accepted(&result)?.decode()?)
}

async fn resolve(
    service: &PgExecution,
    store: &PgStore,
    scope: &TenantScope,
    operator: &ExecutionContext,
    number: u64,
) -> Result<(), Box<dyn Error>> {
    let mut tx = store.begin_read(scope).await?;
    let evidence:Vec<String>=sqlx::query_scalar("SELECT evidence_ref FROM (SELECT DISTINCT ON (root_ref)
        evidence_ref,root_ref FROM billium_execution_callback_material ORDER BY root_ref,provider_revision DESC,evidence_ref DESC) frontier ORDER BY evidence_ref")
        .fetch_all(tx.conn()).await?;
    tx.commit().await?;
    let mut request = ResolveExecutionHold {
        resolution_ref: format!("resolution-{number}"),
        evidence_ref: format!("investigation-{number}"),
        material_refs: evidence
            .iter()
            .map(|reference| billium_core::PrefixedUlid::parse(reference))
            .collect::<Result<_, _>>()?,
        acknowledge_exceptional: false,
    };
    let refused = service
        .dispatch(
            operator,
            &format!("unacknowledged-{number}"),
            command(number + 500, request.clone()),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ProblemCode::RecoveryRequired);
    request.acknowledge_exceptional = true;
    fixture::accepted(
        &service
            .dispatch(
                operator,
                &format!("resolve-{number}"),
                command(number, request),
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    Ok(())
}

#[tokio::test]
async fn exceptional_void_preserves_capture_floor_and_child_cash_survives_bad_totals()
-> Result<(), Box<dyn Error>> {
    let pg = billium_testkit::TestPg19::shared()?;
    let (fixture, store, scope, operator, writer, mut intent, lease) = installation(pg).await?;
    let host = Arc::new(QualifiedHost(lease.clone()));
    let provider = Arc::new(Provider::default());
    let service = PgExecution::new(store.clone(), Some(host.clone()))
        .with_driver(provider.clone())
        .with_callback_verifier(provider.clone());
    fixture::accepted(
        &service
            .dispatch(
                &operator,
                "merchant",
                command(
                    1,
                    RegisterMerchant {
                        previous_revision_ref: None,
                        merchant: lease.merchant,
                        capacity: Money::new(200, intent.money.currency),
                    },
                ),
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    // A confirmed cancellation releases the full reservation, including
    // when an unrelated discrepancy later forces a namespace-wide rebuild.
    let mut cancelled = intent.clone();
    cancelled.intent_ref = "cancelled".into();
    cancelled.operation_ref = "unsent".into();
    let claim = service
        .dispatch(&writer, "cancel-me", command(5, cancelled))
        .await
        .map_err(|problem| problem.title)?;
    let unsent: Reservation = fixture::accepted(&claim)?.decode()?;
    let cancelled = PgExecution::new(store.clone(), Some(host.clone()))
        .with_driver(Arc::new(ConfirmCancellation))
        .dispatch(
            &writer,
            "cancel",
            payment(&unsent, 6, "unsent", PaymentAction::Cancel, 100),
        )
        .await
        .map_err(|problem| problem.title)?;
    fixture::accepted(&cancelled)?;
    let reserved = service
        .dispatch(&writer, "reserve-a", command(2, intent.clone()))
        .await
        .map_err(|problem| problem.title)?;
    let first: Reservation = fixture::accepted(&reserved)?.decode()?;
    start(
        &service,
        &writer,
        &first,
        10,
        "root-a",
        PaymentAction::Authorize,
        100,
    )
    .await?;
    reduce(
        &service,
        &writer,
        &provider,
        12,
        Snapshot {
            operation: "root-a",
            action: "authorize",
            revision: 1,
            amount: 100,
            captured: 0,
            refunded: 0,
            voided: 0,
        },
    )
    .await?;
    start(
        &service,
        &writer,
        &first,
        20,
        "capture-a",
        PaymentAction::Capture,
        80,
    )
    .await?;
    reduce(
        &service,
        &writer,
        &provider,
        22,
        Snapshot {
            operation: "capture-a",
            action: "capture",
            revision: 2,
            amount: 80,
            captured: 80,
            refunded: 0,
            voided: 0,
        },
    )
    .await?;
    start(
        &service,
        &writer,
        &first,
        30,
        "void-a",
        PaymentAction::Void,
        20,
    )
    .await?;
    intent.intent_ref = "intent-b".into();
    intent.operation_ref = "capture-a".into();
    let occupied = service
        .dispatch(&writer, "occupied-root", command(8, intent.clone()))
        .await
        .unwrap_err();
    assert_eq!(occupied.code(), ProblemCode::IdempotencyConflict);
    intent.operation_ref = "root-b".into();
    let reserved = service
        .dispatch(&writer, "reserve-b", command(4, intent.clone()))
        .await
        .map_err(|problem| problem.title)?;
    let second: Reservation = fixture::accepted(&reserved)?.decode()?;
    let occupied = service
        .dispatch(
            &writer,
            "occupied-refund",
            payment(&first, 32, "root-b", PaymentAction::Refund, 1),
        )
        .await
        .unwrap_err();
    assert_eq!(occupied.code(), ProblemCode::IdempotencyConflict);
    for (number, operation, action, minor, revision, refunded) in [
        (40, "root-b", PaymentAction::Execute, 100, 1, 0),
        (50, "refund-first", PaymentAction::Refund, 40, 3, 70),
        (54, "refund-late", PaymentAction::Refund, 40, 2, 40),
        (60, "refund-second", PaymentAction::Refund, 20, 4, 80),
    ] {
        start(&service, &writer, &second, number, operation, action, minor).await?;
        let action: Value = serde_json::to_value(action)?;
        let outcome = reduce(
            &service,
            &writer,
            &provider,
            number + 2,
            Snapshot {
                operation,
                action: action.as_str().unwrap(),
                revision,
                amount: minor,
                captured: 100,
                refunded,
                voided: 0,
            },
        )
        .await?;
        if matches!(operation, "refund-late" | "refund-second") {
            assert_eq!(
                outcome["discrepancy"]["kind"],
                "known_child_effects_exceed_cumulative"
            );
        } else {
            assert!(outcome.get("discrepancy").is_none());
        }
        if operation == "refund-late" {
            // Revision 2 arrived after revision 3. Known refunds are 80, but
            // the newest cumulative amount is 70 and its payload has no alert.
            resolve(&service, &store, &scope, &operator, 58).await?;
        }
    }
    let mut tx = store.begin_read(&scope).await?;
    let totals:(i64,bool)=sqlx::query_as("SELECT (SELECT sum(c.actual_minor)::bigint FROM billium_execution_cash_effect c
        JOIN billium_execution_attempt a ON a.id=c.attempt_ref WHERE a.action='refund'),financial_hold FROM billium_execution_capacity")
        .fetch_one(tx.conn()).await?;
    assert_eq!(totals, (100, true));
    tx.commit().await?;
    let blocked = service
        .dispatch(
            &writer,
            "blocked",
            payment(&second, 70, "blocked", PaymentAction::Refund, 1),
        )
        .await
        .unwrap_err();
    assert_eq!(blocked.code(), ProblemCode::RecoveryRequired);
    resolve(&service, &store, &scope, &operator, 72).await?;
    let outcome = reduce(
        &service,
        &writer,
        &provider,
        74,
        Snapshot {
            operation: "void-a",
            action: "void",
            revision: 3,
            amount: 100,
            captured: 80,
            refunded: 0,
            voided: 100,
        },
    )
    .await?;
    assert_eq!(outcome["discrepancy"]["kind"], "over_capture");
    drop(service);
    let (_, store) = fixture.connect().await?;
    let service = PgExecution::new(store.clone(), Some(host))
        .with_driver(provider.clone())
        .with_callback_verifier(provider);
    resolve(&service, &store, &scope, &operator, 76).await?;
    let mut tx = store.begin_read(&scope).await?;
    let held: (i64, bool) =
        sqlx::query_as("SELECT held_minor,financial_hold FROM billium_execution_capacity")
            .fetch_one(tx.conn())
            .await?;
    assert_eq!(held, (180, false));
    tx.commit().await?;
    intent.intent_ref = "intent-c".into();
    intent.operation_ref = "root-c".into();
    intent.money.minor = 21;
    let refused = service
        .dispatch(&writer, "too-much", command(78, intent.clone()))
        .await
        .map_err(|problem| problem.title)?;
    assert_eq!(
        fixture::accepted(&refused).unwrap_err(),
        ProblemCode::AuthorizationCapacityExceeded
    );
    intent.money.minor = 20;
    fixture::accepted(
        &service
            .dispatch(&writer, "remaining", command(79, intent))
            .await
            .map_err(|problem| problem.title)?,
    )?;
    Ok(())
}
