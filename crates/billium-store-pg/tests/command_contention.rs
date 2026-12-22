//! Concurrent customer-credit allocations through the production financial bus.
//! Each client makes three timed calls per round. Setup, cancellation and durable
//! checks are outside the measured interval. See BILLIUM_LOAD_* in Load::read.
use std::{env, error::Error, time::Duration};

use billium_core::{PrefixedUlid, ProblemCode};
use billium_ledger::{Allocate, prepare_command};
use billium_ports::CommandBus;
use billium_store_pg::{BillingSchema, PgFinancialRunner, PgStore, ReceivableHandler};
use billium_testkit::TestPg19;
use serde_json::Value;
use sqlx::{Connection, PgConnection};
use tokio::time::timeout;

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
#[path = "command_contention/metrics.rs"]
mod metrics;
#[path = "support/probe_report.rs"]
mod probe_report;
mod support;

use customer_credit::{client, posting, seed};
use ledger::Ledger;
use ledger_fixture::{accepted, id};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum Scenario {
    Hot,
    Spread,
    Tenants,
}

#[derive(Clone, Copy)]
struct Load {
    width: usize,
    rounds: usize,
    scenario: Scenario,
}

impl Load {
    fn read() -> TestResult<Self> {
        fn setting(name: &str, fallback: &str) -> TestResult<String> {
            match env::var(name) {
                Ok(value) => Ok(value),
                Err(env::VarError::NotPresent) => Ok(fallback.into()),
                Err(error) => Err(error.into()),
            }
        }
        let width = setting("BILLIUM_LOAD_WIDTH", "2")?.parse()?;
        let rounds = setting("BILLIUM_LOAD_ROUNDS", "1")?.parse()?;
        if !(1..=64).contains(&width) || !(1..=1000).contains(&rounds) {
            return Err(
                "BILLIUM_LOAD_WIDTH must be 1..=64 and BILLIUM_LOAD_ROUNDS 1..=1000".into(),
            );
        }
        let scenario = match setting("BILLIUM_LOAD_SCENARIO", "hot")?.as_str() {
            "hot" => Scenario::Hot,
            "spread" => Scenario::Spread,
            "tenants" => Scenario::Tenants,
            _ => return Err("BILLIUM_LOAD_SCENARIO must be hot, spread or tenants".into()),
        };
        Ok(Self {
            width,
            rounds,
            scenario,
        })
    }

    fn key(self, slot: usize) -> String {
        // Independent sellers and tenants deliberately reuse all business and command keys.
        let index = if self.scenario == Scenario::Hot {
            slot
        } else {
            slot / self.width
        };
        format!("post-{index}")
    }
}

fn runner(ledger: &Ledger) -> Result<PgFinancialRunner<ReceivableHandler<Allocate>>, ProblemCode> {
    PgFinancialRunner::new(ledger.store.clone(), ReceivableHandler::new(ledger.at))
        .with_event_destinations(vec!["delivery".into()])
}

async fn cancel_before_publication(pg: &TestPg19, ledger: &Ledger) -> TestResult {
    let mut admin = PgConnection::connect(&pg.admin_url()).await?;
    let mut barrier = admin.begin().await?;
    sqlx::query("LOCK TABLE billing_test.billium_outbox_event IN SHARE MODE")
        .execute(&mut *barrier)
        .await?;
    let bus = runner(ledger)?;
    let command = prepare_command(id(200)?, &posting("post-0", 1)?)?;
    // Dropping dispatch here cancels the caller after both balances have
    // changed but before outbox insertion. The pool must roll back before
    // the next checkout, even with SQL still in flight.
    tokio::select! {
        result = bus.dispatch(&ledger.ctx, "post-0", command) => {
            return Err(format!("writer did not reach publication barrier: {result:?}").into());
        }
        waiting = lock_wait::blocked_writer(&mut barrier) => waiting?,
    }
    barrier.rollback().await?;
    Ok(())
}

