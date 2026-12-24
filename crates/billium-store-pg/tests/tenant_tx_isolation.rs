//! Regression test for C09 / experience I7:
//! Separate read/observation and intent-mutation transaction profiles on the same seller,
//! verify all six `billium.*` GUCs before reading and after returning the pooled connection,
//! mutate seller, installation, environment, observation scope and owner namespace one by one,
//! and verify reader cannot mutate financial state even under the valid scope.
use std::error::Error;

use billium_core::{DecimalId, PrefixedUlid, ProblemCode};
use billium_ledger::ReadAppliedPayment;
use billium_platform::{ExecutionRoute, IntentBinding, ObservationGrant};
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{
    CurrentRoute, FinancialContext, LookupIntent, ObservationContext, PgAuthorityRouter,
    ReadOperationalMetrics, RoutingChange, RoutingCommand, RoutingContext, StoreError,
    TenantScope,
};
use billium_testkit::TestPg19;
use sqlx::{PgConnection, PgPool};

mod support;
use support::{Fixture, TENANT};

type SixGucs = (String, String, String, String, String, String);

const EMPTY_GUCS: (&str, &str, &str, &str, &str, &str) = ("", "", "", "", "", "");

async fn read_six_gucs_pool(pool: &PgPool) -> Result<(i32, SixGucs), sqlx::Error> {
    let row: (i32, String, String, String, String, String, String) = sqlx::query_as(
        "SELECT pg_backend_pid(),
                coalesce(current_setting('billium.tenant_id', true), ''),
                coalesce(current_setting('billium.installation_ref', true), ''),
                coalesce(current_setting('billium.seller_ref', true), ''),
                coalesce(current_setting('billium.environment', true), ''),
                coalesce(current_setting('billium.observation_scope', true), ''),
                coalesce(current_setting('billium.intent_owner_namespace', true), '')",
    )
    .fetch_one(pool)
    .await?;
    Ok((row.0, (row.1, row.2, row.3, row.4, row.5, row.6)))
}

async fn read_six_gucs_conn(conn: &mut PgConnection) -> Result<SixGucs, sqlx::Error> {
    sqlx::query_as(
        "SELECT coalesce(current_setting('billium.tenant_id', true), ''),
                coalesce(current_setting('billium.installation_ref', true), ''),
                coalesce(current_setting('billium.seller_ref', true), ''),
                coalesce(current_setting('billium.environment', true), ''),
                coalesce(current_setting('billium.observation_scope', true), ''),
                coalesce(current_setting('billium.intent_owner_namespace', true), '')",
    )
    .fetch_one(conn)
    .await
}

fn assert_empty_gucs(gucs: &SixGucs) {
    assert_eq!(
        (
            gucs.0.as_str(),
            gucs.1.as_str(),
            gucs.2.as_str(),
            gucs.3.as_str(),
            gucs.4.as_str(),
            gucs.5.as_str(),
        ),
        EMPTY_GUCS
    );
}

fn sample_intent(name: &str, route: &ExecutionRoute) -> IntentBinding {
    IntentBinding {
        source_context: "checkout".into(),
        business_intent_ref: format!("intent-{name}"),
        operation_ref: format!("op-{name}"),
        route: route.clone(),
        merchant_account_ref: "acct-s".into(),
        binding_revision: "binding-v1".into(),
        command_key: format!("cmd-{name}"),
        payload_digest: format!("sha256:{}", "a".repeat(64)),
        original_charge_ref: None,
    }
}

fn routing_command(n: u64, change: RoutingChange) -> Result<RoutingCommand, Box<dyn Error>> {
    Ok(RoutingCommand {
        id: PrefixedUlid::from_parts("cmd", 0, 0, n)?,
        occurred_at: "2026-12-24T00:00:00Z".parse()?,
        change,
    })
}

