//! Rehearse the envelope V2 upgrade over populated seller tables. CI provides
//! the base revision's SQL. A local run exercises the same path with current DDL.
use billium_store_pg::{
    Admission, CapabilityFlags, CommandIdentity, MultiSellerScope,
    multiseller::{Administration, AdoptedSession, Error, Registry, Store},
};
use billium_testkit::TestPg19;
use serde_json::{Value, json};
use sqlx::{
    AssertSqlSafe, Connection, PgConnection, SqlSafeStr,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{env, error::Error as StdError, fs};

type Result<T = ()> = std::result::Result<T, Box<dyn StdError>>;
const CURRENT: &str = include_str!("../migrations/20261214_multiseller_rls_host_tasks.sql");
const EVENT: CommandIdentity<'static> = CommandIdentity {
    key: "capture",
    cause: Some("order-1"),
    class: "events",
    digest: "capture-request",
    opaque_digest: "capture-receipt",
};
// Keep synthetic reservations independent of the test runner's date.
const NOW: i64 = 253_402_300_000;

async fn installation() -> Result<(PgConnection, Registry, Store)> {
    // All database addresses come exclusively from the ephemeral PG19 fixture.
    // In particular, never run externally supplied migration SQL as postgres.
    let pg = TestPg19::shared()?;
    let admin: PgConnectOptions = pg.admin_url().parse()?;
    let mut setup = PgConnection::connect_with(&admin).await?;
    sqlx::raw_sql(
        "CREATE ROLE billium_migrator LOGIN PASSWORD 'fixture' NOSUPERUSER NOBYPASSRLS;
         CREATE ROLE billium_app LOGIN PASSWORD 'fixture' NOSUPERUSER NOBYPASSRLS;
         CREATE ROLE billium_relay LOGIN PASSWORD 'fixture' NOSUPERUSER NOBYPASSRLS;
         CREATE SCHEMA dynamic_upgrade AUTHORIZATION billium_migrator;
         GRANT USAGE ON SCHEMA dynamic_upgrade TO billium_app, billium_relay;",
    )
    .execute(&mut setup)
    .await?;
    let credentials = |role: &str| {
        admin
            .clone()
            .username(role)
            .password("fixture")
            .options([("search_path", "dynamic_upgrade")])
    };
    let mut owner = PgConnection::connect_with(&credentials("billium_migrator")).await?;
    if let Some(path) = env::var_os("BILLIUM_BASE_DYNAMIC_SCHEMA") {
        let base = fs::read_to_string(path)?;
        assert!(!base.trim().is_empty(), "empty base schema");
        sqlx::raw_sql(AssertSqlSafe(base).into_sql_str())
            .execute(&mut owner)
            .await?;
    } else {
        sqlx::raw_sql(CURRENT).execute(&mut owner).await?;
    }
    let pool = |role| {
        PgPoolOptions::new()
            .max_connections(1)
            .connect_with(credentials(role))
    };
    Ok((
        owner,
        Registry::new(pool("billium_relay").await?),
        Store::new(pool("billium_app").await?),
    ))
}

fn storage(error: Error) -> String {
    format!("dynamic store returned {error:?}")
}

async fn seed(registry: &Registry, store: &Store, seller: &str) -> Result<AdoptedSession> {
    let scope = MultiSellerScope {
        tenant_id: "tenant".into(),
        installation_ref: "inst".into(),
        environment: "test".into(),
        seller_ref: seller.into(),
    };
    let register = Administration::Register {
        modules: vec!["platform".into(), "execution".into()],
        units: vec!["credit".into()],
    };
    let created = registry
        .reserve_nonce("admin", seller, NOW)
        .await
        .map_err(storage)?
        .administer(&scope, 1, register, "registration")
        .await
        .map_err(storage)?;
    assert_eq!(created, (1, 1));
    let session = registry
        .reserve_nonce("host", seller, NOW)
        .await
        .map_err(storage)?
        .admit(
            scope,
            1,
            CapabilityFlags {
                execution: true,
                ..Default::default()
            },
        )
        .await
        .map_err(storage)?;
    let mut tx = store.begin_scoped(&session, true).await.map_err(storage)?;
    let Admission::New(seq) = tx.start_command(&EVENT).await.map_err(storage)? else {
        return Err("seller inherited another seller's command".into());
    };
    assert_eq!(seq, 2);
    let payload = json!({"seller": seller, "minor": "1250050", "currency": "RUB"}).to_string();
    assert_eq!(
        tx.payment_fact("provider", "external", Some("execution"), None, seq)
            .await
            .map_err(storage)?,
        (false, seq)
    );
    tx.enqueue(
        "task",
        "render_document",
        "render",
        "order-1",
        &payload,
        seq,
    )
    .await
    .map_err(storage)?;
    tx.record_command(&EVENT, seq, &payload)
        .await
        .map_err(storage)?;
    tx.commit().await.map_err(storage)?;
    Ok(session)
}

