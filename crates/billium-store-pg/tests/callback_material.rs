#![cfg(test)]

//! Pinned donor MaterialRules and OutcomeEmitter scenarios through persisted callback reduction.

use billium_core::{Money, ProblemCode};
use billium_execution::{
    ArchivedCallback, CallbackVerifier, DispatchPayment, MerchantRevision, PaymentAction,
    PaymentAttempt, PaymentDriver, ProviderOperation, ProviderOutcome, ReduceCallback,
    RegisterMerchant, Reservation, VerifiedCharge,
};
use billium_platform::JsonObject;
use billium_ports::{CommandBus, PortFuture, SemanticQuery};
use billium_store_pg::{FinancialContext, PgExecution};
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
#[path = "support/foreign_scopes.rs"]
mod isolation;
#[path = "support/ledger.rs"]
mod ledger;
mod support;

#[derive(Default)]
struct Provider {
    archive: Mutex<BTreeMap<String, VerifiedCharge>>,
}

impl PaymentDriver<FinancialContext> for Provider {
    fn perform<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        attempt: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        Box::pin(async move {
            if attempt.operation.operation_ref == "refund-b" {
                Ok(ProviderOutcome::Confirmed)
            } else {
                Err(ProblemCode::LookupUnavailable.into())
            }
        })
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

impl CallbackVerifier<FinancialContext> for Provider {
    fn verify_charge<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a MerchantRevision,
        evidence: &'a ArchivedCallback,
    ) -> PortFuture<'a, VerifiedCharge> {
        Box::pin(async move {
            self.archive
                .lock()
                .unwrap()
                .get(&evidence.secure_payload_ref)
                .cloned()
                .ok_or_else(|| ProblemCode::ReferenceUnknown.into())
        })
    }
}

fn evidence(
    provider: &Provider,
    operation: &str,
    action: &str,
    amount: i64,
    revision: i64,
    captured: i64,
    refunded: i64,
) -> ArchivedCallback {
    let money = |minor: i64| json!({"minor":minor.to_string(),"currency":"RUB"});
    let event = format!("event-{operation}-{revision}");
    let body = json!({"providerEventId":event,"stableEffectId":format!("cash-{operation}"),
        "operationRef":operation,"merchantAccountRef":"account-a","money":money(amount),
        "observedAt":"2026-11-17T00:00:00Z","material":{"state":"succeeded","action":action,
        "providerRevision":revision.to_string(),"authorizedTotal":money(100),
        "capturedTotal":money(captured),"refundedTotal":money(refunded),"voidedTotal":money(0)}});
    let archive_ref = format!("{event}-{captured}-{refunded}");
    provider.archive.lock().unwrap().insert(
        archive_ref.clone(),
        JsonObject::encode(&body).unwrap().decode().unwrap(),
    );
    ArchivedCallback {
        merchant_revision_ref: "merchant-a".into(),
        secure_payload_ref: archive_ref,
        payload_digest: format!("sha256:{}", "ab".repeat(32)),
        provider_event_id: event,
    }
}

