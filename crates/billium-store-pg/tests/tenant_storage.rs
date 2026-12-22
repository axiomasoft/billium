//! SellerScopedRlsTest at a3910f4 uses billing_test, seller-a, seller-b and test.
//! Exercise the real read port under a dedicated login, with both sellers populated.
use sqlx::{Connection, PgConnection};
use std::{
    error::Error,
    time::{Duration, Instant},
};
#[path = "support/crash.rs"]
mod crash;

use billium_core::PrefixedUlid;
use billium_store_pg::{CommandLeaseEpoch, SemanticQuery, TenantScope};
use billium_testkit::TestPg19;

mod support;
use support::{Fixture, TENANT};

#[tokio::test]
async fn seller_reads_only_its_command_lease_in_configured_schema() -> Result<(), Box<dyn Error>> {
    let pg = TestPg19::shared()?;
    let started = Instant::now();
    let fixture = Fixture::install(pg).await?;
    let (pool, store) = fixture.connect().await?;
    let seller_a = TenantScope::new(TENANT, "inst", "seller-a", "test")?;
    let seller_b = TenantScope::new(TENANT, "inst", "seller-b", "test")?;
    scoped_http_nonces(&store, &seller_a, &seller_b).await?;
    let key_a = format!("sha256:{}", "a".repeat(64));
    let key_b = format!("sha256:{}", "b".repeat(64));

    for (number, seller, ctx, key, epoch) in [
        (1, "seller-a", &seller_a, &key_a, 3_i64),
        (2, "seller-b", &seller_b, &key_b, 7_i64),
    ] {
        let id = PrefixedUlid::from_parts("lse", 0, 0, number)?;
        let mut tx = store.begin_write(ctx).await?;
        sqlx::query("INSERT INTO billium_feed_command_lease
            (id, tenant_id, installation_ref, seller_ref, environment, lease_key, lease_epoch, lease_until)
            VALUES ($1, $2, 'inst', $3, 'test', $4, $5, '2026-12-01T00:00:00Z')")
            .bind(id.as_str()).bind(TENANT).bind(seller).bind(key).bind(epoch)
            .execute(tx.conn()).await?;
        tx.commit().await?;
    }

    for (ctx, key, expected) in [
        (&seller_a, &key_a, Some(3)),
        (&seller_a, &key_b, None),
        (&seller_b, &key_b, Some(7)),
        (&seller_b, &key_a, None),
    ] {
        let found = store
            .execute(ctx, CommandLeaseEpoch(key.clone()))
            .await
            .map_err(|problem| problem.title)?;
        assert_eq!(found, expected);
    }
    assert!(started.elapsed() < Duration::from_secs(5));
    let mut tx = store.begin_write(&seller_a).await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(tx.conn())
        .await?;
    sqlx::query("UPDATE billium_feed_command_lease SET lease_epoch = 99")
        .execute(tx.conn())
        .await?;
    let (_, second) = fixture.connect().await?;
    let mut independent = second.begin_write(&seller_b).await?;
    let limits: (String, String) = sqlx::query_as(
        "SELECT current_setting('lock_timeout'), current_setting('statement_timeout')",
    )
    .fetch_one(independent.conn())
    .await?;
    assert_eq!(limits, ("2s".into(), "30s".into()));
    let updated = tokio::time::timeout(
        Duration::from_secs(2),
        sqlx::query("UPDATE billium_feed_command_lease SET owner_ref='seller-b-writer'")
            .execute(independent.conn()),
    )
    .await??;
    assert_eq!(updated.rows_affected(), 1);
    independent.commit().await?;
    // Exercise bounded contention on the same row, then reuse the same
    // connection with its tighter operator settings intact.
    let (patient, contender) = fixture.connect().await?;
    sqlx::raw_sql("SET lock_timeout='50ms'; SET statement_timeout='5s'")
        .execute(&patient)
        .await?;
    let mut waiting = contender.begin_write(&seller_a).await?;
    let error = sqlx::query("UPDATE billium_feed_command_lease SET lease_epoch=101")
        .execute(waiting.conn())
        .await
        .expect_err("the earlier writer still owns the row");
    assert_eq!(
        error.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("55P03")
    );
    waiting.rollback().await?;
    let restored: (String, String) = sqlx::query_as(
        "SELECT current_setting('lock_timeout'), current_setting('statement_timeout')",
    )
    .fetch_one(&patient)
    .await?;
    assert_eq!(restored, ("50ms".into(), "5s".into()));
    tx.rollback().await?;
    assert_eq!(
        contender
            .execute(&seller_a, CommandLeaseEpoch(key_a.clone()))
            .await
            .unwrap(),
        Some(3)
    );
    let unscoped = || {
        sqlx::query_as::<_, (i32, i64)>(
            "SELECT pg_backend_pid(), count(*) FROM billing_test.billium_feed_command_lease",
        )
    };
    assert_eq!(unscoped().fetch_one(&pool).await?, (pid, 0));
    let mut tx = store.begin_write(&seller_b).await?;
    assert_eq!(
        sqlx::query_as::<_, (i32, i64)>(
            "SELECT pg_backend_pid(), lease_epoch FROM billium_feed_command_lease"
        )
        .fetch_one(tx.conn())
        .await?,
        (pid, 7)
    );
    crash::recover(pg, tx.conn()).await?;
    drop(tx);
    let (fresh, store) = fixture.connect().await?;
    assert_eq!(unscoped().fetch_one(&fresh).await?.1, 0);
    for (scope, key, epoch) in [(&seller_a, key_a, 3), (&seller_b, key_b, 7)] {
        assert_eq!(
            store.execute(scope, CommandLeaseEpoch(key)).await.unwrap(),
            Some(epoch)
        );
    }
    let mut admin = PgConnection::connect(&pg.admin_url()).await?;
    let platform_tables = [
        "billium_feed_command_lease",
        "billium_installation_state",
        "billium_module_state",
        "billium_module_transitions",
        "billium_financial_session",
        "billium_money_commit_log",
        "billium_idempotency_receipt",
        "billium_http_nonce",
        "billium_opaque_receipt_lookup",
        "billium_outbox_event",
        "billium_outbox_delivery",
        "billium_outbox_command",
        "billium_outbox_watermark",
        "billium_feed_partition",
        "billium_inbox_message",
        "billium_inbox_conflict",
        "billium_feed_subscription",
        "billium_feed_bootstrap_lease",
        "billium_authority_route",
        "billium_intent_binding",
    ];
    let policies: Vec<(String, bool, bool, bool, bool)> = sqlx::query_as(
        "SELECT c.relname::text, c.relrowsecurity, c.relforcerowsecurity,
         bool_or(p.polname='axg_tenant' AND NOT p.polpermissive),
         bool_or(p.polname::text LIKE 'axg_scope_%' AND p.polpermissive)
         FROM pg_class c JOIN pg_policy p ON p.polrelid=c.oid
         WHERE c.relnamespace='billing_test'::regnamespace
         AND c.relname = ANY($1) AND p.polroles=ARRAY['billium_app'::regrole::oid]
         AND p.polcmd='*' GROUP BY c.oid ORDER BY c.relname",
    )
    .bind(&platform_tables[..])
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(policies.len(), platform_tables.len());
    for (table, enabled, forced, tenant, scope) in policies {
        assert!(enabled && forced && tenant && scope, "{table}");
    }
    let definer: (bool, bool, bool) = sqlx::query_as(
        "SELECT prosecdef, proconfig @> ARRAY['search_path=pg_catalog, pg_temp'],
         has_function_privilege('billium_app',oid,'EXECUTE')
         FROM pg_proc WHERE oid='billing_test.billium_append_money_commit()'::regprocedure",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(definer, (true, true, false));
    // Exercise FORCE as an actual non-bypassing table owner.
    sqlx::raw_sql(
        "CREATE ROLE lease_owner NOSUPERUSER NOBYPASSRLS;
        GRANT USAGE ON SCHEMA billing_test TO lease_owner;
        ALTER TABLE billing_test.billium_feed_command_lease OWNER TO lease_owner;
        SET ROLE lease_owner",
    )
    .execute(&mut admin)
    .await?;
    assert_eq!(unscoped().fetch_one(&mut admin).await?.1, 0);
    // Provide the owner with a matching scope too. Only the application's policies grant access.
    sqlx::query("SELECT set_config('billium.tenant_id',$1,false),
        set_config('billium.installation_ref','inst',false), set_config('billium.seller_ref','seller-a',false),
        set_config('billium.environment','test',false)").bind(TENANT).execute(&mut admin).await?;
    assert_eq!(unscoped().fetch_one(&mut admin).await?.1, 0);
    let old = billium_testkit::TestPostgres::<17>::start()?;
    let conn = PgConnection::connect(&old.admin_url()).await?;
    assert!(matches!(
        billium_store_pg::migrate_platform(
            conn,
            &billium_store_pg::BillingSchema::new("billing_test")?
        )
        .await,
        Err(billium_store_pg::StoreError::UnsupportedVersion)
    ));
    Ok(())
}

async fn scoped_http_nonces(
    store: &billium_store_pg::PgStore,
    seller: &TenantScope,
    other: &TenantScope,
) -> Result<(), Box<dyn Error>> {
    use billium_ports::CommandBus;
    use billium_store_pg::ReserveHttpNonce;
    let key = "1234567890abcdef1234567890abcdef";
    for scope in [seller, other] {
        let mut tx = store.begin_write(scope).await?;
        sqlx::query(
            "INSERT INTO billium_http_nonce(nonce,expires_at)
            SELECT lpad(n::text,32,'0'),statement_timestamp()-interval '1 minute'
            FROM generate_series(1,17) n",
        )
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let reserve = |expires| store.dispatch(seller, key, ReserveHttpNonce(expires));
    for invalid in ["2010-01-01T00:00:00Z", "2099-01-01T00:00:00Z"] {
        assert_eq!(
            reserve(invalid.parse()?).await.err().map(|p| p.code()),
            Some(billium_core::ProblemCode::AuthUnauthenticated)
        );
    }
    let mut tx = store.begin_read(seller).await?;
    let time: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp() + interval '30 seconds') AT TIME ZONE 'UTC',
            'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    let expires = time.parse()?;
    reserve(expires).await.map_err(|p| p.title)?;
    assert_eq!(
        reserve(expires).await.err().map(|p| p.code()),
        Some(billium_core::ProblemCode::AuthUnauthenticated)
    );
    for (scope, expected) in [(seller, 2), (other, 17)] {
        let mut tx = store.begin_write(scope).await?;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM billium_http_nonce")
            .fetch_one(tx.conn())
            .await?;
        assert_eq!(count, expected);
        // The runtime role cannot evict an active nonce.
        let deleted = sqlx::query("DELETE FROM billium_http_nonce WHERE nonce=$1")
            .bind(key)
            .execute(tx.conn())
            .await?;
        assert_eq!(deleted.rows_affected(), 0);
        tx.commit().await?;
    }
    store
        .dispatch(other, key, ReserveHttpNonce(expires))
        .await
        .map_err(|p| p.title)?;
    Ok(())
}