async fn catalog(owner: &mut PgConnection) -> Result {
    let (total, guarded): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE c.relrowsecurity AND c.relforcerowsecurity
         AND c.relowner='billium_migrator'::regrole AND
         (SELECT count(*) FROM pg_policy p WHERE p.polrelid=c.oid
          AND p.polroles=ARRAY['billium_app'::regrole::oid] AND p.polcmd='*'
          AND p.polqual IS NOT NULL AND p.polwithcheck IS NOT NULL AND
          ((p.polname='axg_tenant' AND NOT p.polpermissive)
            OR (p.polname='p_seller_isolation' AND p.polpermissive)))=2)
         FROM pg_class c JOIN pg_attribute a ON c.oid=a.attrelid
         WHERE c.relnamespace='dynamic_upgrade'::regnamespace AND c.relkind IN ('r','p')
           AND a.attname='seller_ref' AND NOT a.attisdropped",
    )
    .fetch_one(&mut *owner)
    .await?;
    assert!(total >= 8);
    assert_eq!(guarded, total);
    let grants: bool = sqlx::query_scalar(
        "SELECT NOT has_table_privilege('billium_app','billium_request_nonces','SELECT,INSERT,DELETE')
          AND NOT has_any_column_privilege('billium_relay','billium_request_nonces','UPDATE')
          AND NOT has_any_column_privilege('billium_app','billium_hash_profiles','INSERT,UPDATE')
          AND NOT has_column_privilege('billium_app','billium_seller_registry','authority_epoch','UPDATE')
          AND NOT has_any_column_privilege('billium_relay','billium_command_journal','SELECT,UPDATE')
          AND NOT has_column_privilege('billium_relay','billium_host_tasks','payload_json','UPDATE')
          AND has_column_privilege('billium_relay','billium_host_tasks','state','UPDATE')",
    ).fetch_one(&mut *owner).await?;
    assert!(grants, "unexpected privileges after upgrade");
    let indexes: Vec<(String, Vec<String>, String)> = sqlx::query_as(
        "SELECT c.relname::text, ARRAY(SELECT pg_get_indexdef(c.oid, n, false)
             FROM generate_series(1, i.indnkeyatts) n ORDER BY n),
             coalesce(pg_get_expr(i.indpred, i.indrelid), '')
         FROM pg_class c JOIN pg_index i ON i.indexrelid=c.oid
         WHERE c.relnamespace='dynamic_upgrade'::regnamespace AND i.indisvalid AND i.indisready
          AND ((c.relname='ix_billium_event_order' AND i.indrelid='billium_opaque_receipt_lookup'::regclass)
           OR (c.relname='ix_billium_host_tasks_pending' AND i.indrelid='billium_host_tasks'::regclass)
           OR (c.relname='ix_billium_request_nonces_expires' AND i.indrelid='billium_request_nonces'::regclass))
         ORDER BY c.relname",
    ).fetch_all(&mut *owner).await?;
    assert_eq!(indexes.len(), 3);
    for (_, keys, _) in &indexes[..2] {
        assert_eq!(
            keys[..4],
            ["tenant_id", "installation_ref", "environment", "seller_ref"]
        );
    }
    assert_eq!(indexes[0].1[4..], ["causation_ref", "journal_seq"]);
    assert!(indexes[0].2.contains("'events'"));
    assert_eq!(
        indexes[1].1[4..],
        ["authority_epoch", "journal_seq", "task_id"]
    );
    assert!(indexes[1].2.contains("'queued'") && indexes[1].2.contains("'leased'"));
    assert_eq!(indexes[2].0, "ix_billium_request_nonces_expires");
    assert_eq!(indexes[2].1, ["expires_at"]);
    Ok(())
}

