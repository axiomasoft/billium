#![cfg(test)]

//! | Pinned Billium source | Expected behavior |
//! |---|---|
//! | a3910f4 CaptureVoidCapacityTest, RefundCapacityTest | Capture 50 of 100 RUB minor units, refund only confirmed capture. |
use super::{command, fixture};
use billium_core::{Money, ProblemCode};
use billium_execution::{
    DispatchPayment, PaymentAction, PaymentAttempt, PaymentDriver, ProviderOperation,
    ProviderOutcome, Reservation,
};
use billium_ports::{CommandBus, PortFuture};
use billium_store_pg::{ExecutionContext, FinancialContext, PgExecution};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Driver(Mutex<Vec<PaymentAttempt>>);
impl PaymentDriver<FinancialContext> for Driver {
    fn perform<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        attempt: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        Box::pin(async move {
            self.0.lock().unwrap().push(attempt.clone());
            if attempt.operation.action == PaymentAction::Capture {
                return Err(ProblemCode::LookupUnavailable.into());
            }
            Ok(ProviderOutcome::Confirmed)
        })
    }
    fn find<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        attempt: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        Box::pin(async move {
            assert_eq!(self.0.lock().unwrap().last(), Some(attempt));
            Ok(ProviderOutcome::Confirmed)
        })
    }
}

pub(super) async fn partial_capture(
    service: PgExecution,
    fixture: &super::support::Fixture,
    scope: &billium_store_pg::TenantScope,
    ctx: &ExecutionContext,
    root: Reservation,
) -> Result<(), Box<dyn std::error::Error>> {
    let driver = Arc::new(Driver::default());
    let service = service.with_driver(driver.clone());
    let send = |n, action, name: &str, minor| {
        let input = ProviderOperation {
            reservation_ref: root.reservation_ref.clone(),
            action,
            operation_ref: name.into(),
            money: Money::new(minor, root.intent.money.currency),
        };
        DispatchPayment {
            command: command(n, input),
            outcome_id: fixture::id(n + 100).unwrap(),
        }
    };
    // Keep an independent writer ahead of this attempt until its short
    // lease expires. Neither a provider call nor a durable claim may survive.
    let (_, gate) = fixture.connect().await?;
    let mut locked = gate.begin_write(scope).await?;
    let deadline: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp()+interval '300 milliseconds') AT TIME ZONE 'UTC',
             'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM billium_execution_capacity WHERE namespace='checkout' FOR UPDATE",
    )
    .fetch_one(locked.conn())
    .await?;
    let mut lease = root.admission.clone();
    lease.expires_at = deadline.parse()?;
    let short = PgExecution::new(
        fixture.connect().await?.1,
        Some(Arc::new(super::QualifiedHost(lease))),
    )
    .with_driver(driver.clone());
    let request = send(30, PaymentAction::Authorize, "root-a", 100);
    let (attempt, release) = tokio::join!(short.dispatch(ctx, "expiring", request), async {
        sqlx::query("SELECT pg_sleep_until($1::text::timestamptz)")
            .bind(deadline)
            .execute(locked.conn())
            .await?;
        locked.commit().await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    });
    release?;
    assert_eq!(attempt.unwrap_err().code(), ProblemCode::RecoveryRequired);
    assert!(driver.0.lock().unwrap().is_empty());
    let mut read = gate.begin_read(scope).await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM billium_execution_attempt")
        .fetch_one(read.conn())
        .await?;
    read.commit().await?;
    assert_eq!(count, 0);

    let run = |key, request| service.dispatch(ctx, key, request);
    let auth = run("auth", send(10, PaymentAction::Authorize, "root-a", 100))
        .await
        .map_err(|p| p.title)?;
    fixture::accepted(&auth)?;
    assert_eq!(
        run("capture", send(11, PaymentAction::Capture, "capture-a", 50))
            .await
            .unwrap_err()
            .code(),
        ProblemCode::LookupUnavailable
    );
    let refused = run("premature", send(12, PaymentAction::Refund, "refund-a", 1))
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        fixture::accepted(&refused).unwrap_err(),
        ProblemCode::RefundCapacityExceeded
    );
    billium_testkit::TestPg19::shared()?.restart()?;
    let recovery = PgExecution::new(fixture.connect().await?.1, None).with_driver(driver.clone());
    let capture = recovery
        .dispatch(
            ctx,
            "capture",
            send(13, PaymentAction::Capture, "capture-a", 50),
        )
        .await
        .map_err(|p| p.title)?;
    fixture::accepted(&capture)?;
    let refused = run("excess", send(14, PaymentAction::Refund, "refund-b", 51))
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        fixture::accepted(&refused).unwrap_err(),
        ProblemCode::RefundCapacityExceeded
    );
    let refund = run("refund", send(15, PaymentAction::Refund, "refund-c", 50))
        .await
        .map_err(|p| p.title)?;
    fixture::accepted(&refund)?;
    let replay = run("refund", send(16, PaymentAction::Refund, "refund-c", 50))
        .await
        .map_err(|p| p.title)?;
    assert!(replay.replayed);
    assert_eq!((refund.id, refund.result), (replay.id, replay.result));
    let refused = run("last", send(17, PaymentAction::Refund, "refund-d", 1))
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        fixture::accepted(&refused).unwrap_err(),
        ProblemCode::RefundCapacityExceeded
    );
    assert_eq!(driver.0.lock().unwrap().len(), 3);
    Ok(())
}