async fn verify(ledger: &Ledger, capacity: i64, posted: i64) -> TestResult {
    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let balances: Vec<(String,String,i64,i64,i64,i64,i64)> = sqlx::query_as(
        "SELECT o.tenant_id::text, o.seller_ref, o.amount_due_minor, o.allocated_minor, o.open_minor, c.amount_minor, c.remaining_minor
         FROM billium_obligation o CROSS JOIN billium_customer_credit c",
    ).fetch_all(tx.conn()).await?;
    let (tenant, _, seller, _) = ledger.ctx.scope.parts();
    assert_eq!(
        balances,
        [(
            tenant.to_owned(),
            seller.to_owned(),
            capacity,
            posted,
            capacity - posted,
            capacity,
            capacity - posted
        )]
    );
    // The setup contributes two accepted receipts and a single obligation event.
    let counts: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE outcome='accepted'),
             (SELECT count(*) FROM billium_ledger_origin),
             (SELECT count(*) FROM billium_allocation),
             (SELECT count(*) FROM billium_outbox_event),
             (SELECT count(*) FROM billium_outbox_delivery)
         FROM billium_idempotency_receipt",
    )
    .fetch_one(tx.conn())
    .await?;
    let roots = posted + 2;
    assert_eq!(counts, (roots, roots, roots, posted, posted + 1, posted));
    let linked: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT a.id) FROM billium_allocation a
         JOIN billium_idempotency_receipt r ON r.id=a.receipt_id
         WHERE a.entry_ref='allocation:'||r.command_key AND r.command_kind='ledger.allocation'
           AND a.placed_minor=1 AND a.reversed_minor=0 AND a.currency='RUB'
           AND EXISTS (SELECT 1 FROM billium_ledger_origin b
                        WHERE b.id=r.id AND b.receipt_ref=a.entry_ref)
           AND EXISTS (SELECT 1 FROM billium_outbox_event e
                        WHERE e.receipt_id=r.id AND e.type='allocation.applied.v1'
                          AND r.result::jsonb->'body'=e.payload::jsonb
                          AND e.payload::jsonb->>'allocation_id'=a.id
                          AND e.payload::jsonb->>'amount_minor'='1'
                          AND EXISTS (SELECT 1 FROM billium_outbox_delivery d
                                       WHERE d.tenant_id=e.tenant_id
                                         AND d.installation_ref=e.installation_ref
                                         AND d.seller_ref=e.seller_ref
                                         AND d.environment=e.environment
                                         AND d.message_id=e.id
                                         AND d.destination_ref='delivery'))",
    )
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(linked, posted);
    tx.commit().await?;
    Ok(())
}