#[tokio::test]
async fn upgrade_preserves_seller_history_and_pending_work() -> Result {
    let (mut owner, registry, store) = installation().await?;
    let first = seed(&registry, &store, "seller-a").await?;
    let second = seed(&registry, &store, "seller-b").await?;
    let mut leases = Vec::new();
    for session in [&first, &second] {
        // The second pass also has to preserve work committed after the first upgrade.
        sqlx::raw_sql(CURRENT).execute(&mut owner).await?;
        catalog(&mut owner).await?;
        let seller = &session.scope().seller_ref;
        assert!(matches!(
            registry.reserve_nonce("host", seller, NOW).await,
            Err(Error::Replay)
        ));
        let expected = json!({"seller": seller, "minor": "1250050", "currency": "RUB"});
        let mut tx = store.begin_scoped(session, true).await.map_err(storage)?;
        let Admission::Replay(saved) = tx.start_command(&EVENT).await.map_err(storage)? else {
            return Err("previously committed command was lost".into());
        };
        assert_eq!(serde_json::from_str::<Value>(&saved)?, expected);
        let rows = tx
            .event_rows("order-1", 0, 10, true)
            .await
            .map_err(storage)?;
        assert_eq!(rows, [saved]);
        assert_eq!(tx.current_seq().await.map_err(storage)?, 2);
        let command = CommandIdentity {
            key: "observe",
            class: "observation",
            digest: "observation-request",
            opaque_digest: "observation-receipt",
            ..EVENT
        };
        let Admission::New(seq) = tx.start_command(&command).await.map_err(storage)? else {
            return Err("unexpected replay after upgrade".into());
        };
        assert_eq!(seq, 3);
        assert_eq!(
            tx.payment_fact("provider", "external", None, Some("observation"), seq)
                .await
                .map_err(storage)?,
            (true, 2)
        );
        let tasks = tx
            .lease(&["render_document".into()], 10, 60, seq)
            .await
            .map_err(storage)?;
        assert_eq!(tasks.len(), 1);
        assert_eq!(serde_json::from_str::<Value>(&tasks[0].payload)?, expected);
        leases.extend(tasks);
        tx.record_command(&command, seq, r#"{"corroborated":true}"#)
            .await
            .map_err(storage)?;
        tx.commit().await.map_err(storage)?;
    }
    // A worker holding a token across DDL must still be able to finish its task.
    let mut tx = store.begin_scoped(&first, true).await.map_err(storage)?;
    assert_eq!(tx.current_seq().await.map_err(storage)?, 3);
    let complete = CommandIdentity {
        key: "complete",
        class: "host",
        digest: "completion-request",
        opaque_digest: "completion-receipt",
        ..EVENT
    };
    let Admission::New(seq) = tx.start_command(&complete).await.map_err(storage)? else {
        return Err("completion already recorded".into());
    };
    assert_eq!(seq, 4);
    let result = r#"{"state":"done"}"#;
    let task = &leases[0];
    let kind = tx
        .update_lease(&task.task_id, &task.lease_token, Some(result), seq)
        .await
        .map_err(storage)?;
    assert_eq!(kind, "render_document");
    tx.record_command(&complete, seq, result)
        .await
        .map_err(storage)?;
    tx.commit().await.map_err(storage)?;

    // Expired nonces must be pruned in bounded batches without evicting active ones.
    let _ = registry
        .reserve_nonce("sweep", "expired-1", NOW - 120)
        .await
        .map_err(storage)?;
    let _ = registry
        .reserve_nonce("sweep", "expired-2", NOW - 120)
        .await
        .map_err(storage)?;
    let _ = registry
        .reserve_nonce("sweep", "active-1", NOW)
        .await
        .map_err(storage)?;
    assert_eq!(
        registry
            .prune_expired_nonces(NOW, 1)
            .await
            .map_err(storage)?,
        1
    );
    assert_eq!(
        registry
            .prune_expired_nonces(NOW, 10)
            .await
            .map_err(storage)?,
        1
    );
    assert_eq!(
        registry
            .prune_expired_nonces(NOW, 10)
            .await
            .map_err(storage)?,
        0
    );
    assert!(matches!(
        registry.reserve_nonce("sweep", "active-1", NOW).await,
        Err(Error::Replay)
    ));
    for (cutoff, limit) in [
        (NOW, -1),
        (NOW, 0),
        (NOW, 10_001),
        (i64::MIN, 1),
        (i64::MAX, 1),
    ] {
        assert!(matches!(
            registry.prune_expired_nonces(cutoff, limit).await,
            Err(Error::Invalid)
        ));
    }
    assert!(matches!(
        registry.reserve_nonce("sweep", "stale", 0).await,
        Err(Error::Replay)
    ));
    assert_eq!(registry.prune_due_nonces(10_000).await.map_err(storage)?, 0);
    assert_eq!(
        registry
            .prune_expired_nonces(-1, 1)
            .await
            .map_err(storage)?,
        0
    );
    assert_eq!(
        registry
            .prune_expired_nonces(NOW + 60, 10_000)
            .await
            .map_err(storage)?,
        0
    );
    // Four registration/admission nonces and the active sweep nonce expire together.
    assert_eq!(
        registry
            .prune_expired_nonces(NOW + 61, 10_000)
            .await
            .map_err(storage)?,
        5
    );
    Ok(())
}