#[tokio::test]
async fn child_effects_cumulative_revisions_and_new_lineage_are_durable()
-> Result<(), Box<dyn Error>> {
    let pg = billium_testkit::TestPg19::shared()?;
    let (fixture, store, scope, operator, mut writer, intent, lease) = installation(pg).await?;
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
    let mut observations = Vec::new();
    for (number, name, action, minor, revision, captured, refunded) in [
        (10, "root-a", PaymentAction::Authorize, 100, 1, 0, 0),
        (20, "capture-a", PaymentAction::Capture, 40, 3, 100, 0),
        (30, "capture-b", PaymentAction::Capture, 60, 2, 60, 0),
        (40, "refund-a", PaymentAction::Refund, 30, 4, 100, 30),
    ] {
        let receipt = execution
            .dispatch(
                &writer,
                name,
                DispatchPayment {
                    command: command(
                        number,
                        ProviderOperation {
                            reservation_ref: root.reservation_ref.clone(),
                            operation_ref: name.into(),
                            action,
                            money: Money::new(minor, intent.money.currency),
                        },
                    ),
                    outcome_id: fixture::id(number + 1)?,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(receipt.code(), ProblemCode::LookupUnavailable);
        let action: Value = serde_json::to_value(action)?;
        let frame = evidence(
            &provider,
            name,
            action.as_str().unwrap(),
            minor,
            revision,
            captured,
            refunded,
        );
        let custody = execution
            .dispatch(&writer, name, command(number + 2, frame.clone()))
            .await
            .map_err(|problem| problem.title)?;
        let work: ReduceCallback = fixture::accepted(&custody)?.decode()?;
        let receipt = execution
            .dispatch(&writer, name, command(number + 3, work.clone()))
            .await
            .map_err(|problem| problem.title)?;
        let body: Value = fixture::accepted(&receipt)?.decode()?;
        if action == "capture" {
            assert_eq!(body["schema"], "payment.effect.outcome.v1");
            assert_eq!(body["originalOperationRef"], "root-a");
            assert_eq!(
                body["money"]["amount"],
                if minor == 40 { "0.40" } else { "0.60" }
            );
        } else {
            observations.push(body);
        }
        let first_key = format!("{name}-duplicate-a");
        let second_key = format!("{name}-duplicate-b");
        let (first, second) = tokio::join!(
            execution.dispatch(&writer, &first_key, command(number + 4, work.clone())),
            execution.dispatch(&writer, &second_key, command(number + 5, work)),
        );
        assert_eq!(
            fixture::accepted(&first.map_err(|problem| problem.title)?)?,
            fixture::accepted(&receipt)?
        );
        assert_eq!(
            fixture::accepted(&second.map_err(|problem| problem.title)?)?,
            fixture::accepted(&receipt)?
        );
    }
    assert_eq!(observations[0]["sourceSequence"], 1);
    assert_eq!(observations[0]["capturedTotal"]["amount"], "0.00");
    assert_eq!(observations[1]["sourceSequence"], 2);
    assert_eq!(observations[1]["operationKind"], "refund");
    assert_eq!(observations[1]["originalPaymentRef"], "root-a");
    assert_eq!(observations[1]["capturedTotal"]["amount"], "0.30");
    assert_eq!(observations[1]["refundedTotal"]["amount"], "0.00");

    let confirmed = execution
        .dispatch(
            &writer,
            "refund-b",
            DispatchPayment {
                command: command(
                    46,
                    ProviderOperation {
                        reservation_ref: root.reservation_ref.clone(),
                        operation_ref: "refund-b".into(),
                        action: PaymentAction::Refund,
                        money: Money::new(20, intent.money.currency),
                    },
                ),
                outcome_id: fixture::id(47)?,
            },
        )
        .await
        .map_err(|problem| problem.title)?;
    fixture::accepted(&confirmed)?;
    pg.restart()?;
    let restarted = fixture
        .connect()
        .await?
        .1
        .with_accounting_export(scope.clone(), tax)?;
    let execution = PgExecution::new(restarted, Some(host))
        .with_driver(provider.clone())
        .with_callback_verifier(provider.clone());
    let frame = evidence(&provider, "root-a", "authorize", 100, 5, 99, 30);
    let custody = execution
        .dispatch(&writer, "contradicts-confirmed", command(58, frame))
        .await
        .map_err(|problem| problem.title)?;
    let work: ReduceCallback = fixture::accepted(&custody)?.decode()?;
    let refused = execution
        .dispatch(&writer, "contradicts-confirmed", command(59, work))
        .await
        .map_err(|problem| problem.title)?;
    assert_eq!(
        fixture::accepted(&refused).unwrap_err(),
        ProblemCode::ObservationConflict
    );
    let frame = evidence(&provider, "root-a", "authorize", 100, 5, 100, 50);
    let custody = execution
        .dispatch(&writer, "root-revision", command(60, frame))
        .await
        .map_err(|problem| problem.title)?;
    let work: ReduceCallback = fixture::accepted(&custody)?.decode()?;
    let receipt = execution
        .dispatch(&writer, "root-revision", command(61, work))
        .await
        .map_err(|problem| problem.title)?;
    let updated: Value = fixture::accepted(&receipt)?.decode()?;
    assert_eq!(updated["operationRevision"], 2);
    assert_eq!(updated["sourceSequence"], 3);
    assert_eq!(updated["capturedTotal"]["amount"], "1.00");
    assert_eq!(updated["refundedTotal"]["amount"], "0.50");
    {
        use sqlx::Connection;
        let mut owner = sqlx::PgConnection::connect(&pg.admin_url()).await?;
        sqlx::query("UPDATE billing_test.billium_financial_session SET state='sealed',sealed_at='2026-11-18T00:00:00Z' WHERE epoch=1")
            .execute(&mut owner)
            .await?;
        sqlx::query(
            "INSERT INTO billing_test.billium_financial_session
            (id,tenant_id,installation_ref,epoch,external_owner_session_ref,deployment_generation,
             external_attachment_generation,authority_epoch,state)
            VALUES ('ses_01J00000000000000000000001',$1,'inst',2,'owner-1',2,1,1,'recovery')",
        )
        .bind(support::TENANT)
        .execute(&mut owner)
        .await?;
        sqlx::query("UPDATE billing_test.billium_financial_session SET state='active',activation_certificate_ref='certificate:2' WHERE epoch=2")
            .execute(&mut owner).await?;
    }
    let mut next_context = fixture::context(&scope)?;
    next_context.session.as_mut().unwrap().deployment_generation = 2;
    next_context.session.as_mut().unwrap().epoch = 2;
    next_context.session.as_mut().unwrap().certificate = "certificate:2".into();
    writer = billium_store_pg::ExecutionContext::new(next_context, "checkout", false)?;
    let frame = evidence(&provider, "root-a", "authorize", 100, 6, 100, 55);
    let custody = execution
        .dispatch(&writer, "lineage", command(62, frame))
        .await
        .map_err(|problem| problem.title)?;
    let work: ReduceCallback = fixture::accepted(&custody)?.decode()?;
    let receipt = execution
        .dispatch(&writer, "lineage", command(63, work))
        .await
        .map_err(|problem| problem.title)?;
    let updated: Value = fixture::accepted(&receipt)?.decode()?;
    assert_eq!(updated["operationRevision"], 3);
    assert_eq!(updated["sourceSequence"], 1);
    assert_ne!(updated["sourceLineage"], observations[0]["sourceLineage"]);
    assert_ne!(updated["partitionRef"], observations[0]["partitionRef"]);
    for (number, revision, captured, refunded, accepted) in [
        (70, 1, 0, 0, true),
        (72, 7, 100, 55, true),
        (80, 6, 100, 54, false),
        (90, 8, 99, 55, false),
    ] {
        let frame = evidence(
            &provider,
            "root-a",
            "authorize",
            100,
            revision,
            captured,
            refunded,
        );
        let custody = execution
            .dispatch(&writer, &number.to_string(), command(number, frame))
            .await
            .map_err(|problem| problem.title)?;
        let work: ReduceCallback = fixture::accepted(&custody)?.decode()?;
        let receipt = execution
            .dispatch(
                &writer,
                &number.to_string(),
                command(number + 1, work.clone()),
            )
            .await
            .map_err(|problem| problem.title)?;
        if accepted {
            assert_eq!(fixture::accepted(&receipt)?.decode::<Value>()?, updated);
        } else {
            assert_eq!(
                fixture::accepted(&receipt).unwrap_err(),
                ProblemCode::ObservationConflict
            );
        }
        assert!(execution.execute(&writer, work).await.is_ok());
    }
    let frame = evidence(&provider, "capture-a", "capture", 40, 8, 100, 55);
    let custody = execution
        .dispatch(&writer, "capture-revision", command(94, frame))
        .await
        .map_err(|problem| problem.title)?;
    let work: ReduceCallback = fixture::accepted(&custody)?.decode()?;
    let receipt = execution
        .dispatch(&writer, "capture-revision", command(95, work))
        .await
        .map_err(|problem| problem.title)?;
    fixture::accepted(&receipt)?;
    let mut tx = store.begin_read(&scope).await?;
    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_execution_cash_effect),
        (SELECT count(*) FROM billium_execution_callback_material),
        (SELECT count(*) FROM billium_outbox_event WHERE type='payment.observation.v1'),
        (SELECT count(*) FROM billium_outbox_event WHERE type='payment.effect.outcome.v1')",
    )
    .fetch_one(tx.conn())
    .await?;
    let facts: Vec<(String, String, Option<String>, Vec<u8>)> = sqlx::query_as(
        "SELECT fact_type,source_fact_ref,original_fact_ref,envelope FROM billium_accounting_fact ORDER BY cursor_seq",
    ).fetch_all(tx.conn()).await?;
    tx.commit().await?;
    assert_eq!(counts, (3, 8, 4, 3));
    assert_eq!(facts.len(), 3);
    for (fact, kind, amount) in [
        (&facts[0], "payment.captured", "0.40"),
        (&facts[1], "payment.captured", "0.60"),
        (&facts[2], "refund.succeeded", "0.30"),
    ] {
        assert_eq!(fact.0, kind);
        let body: Value = serde_json::from_slice(&fact.3)?;
        assert_eq!(body["money"]["amount"], amount);
        assert_eq!(body["buyerPartyRef"], "buyer-a");
    }
    assert_eq!(facts[2].2.as_deref(), Some(facts[0].1.as_str()));
    for foreign in isolation::foreign_scopes(&scope)? {
        let mut tx = store.begin_read(&foreign).await?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM billium_execution_callback_material")
                .fetch_one(tx.conn())
                .await?;
        assert_eq!(count, 0);
        tx.commit().await?;
    }
    Ok(())
}
