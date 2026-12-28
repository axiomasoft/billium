//! Selective PG19 reads with normal planner settings and the application role.
//! BILLIUM_BALANCE_ROWS scales only the reconciliation probe for the deep CI job.
#[path = "support/probe_report.rs"]
mod probe_report;
mod support;

use billium_platform::ObservationGrant;
use billium_ports::SemanticQuery;
use billium_store_pg::{
    FinancialContext, ObservationContext, PgStore, ReadOperationalMetrics, TenantScope, TenantTx,
};
use billium_testkit::TestPg19;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, Row, postgres::PgRow};
use std::{env, error::Error, time::Instant};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

async fn seed_usage(tx: &mut TenantTx) -> TestResult {
    // One active stream: a seller-only index still has to read every row.
    sqlx::raw_sql(
        "INSERT INTO billium_idempotency_receipt(id,command_kind,command_key,digest)
          SELECT 'cmd_'||lpad(n::text,26,'0'),'usage.fact_submit',n,'sha256:'||repeat('a',64)
          FROM generate_series(1,8192) n;
         INSERT INTO billium_usage_fact(id,receipt_id,source,fact_id,revision,original,body,attribution_snapshot)
          SELECT 'usg_'||lpad(n::text,26,'0'),'cmd_'||lpad(n::text,26,'0'),'meter',n,1,'{}',
                 jsonb_build_object('metricRef','tokens','metricVersion','1','eventAt',
                    to_char(timestamp '1970-01-01' + n * interval '1 second','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')),
                 '{}'
          FROM generate_series(1,8192) n;
         INSERT INTO billium_usage_source_head(id,source_ref)
          VALUES ('ush_01J00000000000000000000000','meter');
         INSERT INTO billium_usage_source_completeness(id,source_ref,evidence_seq,body)
          SELECT 'usc_'||lpad(n::text,26,'0'),'meter',n,
                 jsonb_build_object('rangeStartMicros',n*1000000,'rangeEndMicros',(n+1)*1000000)
          FROM generate_series(1::bigint,8192) n",
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

async fn seed_balances(store: &PgStore, scope: &TenantScope, rows: i64) -> TestResult {
    // Independent batches bound the size of the FK trigger queue at one million rows.
    for start in (1..=rows).step_by(8192) {
        let end = (start + 8191).min(rows);
        let mut tx = store.begin_write(scope).await?;
        sqlx::query(
            "INSERT INTO billium_accounting_fact(id,receipt_id,event_id,cursor_seq,fact_type,
                aggregate_ref,source_fact_ref,digest,economic_sha256,envelope)
             SELECT 'fct_'||lpad(n::text,26,'0'),'cmd_00000000000000000000000001',
                    'evt_'||lpad(n::text,26,'0'),n,'invoice.issued',n,
                    'sha256:'||lpad(n::text,64,'0'),'sha256:'||repeat('b',64),
                    'sha256:'||repeat('c',64),'{}'
             FROM generate_series($1::bigint,$2::bigint) n",
        )
        .bind(start)
        .bind(end)
        .execute(tx.conn())
        .await?;
        // USD reconciles. In RUB an early journal entry differs from its checkpoint.
        // Checking only the last deltas, or the largest currency, loses evidence.
        sqlx::query(
            "INSERT INTO billium_balance_checkpoint(cursor_seq,currency,ar_delta,cash_delta,
                exposure_delta,open_ar,unapplied_cash,open_exposure)
             SELECT n, CASE WHEN n <= $3 THEN 'USD' ELSE 'RUB' END,
                    CASE WHEN n=$3+1 THEN 8 ELSE 1 END,
                    CASE WHEN n=$3+1 THEN -9 ELSE 2 END,
                    CASE WHEN n=$3+1 THEN 6 ELSE 3 END,
                    k, 2*k, 3*k
             FROM generate_series($1::bigint,$2::bigint) n
             CROSS JOIN LATERAL (SELECT CASE WHEN n<=$3 THEN n ELSE n-$3 END AS k) c",
        )
        .bind(start)
        .bind(end)
        .bind(rows / 100)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    Ok(())
}

fn explain(row: PgRow) -> TestResult<Value> {
    let bytes = row.try_get_raw(0)?.as_bytes().map_err(|e| e.to_string())?;
    Ok(serde_json::from_slice(bytes)?)
}

fn assert_selective(plan: &Value, table: &str, rows: u64, columns: &[&str]) {
    let mut pending = vec![&plan[0]["Plan"]];
    let mut found = false;
    while let Some(node) = pending.pop() {
        if let Some(children) = node["Plans"].as_array() {
            pending.extend(children);
        }
        if node["Relation Name"] != table {
            continue;
        }
        found = true;
        // PG19 reports per-loop means. A single pass must return an exact row count.
        assert_eq!(node["Actual Loops"], 1, "{node}");
        let actual = node["Actual Rows"].to_string();
        assert_eq!(
            actual.strip_suffix(".0").unwrap_or(&actual),
            rows.to_string(),
            "{node}"
        );
        let condition = match node["Node Type"].as_str() {
            Some("Index Scan" | "Index Only Scan") => &node["Index Cond"],
            Some("Bitmap Heap Scan") => &node["Recheck Cond"],
            _ => &Value::Null,
        };
        let condition = condition.as_str().unwrap_or_default();
        for column in columns {
            assert!(condition.contains(column), "missing {column}: {node}");
        }
        assert!(
            !node["Filter"]
                .as_str()
                .is_some_and(|s| s.contains("::jsonb")),
            "JSON extraction in a hot filter: {node}"
        );
    }
    assert!(found, "missing scan for {table}: {plan}");
}

async fn check_plans(tx: &mut TenantTx, rows: i64) -> TestResult {
    let scoped: bool = sqlx::query_scalar(
        "SELECT current_user='billium_app' AND current_setting('enable_seqscan')='on'
            AND count(*)=3 AND bool_and(relforcerowsecurity AND row_security_active(oid))
         FROM pg_class WHERE oid IN ('billium_usage_fact'::regclass,
             'billium_usage_source_completeness'::regclass, 'billium_balance_checkpoint'::regclass)",
    )
    .fetch_one(tx.conn())
    .await?;
    assert!(scoped);
    let usage = sqlx::query(concat!(
        "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ",
        include_str!("../src/adapters/usage/capture.sql")
    ))
    .bind(["meter"].as_slice())
    .bind("tokens")
    .bind("1")
    .bind(7_000_000_i64)
    .bind(3_000_000_i64)
    .bind("1970-01-01T00:00:07Z")
    .bind(false)
    .bind("1970-01-01T00:00:03Z")
    .fetch_one(tx.conn())
    .await?;
    let plan = explain(usage)?;
    assert_selective(
        &plan,
        "billium_usage_fact",
        4,
        &["metric_ref", "metric_version", "event_at"],
    );
    assert_selective(
        &plan,
        "billium_usage_source_completeness",
        4,
        &["source_ref", "range_start_micros", "range_end_micros"],
    );
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM billium_balance_checkpoint")
        .fetch_one(tx.conn())
        .await?;
    assert_eq!(stored, rows);
    let head = sqlx::query(concat!(
        "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ",
        include_str!("../src/adapters/accounting/checkpoint.sql")
    ))
    .bind("USD")
    .bind(rows / 2)
    .fetch_one(tx.conn())
    .await?;
    assert_selective(
        &explain(head)?,
        "billium_balance_checkpoint",
        1,
        &["currency", "cursor_seq"],
    );
    Ok(())
}

async fn measure(store: &PgStore, scope: TenantScope, rows: i64) -> TestResult {
    let mut ctx = ObservationContext {
        financial: FinancialContext {
            scope,
            session: None,
        },
        grant: ObservationGrant {
            channel: "payment.observation".into(),
            source: "meter".into(),
            lineage: "primary".into(),
            partition: "part-1".into(),
            origin: None,
        },
    };
    let query = |accounting| ReadOperationalMetrics {
        execution: false,
        accounting,
    };
    let mut samples = Vec::new();
    for index in 0..=20 {
        let start = Instant::now();
        let metrics = store
            .execute(&ctx, query(true))
            .await
            .map_err(|p| p.title)?;
        if index != 0 {
            samples.push(start.elapsed().as_micros());
        }
        let deltas: Vec<_> = metrics
            .balances
            .iter()
            .map(|b| (b.currency.as_str(), b.receivables, b.cash, b.exposure))
            .collect();
        assert_eq!(deltas, [("RUB", -7, 11, -3), ("USD", 0, 0, 0)]);
    }
    let disabled = store
        .execute(&ctx, query(false))
        .await
        .map_err(|p| p.title)?;
    assert!(disabled.balances.is_empty());
    ctx.financial.scope = TenantScope::new(support::TENANT, "primary", "seller-b", "test")?;
    let foreign = store
        .execute(&ctx, query(true))
        .await
        .map_err(|p| p.title)?;
    assert!(foreign.balances.is_empty());
    let mut report = probe_report::percentiles(&mut samples);
    report["scenario"] = json!("balance_drift");
    report["rows"] = json!(rows);
    report["samples"] = json!(samples.len());
    println!("{report}");
    if let Some(path) = env::var_os("BILLIUM_BALANCE_REPORT") {
        probe_report::publish(path.as_ref(), &serde_json::to_vec(&report)?)?;
    }
    Ok(())
}

#[tokio::test]
async fn selective_reads_and_balance_drift_under_forced_rls() -> TestResult {
    let rows = match env::var("BILLIUM_BALANCE_ROWS") {
        Ok(value) => value.parse()?,
        Err(env::VarError::NotPresent) => 8192,
        Err(e) => return Err(e.into()),
    };
    assert!((8192..=1_000_000).contains(&rows));
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let scope = TenantScope::new(support::TENANT, "primary", "seller-a", "test")?;
    let mut tx = store.begin_write(&scope).await?;
    seed_usage(&mut tx).await?;
    tx.commit().await?;
    seed_balances(&store, &scope, rows).await?;
    let mut owner = PgConnection::connect(&pg.admin_url()).await?;
    sqlx::raw_sql(
        "ANALYZE billing_test.billium_usage_source_completeness;
         ANALYZE billing_test.billium_usage_fact;
         ANALYZE billing_test.billium_balance_checkpoint",
    )
    .execute(&mut owner)
    .await?;
    let mut tx = store.begin_read(&scope).await?;
    check_plans(&mut tx, rows).await?;
    tx.commit().await?;
    measure(&store, scope, rows).await
}