async fn exercise(pg: &TestPg19, load: Load) -> TestResult<Value> {
    let fixture = support::Fixture::install(pg).await?;
    let capacity = i64::try_from(if load.scenario != Scenario::Hot {
        load.rounds
    } else {
        load.width * load.rounds
    })?;
    // With more than two tenant clients the same backend must change scope.
    let shared = if load.scenario == Scenario::Tenants {
        Some(fixture.connect_with_limit(2).await?)
    } else {
        None
    };
    let mut clients = Vec::new();
    let mut measured = Vec::new();
    let schema = BillingSchema::new("billing_test")?;
    let mut sellers = Vec::new();
    for index in 0..load.width {
        let (pool, store) = match &shared {
            Some(shared) => shared.clone(),
            None => fixture.connect().await?,
        };
        let seller = if load.scenario == Scenario::Spread {
            index
        } else {
            0
        };
        let number = u16::try_from(index)?;
        let tenant = if index > 0 && shared.is_some() {
            PrefixedUlid::from_parts("ten", 0, number, 0)?.to_string()
        } else {
            support::TENANT.to_owned()
        };
        let ledger = client(store, &tenant, seller)?;
        if index == 0 {
            active_session::install_active_session(pg, &ledger.store, &ledger.ctx.scope).await?;
        } else if shared.is_some() {
            active_session::install_with_ids(
                pg,
                &ledger.store,
                &ledger.ctx.scope,
                [
                    PrefixedUlid::from_parts("ses", 0, number, 0)?.as_str(),
                    PrefixedUlid::from_parts("mod", 0, number, 0)?.as_str(),
                    PrefixedUlid::from_parts("mod", 0, number, 1)?.as_str(),
                ],
            )
            .await?;
        }
        if index == 0 || load.scenario != Scenario::Hot {
            seed(&ledger, 1 + 2 * u64::from(number), capacity).await?;
            sellers.push(client(ledger.store.clone(), &tenant, seller)?);
        }
        // Preserve the warmed connections, with fresh counters for the timed calls.
        if index == 0 || shared.is_none() {
            measured.push(PgStore::new(pool, schema.clone()));
        }
        clients.push(ledger);
    }

    cancel_before_publication(pg, &clients[0]).await?;
    verify(&clients[0], capacity, 0).await?;
    // An independent seller uses identical keys and business references, even
    // when width=1. Reusing the pool exercises transaction-local seller scope.
    let control = client(clients[0].store.clone(), support::TENANT, load.width)?;
    seed(&control, 201, 1).await?;
    let posted = runner(&control)?
        .dispatch(
            &control.ctx,
            "post-0",
            prepare_command(id(203)?, &posting("post-0", 1)?)?,
        )
        .await
        .map_err(|p| p.title)?;
    accepted(&posted)?;
    assert!(!posted.replayed);
    verify(&clients[0], capacity, 0).await?;

    let mut admin = PgConnection::connect(&pg.admin_url()).await?;
    let deadlocks_before: i64 = sqlx::query_scalar(
        "SELECT deadlocks FROM pg_stat_database WHERE datname = current_database()",
    )
    .fetch_one(&mut admin)
    .await?;
    let (mut report, pool_telemetry) = metrics::measure(clients, measured, load).await?;
    let deadlocks_after: i64 = sqlx::query_scalar(
        "SELECT deadlocks FROM pg_stat_database WHERE datname = current_database()",
    )
    .fetch_one(&mut admin)
    .await?;
    let (outbox_undelivered, outbox_max_lag_ms): (i64, i64) = sqlx::query_as(
        "SELECT count(*), coalesce(greatest(0, floor(extract(epoch FROM
             transaction_timestamp() - min(available_at)) * 1000)), 0)::bigint
         FROM billing_test.billium_outbox_delivery WHERE status <> 'delivered'",
    )
    .fetch_one(&mut admin)
    .await?;
    let mut telemetry = serde_json::to_value(pool_telemetry)?;
    telemetry["pg_deadlocks"] = serde_json::json!(deadlocks_after.saturating_sub(deadlocks_before));
    telemetry["outbox_undelivered"] = serde_json::json!(outbox_undelivered);
    telemetry["outbox_max_lag_ms"] = serde_json::json!(outbox_max_lag_ms);
    report["telemetry"] = telemetry;
    assert_eq!(
        pool_telemetry.pool_acquire_count,
        u64::try_from(3 * load.width * load.rounds)?
    );
    assert!(pool_telemetry.pool_acquire_max_us <= pool_telemetry.pool_acquire_wait_us);
    // Fresh disposable tables may not yet have been analyzed by autovacuum;
    // update statistics before running multi-table verification queries.
    sqlx::query(
        "ANALYZE billing_test.billium_allocation, billing_test.billium_idempotency_receipt,
                 billing_test.billium_ledger_origin, billing_test.billium_outbox_event,
                 billing_test.billium_outbox_delivery",
    )
    .execute(&mut admin)
    .await?;
    for seller in sellers {
        verify(&seller, capacity, capacity).await?;
    }
    verify(&control, 1, 1).await?;
    Ok(report)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn financial_commands_conserve_every_minor_under_contention() -> TestResult {
    let load = Load::read()?;
    let path = env::var_os("BILLIUM_LOAD_REPORT").map(std::path::PathBuf::from);
    if let Some(path) = &path
        && (path.file_name().is_none() || path.try_exists()?)
    {
        return Err("BILLIUM_LOAD_REPORT requires a new file path".into());
    }
    let pg = TestPg19::shared()?;
    let limit = Duration::from_secs(60 + 3 * u64::try_from(load.rounds)?);
    let report = timeout(limit, exercise(pg, load)).await??;
    let bytes = serde_json::to_string_pretty(&report)?;
    eprintln!("{bytes}");
    if let Some(path) = &path {
        probe_report::publish(path, bytes.as_bytes())?;
    }
    Ok(())
}
