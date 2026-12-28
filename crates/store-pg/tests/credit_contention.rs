//! Two obligations compete for the same last minor while each is being adjusted.
//! The PostgreSQL wait graph is the barrier. No scheduler timing is assumed.
use std::{error::Error, time::Duration};

use billium_core::{Money, ProblemCode};
use billium_ledger::{AdjustObligation, Allocate, ReverseAllocation};
use billium_platform::CommandReceipt;
use billium_testkit::TestPg19;
use sqlx::{Connection, PgConnection};

#[path = "support/active_session.rs"]
mod active_session;
#[path = "support/customer_credit.rs"]
mod customer_credit;
#[path = "support/ledger.rs"]
mod ledger;
#[path = "support/receivables.rs"]
mod ledger_fixture;
#[path = "support/lock_wait.rs"]
mod lock_wait;
mod support;

use customer_credit::{client, debt, posting, seed};
use ledger::Ledger;
use ledger_fixture::accepted;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

async fn race(
    pg: &TestPg19,
    ledger: &Ledger,
    pay: &[Allocate; 2],
    adjust: &[AdjustObligation; 2],
) -> TestResult<([CommandReceipt; 2], [CommandReceipt; 2])> {
    let mut observer = PgConnection::connect(&pg.admin_url()).await?;
    let mut barrier = ledger.store.begin_write(&ledger.ctx.scope).await?;
    sqlx::query("SELECT id FROM billium_customer_credit WHERE credit_ref='cash' FOR UPDATE")
        .fetch_one(barrier.conn())
        .await?;

    // Each allocation locks its own debt before trying to lock the shared credit.
    let first = ledger.dispatch(4, &pay[0].allocation_ref, &pay[0]);
    tokio::pin!(first);
    tokio::select! {
        result = &mut first => return Err(format!("missed credit barrier: {result:?}").into()),
        waiting = lock_wait::blocked_writer(&mut observer) => waiting?,
    }
    let corrections = async {
        lock_wait::blocked_writers(&mut observer, 2).await?;
        let release = async {
            // Both corrections must be waiting behind the allocation locks.
            lock_wait::blocked_writers(&mut observer, 4).await?;
            barrier.rollback().await?;
            Ok::<_, Box<dyn Error>>(())
        };
        let (left, right, unlocked) = tokio::join!(
            ledger.dispatch(6, &adjust[0].adjustment_ref, &adjust[0]),
            ledger.dispatch(7, &adjust[1].adjustment_ref, &adjust[1]),
            release
        );
        unlocked?;
        Ok::<_, Box<dyn Error>>([left?, right?])
    };
    let (a, b, changes) = tokio::join!(
        first,
        ledger.dispatch(5, &pay[1].allocation_ref, &pay[1]),
        corrections
    );
    Ok(([a?, b?], changes?))
}

/// A stored refusal must have no business identity, journal rows or outbox events.
async fn check(ledger: &Ledger, paid: Option<&str>, revision: i32) -> TestResult {
    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let rows: Vec<(String, i64, i64, i64, i32)> = sqlx::query_as(
        "SELECT obligation_ref, allocated_minor, adjusted_minor, open_minor, revision
         FROM billium_obligation ORDER BY obligation_ref",
    )
    .fetch_all(tx.conn())
    .await?;
    let expected = ["bill", "second"].map(|debt| {
        let placed = i64::from(paid == Some(debt));
        let open = i64::from(paid.is_none());
        (debt.to_owned(), placed, placed + open - 1, open, revision)
    });
    assert_eq!(rows, expected);
    let balances: (i64,i64) = sqlx::query_as(
        "SELECT remaining_minor, (SELECT sum(placed_minor-reversed_minor)::bigint FROM billium_allocation)
         FROM billium_customer_credit WHERE credit_ref='cash'",
    ).fetch_one(tx.conn()).await?;
    assert_eq!(balances, if paid.is_some() { (0, 1) } else { (1, 0) });

    let counts: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE outcome='refused'),
            (SELECT count(*) FROM billium_allocation),
            (SELECT count(*) FROM billium_receivable_correction),
            (SELECT count(*) FROM billium_outbox_event)
         FROM billium_idempotency_receipt",
    )
    .fetch_one(tx.conn())
    .await?;
    let changes = i64::from(revision - 1);
    // Three setup commands, two stored refusals and two accepted changes per revision.
    assert_eq!(
        counts,
        (5 + 2 * changes, 2, changes, changes, 2 + 2 * changes)
    );
    let inconsistent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM billium_idempotency_receipt r
         LEFT JOIN billium_ledger_origin b ON b.id=r.id
         LEFT JOIN billium_allocation a ON a.receipt_id=r.id
         LEFT JOIN billium_receivable_correction c ON c.receipt_id=r.id
         LEFT JOIN billium_outbox_event e ON e.receipt_id=r.id
         WHERE (r.outcome='accepted') IS DISTINCT FROM (b.id IS NOT NULL)
            OR (r.outcome='refused' AND num_nonnulls(a.id,c.receipt_id,e.id)>0)
            OR (a.id IS NOT NULL AND e.payload::jsonb IS DISTINCT FROM r.result::jsonb->'body')
            OR (c.receipt_id IS NOT NULL AND e.payload IS DISTINCT FROM c.evidence)",
    )
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(inconsistent, 0);
    tx.commit().await?;
    Ok(())
}

