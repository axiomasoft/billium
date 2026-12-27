use super::*;
use billium_finbridge::BackfillAccountingEvent;
use billium_testkit::TestPg19;
use sqlx::{Connection, PgConnection};

/// A second qualified driver can independently report the same merchant-local
/// identifiers and amount. Replaying a single effect must still be a no-op.
pub(super) async fn rotate_driver(
    pg: &TestPg19,
    fixture: &support::Fixture,
    ledger: &ledger::Ledger,
    operator: &ExecutionContext,
    writer: &ExecutionContext,
    root: Reservation,
    provider: Arc<Provider>,
) -> Result<(), Box<dyn Error>> {
    let store = &ledger.store;
    let scope = &ledger.ctx.scope;
    let mut lease = root.admission;
    let mut intent = root.intent;
    let previous = lease.merchant.revision_ref;
    lease.merchant.revision_ref = "merchant-b".into();
    lease.merchant.driver_ref = "driver-b".into();
    intent.operation_ref = "root-b".into();
    intent.source_context = "other-checkout".into();
    intent
        .merchant_revision_ref
        .clone_from(&lease.merchant.revision_ref);
    intent.money.minor = 80;
    let registration = RegisterMerchant {
        previous_revision_ref: Some(previous),
        merchant: lease.merchant.clone(),
        capacity: Money::new(200, intent.money.currency),
    };
    let execution = PgExecution::new(store.clone(), Some(Arc::new(QualifiedHost(lease))))
        .with_driver(provider.clone())
        .with_callback_verifier(provider.clone());
    let registered = execution
        .dispatch(operator, "rotate", command(110, registration))
        .await
        .map_err(|p| p.title)?;
    fixture::accepted(&registered)?;
    let next = execution
        .dispatch(writer, "reserve-b", command(111, intent.clone()))
        .await
        .map_err(|p| p.title)?;
    let reservation: Reservation = fixture::accepted(&next)?.decode()?;
    start(
        &execution,
        writer,
        &reservation,
        112,
        "root-b",
        PaymentAction::Execute,
        80,
    )
    .await?;
    let frame = ArchivedCallback {
        merchant_revision_ref: intent.merchant_revision_ref,
        secure_payload_ref: "archive-b".into(),
        provider_event_id: "event-b".into(),
        payload_digest: format!("sha256:{}", "ab".repeat(32)),
    };
    provider.archive(
        frame.secure_payload_ref.clone(),
        VerifiedCharge {
            provider_event_id: frame.provider_event_id.clone(),
            stable_effect_id: "cash-root-a".into(),
            operation_ref: intent.operation_ref,
            merchant_account_ref: "account-a".into(),
            environment: None,
            seller_ref: None,
            payer_ref: None,
            order_ref: None,
            invoice_ref: None,
            attempt_ref: None,
            money: intent.money,
            observed_at: command(1, ()).at,
            material: billium_execution::VerifiedMaterial {
                state: billium_execution::CallbackState::Succeeded,
                action: PaymentAction::Execute,
                provider_revision: billium_core::DecimalId::new(1)?,
                authorized_total: intent.money,
                captured_total: intent.money,
                refunded_total: Money::new(0, intent.money.currency),
                voided_total: Money::new(0, intent.money.currency),
            },
        },
    );
    let accepted = execution
        .dispatch(writer, "receive-b", command(114, frame))
        .await
        .map_err(|p| p.title)?;
    let work: ReduceCallback = fixture::accepted(&accepted)?.decode()?;
    let conflict = execution
        .dispatch(writer, "reduce-b", command(115, work.clone()))
        .await;
    assert_eq!(
        conflict
            .expect_err("the other driver is a distinct source")
            .code(),
        ProblemCode::IdempotencyConflict
    );
    let mut tx = store.begin_read(scope).await?;
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_execution_cash_effect WHERE driver_ref='driver-b'),
                (SELECT count(*) FROM billium_outbox_event WHERE receipt_id=$1),
                (SELECT count(*) FROM billium_idempotency_receipt WHERE id=$1)",
    )
    .bind(fixture::id(115)?.as_str())
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(counts, (0, 0, 0));
    tx.commit().await?;

    // Reproduce a second driver whose callback predates activation of export.
    let unprojected =
        PgExecution::new(fixture.connect().await?.1, None).with_callback_verifier(provider);
    let posted = unprojected
        .dispatch(writer, "reduce-b", command(115, work))
        .await
        .map_err(|p| p.title)?;
    fixture::accepted(&posted)?;
    let mut admin = PgConnection::connect(&pg.admin_url()).await?;
    sqlx::query("UPDATE billing_test.billium_financial_session SET state='recovery' WHERE epoch=1")
        .execute(&mut admin)
        .await?;
    for n in [25, 115, 25] {
        let event = billium_core::PrefixedUlid::from_parts("evt", 0, 0, n)?;
        let result = store
            .dispatch(
                scope,
                event.as_str(),
                BackfillAccountingEvent(event.clone()),
            )
            .await;
        if n == 25 {
            result.map_err(|p| p.title)?;
        } else {
            assert_eq!(
                result.expect_err("distinct historical source").code(),
                ProblemCode::IdempotencyConflict
            );
        }
    }
    let mut tx = store.begin_read(scope).await?;
    let totals: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_execution_cash_effect WHERE driver_ref='driver-b'),
                (SELECT count(*) FROM billium_accounting_fact),
                (SELECT sum(cash_delta)::bigint FROM billium_balance_checkpoint)",
    )
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(totals, (1, 4, -60));
    tx.commit().await?;
    Ok(())
}