#[tokio::test]
async fn i7_separates_observation_and_intent_modes_on_same_seller() -> Result<(), Box<dyn Error>> {
    let pg = TestPg19::shared()?;
    let fixture = Fixture::install(pg).await?;
    // Single-connection pool verifies transaction-local cleanup across connection reuse.
    let (pool, store) = fixture.connect().await?;

    let scope_s = TenantScope::new(TENANT, "inst-s", "seller-s", "test")?;
    let obs_grant_s = ObservationGrant {
        channel: "payment.observation".into(),
        source: "embedded-commerz".into(),
        lineage: "L1".into(),
        partition: "part-s".into(),
        origin: None,
    };
    let obs_ctx_s = ObservationContext {
        financial: FinancialContext {
            scope: scope_s.clone(),
            session: None,
        },
        grant: obs_grant_s.clone(),
    };

    // 1. Verify all 6 GUCs before any read.
    let (pid, before_read) = read_six_gucs_pool(&pool).await?;
    assert_empty_gucs(&before_read);

    // 2. Read status on seller S in test environment (both seller read and observation read).
    let status = store
        .execute(
            &scope_s,
            ReadAppliedPayment {
                source_authority: "embedded-commerz".into(),
                operation_ref: "op-s-1".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert!(status.is_none());

    let metrics = store
        .execute(
            &obs_ctx_s,
            ReadOperationalMetrics {
                execution: false,
                accounting: false,
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(metrics.parked, 0);

    // Verify all 6 GUCs are cleared on the same backend connection after returning to the pool.
    let (after_read_pid, after_read) = read_six_gucs_pool(&pool).await?;
    assert_eq!(after_read_pid, pid);
    assert_empty_gucs(&after_read);

    // 3. Reader cannot mutate financial state even with the exact valid seller scope.
    let mut read_tx = store.begin_read(&scope_s).await?;
    let read_only: String = sqlx::query_scalar("SELECT current_setting('transaction_read_only')")
        .fetch_one(read_tx.conn())
        .await?;
    assert_eq!(read_only, "on");
    let read_gucs = read_six_gucs_conn(read_tx.conn()).await?;
    assert_eq!(
        read_gucs,
        (
            TENANT.into(),
            "inst-s".into(),
            "seller-s".into(),
            "test".into(),
            String::new(),
            String::new(),
        )
    );
    let write_attempt = sqlx::query(
        "INSERT INTO billium_feed_command_lease
            (id, tenant_id, installation_ref, seller_ref, environment, lease_key, lease_epoch, lease_until)
         VALUES ($1, $2, 'inst-s', 'seller-s', 'test', $3, 1, '2026-12-25T00:00:00Z')",
    )
    .bind(PrefixedUlid::from_parts("lse", 0, 0, 1)?.as_str())
    .bind(TENANT)
    .bind(format!("sha256:{}", "1".repeat(64)))
    .execute(read_tx.conn())
    .await
    .expect_err("read-only transaction must reject financial writes even under valid scope");
    assert_eq!(
        write_attempt
            .as_database_error()
            .and_then(|err| err.code())
            .as_deref(),
        Some("25006")
    );
    read_tx.rollback().await?;

    let (after_ro_pid, after_ro_gucs) = read_six_gucs_pool(&pool).await?;
    assert_eq!(after_ro_pid, pid);
    assert_empty_gucs(&after_ro_gucs);

    // 4. Write intent by authorized service on the same seller S.
    let router = PgAuthorityRouter::new(store.clone());
    let valid_ctx = RoutingContext::new(scope_s.clone(), "intent-service", true)?;
    let route_v1 = ExecutionRoute {
        executor_ref: "svc-writer".into(),
        routing_epoch: DecimalId::new(1)?,
    };
    let route_v2 = ExecutionRoute {
        executor_ref: "svc-writer-v2".into(),
        routing_epoch: DecimalId::new(2)?,
    };
    let intent_s1 = sample_intent("s-1", &route_v1);

    router
        .dispatch(
            &valid_ctx,
            "init-s",
            routing_command(
                1,
                RoutingChange::Initialize {
                    route: route_v1.clone(),
                    inventory: vec![],
                    inventory_seal_ref: "seal-s-1".into(),
                },
            )?,
        )
        .await
        .map_err(|p| p.title)?;

    let reserved = router
        .dispatch(
            &valid_ctx,
            "reserve-s-1",
            routing_command(2, RoutingChange::Reserve(intent_s1.clone()))?,
        )
        .await
        .map_err(|p| p.title)?;
    assert!(!reserved.replayed);

    let (after_write_pid, after_write_gucs) = read_six_gucs_pool(&pool).await?;
    assert_eq!(after_write_pid, pid);
    assert_empty_gucs(&after_write_gucs);

    // 5. Mutate one scope/profile parameter at a time; every incompatible scope fails and
    // leaves the original intent untouched.

    // 5a. Mutate seller (seller-s -> seller-other).
    let wrong_seller = RoutingContext::new(
        TenantScope::new(TENANT, "inst-s", "seller-other", "test")?,
        "intent-service",
        true,
    )?;
    assert_eq!(
        router
            .execute(&wrong_seller, LookupIntent("op-s-1".into()))
            .await
            .map_err(|p| p.title)?,
        None
    );
    assert_eq!(
        router
            .dispatch(
                &wrong_seller,
                "advance-wrong-seller",
                routing_command(
                    10,
                    RoutingChange::Advance {
                        expected: route_v1.clone(),
                        next: route_v2.clone(),
                    },
                )?,
            )
            .await
            .expect_err("wrong seller must be rejected"),
        ProblemCode::IdempotencyConflict.into()
    );

    // 5b. Mutate installation (inst-s -> inst-other).
    let wrong_installation = RoutingContext::new(
        TenantScope::new(TENANT, "inst-other", "seller-s", "test")?,
        "intent-service",
        true,
    )?;
    assert_eq!(
        router
            .execute(&wrong_installation, LookupIntent("op-s-1".into()))
            .await
            .map_err(|p| p.title)?,
        None
    );
    assert_eq!(
        router
            .dispatch(
                &wrong_installation,
                "advance-wrong-inst",
                routing_command(
                    11,
                    RoutingChange::Advance {
                        expected: route_v1.clone(),
                        next: route_v2.clone(),
                    },
                )?,
            )
            .await
            .expect_err("wrong installation must be rejected"),
        ProblemCode::IdempotencyConflict.into()
    );

    // 5c. Mutate environment (test -> live).
    let wrong_env = RoutingContext::new(
        TenantScope::new(TENANT, "inst-s", "seller-s", "live")?,
        "intent-service",
        true,
    )?;
    assert_eq!(
        router
            .execute(&wrong_env, LookupIntent("op-s-1".into()))
            .await
            .map_err(|p| p.title)?,
        None
    );
    assert_eq!(
        router
            .dispatch(
                &wrong_env,
                "advance-wrong-env",
                routing_command(
                    12,
                    RoutingChange::Advance {
                        expected: route_v1.clone(),
                        next: route_v2.clone(),
                    },
                )?,
            )
            .await
            .expect_err("wrong environment must be rejected"),
        ProblemCode::IdempotencyConflict.into()
    );

    // 5d. Mutate observation/profile scope:
    // - A general write transaction on seller S has empty intent_owner_namespace and cannot
    //   read or mutate billium_authority_route / billium_intent_binding.
    // - A non-managing routing caller cannot advance the barrier (AuthDenied).
    // - Observation read with another observation scope still leaves intent untouched.
    let mut non_routing_tx = store.begin_write(&scope_s).await?;
    let visible_routes: i64 = sqlx::query_scalar("SELECT count(*) FROM billium_authority_route")
        .fetch_one(non_routing_tx.conn())
        .await?;
    assert_eq!(visible_routes, 0);
    let forbidden_insert = sqlx::query(
        "INSERT INTO billium_authority_route (id, executor_ref, routing_epoch)
         VALUES ($1, 'rogue-observer', 9)",
    )
    .bind(PrefixedUlid::from_parts("rte", 0, 0, 99)?.as_str())
    .execute(non_routing_tx.conn())
    .await
    .expect_err("seller write without intent_owner_namespace must not mutate authority routes");
    assert_eq!(
        forbidden_insert
            .as_database_error()
            .and_then(|err| err.code())
            .as_deref(),
        Some("42501")
    );
    non_routing_tx.rollback().await?;

    let read_only_routing_ctx = RoutingContext::new(scope_s.clone(), "intent-service", false)?;
    assert_eq!(
        router
            .dispatch(
                &read_only_routing_ctx,
                "advance-without-manage",
                routing_command(
                    13,
                    RoutingChange::Advance {
                        expected: route_v1.clone(),
                        next: route_v2.clone(),
                    },
                )?,
            )
            .await
            .expect_err("non-managing routing caller must be denied"),
        ProblemCode::AuthDenied.into()
    );

    let other_obs_ctx = ObservationContext {
        financial: FinancialContext {
            scope: scope_s.clone(),
            session: None,
        },
        grant: ObservationGrant {
            partition: "part-other".into(),
            ..obs_grant_s
        },
    };
    let other_metrics = store
        .execute(
            &other_obs_ctx,
            ReadOperationalMetrics {
                execution: false,
                accounting: false,
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(other_metrics.parked, 0);

    // 5e. Mutate owner namespace (intent-service -> other-service).
    let wrong_owner = RoutingContext::new(scope_s.clone(), "other-service", true)?;
    assert_eq!(
        router
            .execute(&wrong_owner, LookupIntent("op-s-1".into()))
            .await
            .map_err(|p| p.title)?,
        None
    );
    assert_eq!(
        router
            .dispatch(
                &wrong_owner,
                "advance-wrong-owner",
                routing_command(
                    14,
                    RoutingChange::Advance {
                        expected: route_v1.clone(),
                        next: route_v2.clone(),
                    },
                )?,
            )
            .await
            .expect_err("wrong owner namespace must be rejected"),
        ProblemCode::IdempotencyConflict.into()
    );

    // Verify 6 GUCs are cleared after all rejected attempts.
    let (after_refusals_pid, after_refusals_gucs) = read_six_gucs_pool(&pool).await?;
    assert_eq!(after_refusals_pid, pid);
    assert_empty_gucs(&after_refusals_gucs);

    // 6. Retry with the valid binding: finds the single unchanged intent and route,
    // and idempotent replay returns the original receipt without creating duplicates.
    assert_eq!(
        router
            .execute(&valid_ctx, CurrentRoute)
            .await
            .map_err(|p| p.title)?,
        Some(route_v1.clone())
    );
    assert_eq!(
        router
            .execute(&valid_ctx, LookupIntent("op-s-1".into()))
            .await
            .map_err(|p| p.title)?,
        Some(intent_s1.clone())
    );
    let replayed = router
        .dispatch(
            &valid_ctx,
            "reserve-s-1",
            routing_command(15, RoutingChange::Reserve(intent_s1))?,
        )
        .await
        .map_err(|p| p.title)?;
    assert!(replayed.replayed);
    assert_eq!(replayed.id, reserved.id);

    // 7. Opening a write transaction on a read-only session is rejected at bind_scope.
    sqlx::raw_sql("SET default_transaction_read_only = on")
        .execute(&pool)
        .await?;
    let ro_ok = store.begin_read(&scope_s).await?;
    ro_ok.rollback().await?;
    assert!(matches!(
        store.begin_write(&scope_s).await,
        Err(StoreError::RuntimeRole)
    ));
    sqlx::raw_sql("SET default_transaction_read_only = off")
        .execute(&pool)
        .await?;

    let (final_pid, final_gucs) = read_six_gucs_pool(&pool).await?;
    assert_eq!(final_pid, pid);
    assert_empty_gucs(&final_gucs);

    Ok(())
}