async fn compete(pg: &TestPg19) -> TestResult {
    let fixture = support::Fixture::install(pg).await?;
    // One scoped barrier plus four concurrent dispatches on distinct connections.
    let (_, store) = fixture.connect_with_limit(5).await?;
    let ledger = client(store, support::TENANT, 0)?;
    active_session::install_active_session(pg, &ledger.store, &ledger.ctx.scope).await?;
    seed(&ledger, 1, 1).await?;
    let currency = "RUB".parse()?;
    let second = debt("second", "contract-2", Money::new(1, currency));
    accepted(&ledger.dispatch(3, "second", &second).await?)?;
    let mut payments = [posting("left", 1)?, posting("right", 1)?];
    payments[1].obligation_ref = second.obligation_ref;
    let adjustments = payments.each_ref().map(|p| AdjustObligation {
        billing_account_ref: p.billing_account_ref.clone(),
        adjustment_ref: format!("discount-{}", p.allocation_ref),
        obligation_ref: p.obligation_ref.clone(),
        money: Money::new(-1, currency),
        cause_ref: "discount".into(),
    });

    let (paid, changed) = race(pg, &ledger, &payments, &adjustments).await?;
    let winner = usize::from(accepted(&paid[0]).is_err());
    let other = 1 - winner;
    accepted(&paid[winner])?;
    accepted(&changed[other])?;
    assert_eq!(
        accepted(&paid[other]),
        Err(ProblemCode::AllocationExceedsAvailable)
    );
    assert_eq!(
        accepted(&changed[winner]),
        Err(ProblemCode::AllocationExceedsOpen)
    );
    check(&ledger, Some(&payments[winner].obligation_ref), 2).await?;

    // Read the committed decisions from a fresh connection after the race.
    drop(ledger);
    let (_, store) = fixture.connect().await?;
    let ledger = client(store, support::TENANT, 0)?;

    // Restore both debts and the credit. Retrying refused keys now *could*
    // spend the money, so persistence of the original decisions is observable.
    let reversal = ReverseAllocation {
        billing_account_ref: "account".into(),
        reversal_ref: "restore-credit".into(),
        original_entry_ref: format!("allocation:{}", payments[winner].allocation_ref),
        cause: "correction".into(),
        remainder: None,
    };
    accepted(&ledger.dispatch(8, "restore-credit", &reversal).await?)?;
    let restore = AdjustObligation {
        billing_account_ref: "account".into(),
        adjustment_ref: "restore-debt".into(),
        obligation_ref: payments[other].obligation_ref.clone(),
        money: Money::new(1, currency),
        cause_ref: "restore".into(),
    };
    accepted(&ledger.dispatch(9, "restore-debt", &restore).await?)?;
    for i in [0, 1] {
        let n = 10 + u64::try_from(i)?;
        let p = &payments[i];
        let a = &adjustments[i];
        for (prior, replay) in [
            (&paid[i], ledger.dispatch(n, &p.allocation_ref, p).await?),
            (
                &changed[i],
                ledger.dispatch(n + 2, &a.adjustment_ref, a).await?,
            ),
        ] {
            assert!(!prior.replayed && replay.replayed);
            assert_eq!(prior.id, replay.id);
            assert_eq!(prior.result, replay.result);
        }
    }
    check(&ledger, None, 3).await?;

    // New command keys may claim the business identities discarded by rollback.
    accepted(
        &ledger
            .dispatch(14, "retry-payment", &payments[other])
            .await?,
    )?;
    accepted(
        &ledger
            .dispatch(15, "retry-discount", &adjustments[winner])
            .await?,
    )?;
    check(&ledger, Some(&payments[other].obligation_ref), 4).await
}

#[tokio::test]
async fn last_minor_is_spent_once_and_competing_discounts_replay() -> TestResult {
    let pg = TestPg19::shared()?;
    tokio::time::timeout(Duration::from_secs(15), compete(pg)).await?
}
