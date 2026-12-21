//! PG19 integration tests for Paritone multi-schema installation and `legacy_adopt`
//! over `_billium_platform_migrations` without modifying published SQL files.
#[path = "support/admission_evidence.rs"]
mod admission_evidence;
use billium_core::PrefixedUlid;
use billium_store_pg::{
    BillingSchema, ParitoneMigrationReport, PgStore, StoreError, TenantScope, migrate_platform,
    migrate_platform_paritone,
};
use billium_testkit::TestPg19;
use sha2::{Digest, Sha256};
use sqlx::{
    AssertSqlSafe, Connection, PgConnection, SqlSafeStr,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use sqlx_core::migrate::{Migration, MigrationType, Migrator};
use std::{error::Error, fmt::Write as _, fs, path::Path};

const TENANT: &str = "ten_01J00000000000000000000000";
const PACKAGE_NAME: &str = "axiomasoft/billium-rust";
const EXPECTED_COUNT: usize = 46;
const PARTIAL_LEGACY_COUNT: usize = 6;

type HistoryRow = (String, String, String, String, String, String);

async fn owner_conn(pg: &TestPg19) -> Result<PgConnection, Box<dyn Error>> {
    Ok(PgConnection::connect_with(&pg.admin_url().parse::<PgConnectOptions>()?).await?)
}

async fn ensure_restricted_role(pg: &TestPg19) -> Result<(), Box<dyn Error>> {
    let mut admin = owner_conn(pg).await?;
    let ver: i32 =
        sqlx::query_scalar("SELECT pg_catalog.current_setting('server_version_num')::integer")
            .fetch_one(&mut admin)
            .await?;
    assert!(ver >= 190_000, "expected PostgreSQL 19+, got {ver}");
    sqlx::raw_sql(
        "DO $$ BEGIN PERFORM pg_catalog.pg_advisory_xact_lock(424242);
         IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'billium_app') THEN
             CREATE ROLE billium_app LOGIN PASSWORD 'fixture' NOSUPERUSER NOBYPASSRLS;
         END IF; END $$;",
    )
    .execute(&mut admin)
    .await?;
    Ok(())
}

async fn app_store(pg: &TestPg19, schema: &BillingSchema) -> Result<PgStore, Box<dyn Error>> {
    let opts = pg
        .admin_url()
        .parse::<PgConnectOptions>()?
        .username("billium_app")
        .password("fixture");
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await?;
    Ok(PgStore::new(pool, schema.clone()))
}

async fn seed_installation(
    store: &PgStore,
    scope: &TenantScope,
    seq: u64,
    inst: &str,
    inc: i64,
) -> Result<(), Box<dyn Error>> {
    let id = PrefixedUlid::from_parts("ins", 0, 0, seq)?;
    let mut tx = store.begin_write(scope).await?;
    sqlx::query("INSERT INTO billium_installation_state (id, tenant_id, installation_ref, incarnation) VALUES ($1, $2, $3, $4)")
        .bind(id.as_str()).bind(TENANT).bind(inst).bind(inc).execute(tx.conn()).await?;
    tx.commit().await?;
    Ok(())
}

async fn fetch_history(
    admin: &mut PgConnection,
    schema: &str,
) -> Result<Vec<HistoryRow>, Box<dyn Error>> {
    Ok(sqlx::query_as(
        "SELECT version, sha256, rendered_sha256, dialect, owner_runtime, adoption_source
         FROM public.ax_schema_migrations WHERE schema_namespace = $1 AND package_name = $2
         ORDER BY length(version), version",
    )
    .bind(schema)
    .bind(PACKAGE_NAME)
    .fetch_all(admin)
    .await?)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

fn report(adopted: usize, applied: usize) -> ParitoneMigrationReport {
    ParitoneMigrationReport {
        adopted,
        applied,
        total_versions: EXPECTED_COUNT,
    }
}

async fn run_paritone(
    pg: &TestPg19,
    schema: &BillingSchema,
) -> Result<ParitoneMigrationReport, StoreError> {
    let opts = pg
        .admin_url()
        .parse::<PgConnectOptions>()
        .map_err(|_| StoreError::InvalidSchema)?;
    migrate_platform_paritone(PgConnection::connect_with(&opts).await?, schema).await
}

async fn count_installations(store: &PgStore, scope: &TenantScope) -> Result<i64, Box<dyn Error>> {
    let mut tx = store.begin_read(scope).await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM billium_installation_state")
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(count)
}

#[tokio::test]
async fn clean_install_into_two_distinct_schemas_in_one_database() -> Result<(), Box<dyn Error>> {
    let pg = TestPg19::shared()?;
    ensure_restricted_role(pg).await?;

    let schema_a = BillingSchema::new("billium_a")?;
    let schema_b = BillingSchema::new("billium_b")?;
    assert_eq!(
        run_paritone(pg, &schema_a).await?,
        report(0, EXPECTED_COUNT)
    );
    assert_eq!(
        run_paritone(pg, &schema_b).await?,
        report(0, EXPECTED_COUNT)
    );
    assert_eq!(run_paritone(pg, &schema_a).await?, report(0, 0));
    assert_eq!(run_paritone(pg, &schema_b).await?, report(0, 0));
    let mut admin = owner_conn(pg).await?;
    let (rows_a, rows_b) = (
        fetch_history(&mut admin, "billium_a").await?,
        fetch_history(&mut admin, "billium_b").await?,
    );
    assert_eq!(
        (rows_a.len(), rows_b.len()),
        (EXPECTED_COUNT, EXPECTED_COUNT)
    );
    for (idx, (a, b)) in rows_a.iter().zip(&rows_b).enumerate() {
        let ver = (idx + 1).to_string();
        assert_eq!((&a.0, &b.0, &a.1), (&ver, &ver, &b.1));
        assert_ne!(a.2, b.2, "rendered sha256 must differ across schemas");
        assert_eq!(
            (
                a.3.as_str(),
                a.4.as_str(),
                a.5.as_str(),
                b.3.as_str(),
                b.4.as_str(),
                b.5.as_str()
            ),
            ("pg19", "rust", "executed", "pg19", "rust", "executed")
        );
    }
    let scope = TenantScope::new(TENANT, "inst-multi", "seller-a", "test")?;
    let (store_a, store_b) = (
        app_store(pg, &schema_a).await?,
        app_store(pg, &schema_b).await?,
    );
    seed_installation(&store_a, &scope, 1, "inst-multi", 4).await?;
    assert_eq!(
        (
            count_installations(&store_a, &scope).await?,
            count_installations(&store_b, &scope).await?
        ),
        (1, 0)
    );
    Ok(())
}

#[tokio::test]
async fn legacy_adopt_imports_existing_history_without_reexecution() -> Result<(), Box<dyn Error>> {
    let pg = TestPg19::shared()?;
    ensure_restricted_role(pg).await?;

    let schema = BillingSchema::new("billium_legacy")?;
    migrate_platform(owner_conn(pg).await?, &schema).await?;
    let scope = TenantScope::new(TENANT, "inst-legacy", "seller-a", "test")?;
    let store = app_store(pg, &schema).await?;
    seed_installation(&store, &scope, 7, "inst-legacy", 7).await?;
    assert_eq!(run_paritone(pg, &schema).await?, report(EXPECTED_COUNT, 0));
    assert_eq!(run_paritone(pg, &schema).await?, report(0, 0));
    let mut admin = owner_conn(pg).await?;
    let rows = fetch_history(&mut admin, "billium_legacy").await?;
    assert_eq!(rows.len(), EXPECTED_COUNT);
    assert!(
        rows.iter()
            .all(|r| r.3 == "pg19" && r.4 == "rust" && r.5 == "legacy_adopt")
    );
    let mut read = store.begin_read(&scope).await?;
    let inc: i64 = sqlx::query_scalar(
        "SELECT incarnation FROM billium_installation_state WHERE installation_ref = 'inst-legacy'",
    )
    .fetch_one(read.conn())
    .await?;
    read.commit().await?;
    assert_eq!(inc, 7);
    Ok(())
}

#[tokio::test]
async fn legacy_adopt_partial_history_adopts_prefix_and_executes_remainder()
-> Result<(), Box<dyn Error>> {
    let pg = TestPg19::shared()?;
    ensure_restricted_role(pg).await?;

    let schema = BillingSchema::new("billium_partial")?;
    install_prefix(pg, &schema, PARTIAL_LEGACY_COUNT).await?;

    assert_eq!(
        run_paritone(pg, &schema).await?,
        report(PARTIAL_LEGACY_COUNT, EXPECTED_COUNT - PARTIAL_LEGACY_COUNT)
    );
    let mut admin = owner_conn(pg).await?;
    let rows = fetch_history(&mut admin, "billium_partial").await?;
    assert_eq!(rows.len(), EXPECTED_COUNT);
    for (idx, row) in rows.iter().enumerate() {
        assert_eq!(row.0, (idx + 1).to_string());
        let expected = if idx < PARTIAL_LEGACY_COUNT {
            "legacy_adopt"
        } else {
            "executed"
        };
        assert_eq!(row.5, expected);
    }
    Ok(())
}

#[tokio::test]
async fn legacy_adopt_rejects_corrupted_checksum_and_checks_manifest_files()
-> Result<(), Box<dyn Error>> {
    let pg = TestPg19::shared()?;
    ensure_restricted_role(pg).await?;

    let schema = BillingSchema::new("billium_tampered")?;
    migrate_platform(owner_conn(pg).await?, &schema).await?;

    let mut admin = owner_conn(pg).await?;
    sqlx::query(
        "UPDATE \"billium_tampered\"._billium_platform_migrations
         SET checksum = decode('deadbeef', 'hex') WHERE version = 1",
    )
    .execute(&mut admin)
    .await?;

    let err = run_paritone(pg, &schema).await.err();
    assert!(
        matches!(err, Some(StoreError::MigrationDrift(ref code)) if code == "RECONCILIATION_REQUIRED"),
        "expected RECONCILIATION_REQUIRED on tampered legacy checksum, got {err:?}"
    );
    assert!(
        fetch_history(&mut admin, "billium_tampered")
            .await?
            .is_empty()
    );

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    let manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("manifest.json"))?)?;
    let steps = manifest["migrations"]
        .as_array()
        .ok_or("missing migrations")?;
    assert_eq!(steps.len(), EXPECTED_COUNT);
    for (idx, step) in steps.iter().enumerate() {
        let file = step["file"].as_str().ok_or("missing file")?;
        let link = root.join("pg19").join(file);
        assert!(
            fs::read_link(&link)?.starts_with(".."),
            "pg19/{file} must link to original SQL"
        );
        let bytes = fs::read(&link)?;
        assert!(
            std::str::from_utf8(&bytes)?.contains("__SCHEMA__"),
            "{file} missing __SCHEMA__"
        );
        assert_eq!(step["version"].as_u64(), Some((idx + 1) as u64));
        assert_eq!(step["sha256"].as_str(), Some(sha256_hex(&bytes).as_str()));
    }
    Ok(())
}

async fn install_prefix(
    pg: &TestPg19,
    schema: &BillingSchema,
    count: usize,
) -> Result<(), Box<dyn Error>> {
    let quoted = format!("\"{}\"", schema.as_str());
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    let manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("manifest.json"))?)?;
    let steps = manifest["migrations"]
        .as_array()
        .ok_or("missing migrations")?;
    let mut prefix = Vec::with_capacity(count);
    for (idx, step) in steps.iter().take(count).enumerate() {
        let file = step["file"].as_str().ok_or("missing file")?;
        let raw = fs::read_to_string(root.join("pg19").join(file))?;
        let sql = AssertSqlSafe(raw.replace("__SCHEMA__", &quoted)).into_sql_str();
        prefix.push(Migration::new(
            i64::try_from(idx + 1)?,
            format!("partial-{idx}").into(),
            MigrationType::Simple,
            sql,
            false,
        ));
    }
    let mut migrator = Migrator::with_migrations(prefix);
    migrator.dangerous_set_table_name(format!("{quoted}._billium_platform_migrations"));
    let mut owner = owner_conn(pg).await?;
    migrator.create_schema(quoted).run(&mut owner).await?;

    Ok(())
}

#[tokio::test]
async fn populated_usage_rewrites_resume_after_a_blocked_step() -> Result<(), Box<dyn Error>> {
    use admission_evidence::{ENRICHED, HostEvidence, install_modules, submission};
    use billium_ports::CommandBus;
    use billium_store_pg::{PgUsage, UsageContext};

    let pg = TestPg19::shared()?;
    ensure_restricted_role(pg).await?;
    let schema = BillingSchema::new("usage_rewrite")?;
    install_prefix(pg, &schema, 44).await?;
    let store = app_store(pg, &schema).await?;
    let ctx = UsageContext {
        scope: TenantScope::new(TENANT, "usage-installation", "seller-1", "test")?,
        sources: vec!["tariffler".into()],
    };
    install_modules(&store, &ctx.scope).await?;
    let host = HostEvidence {
        lookups: Default::default(),
    };
    let usage = PgUsage::new(store.clone(), &host);
    let first = usage
        .dispatch(&ctx, "submit", submission(1, ENRICHED)?)
        .await
        .map_err(|p| p.title)?;
    assert!(!first.replayed);

    // Pre-rewrite JSON includes a value outside bigint, allowed by the old table.
    let mut seed = store.begin_write(&ctx.scope).await?;
    sqlx::raw_sql(r#"INSERT INTO billium_usage_source_head (id,source_ref)
            VALUES ('ush_01J00000000000000000000000','tariffler');
        INSERT INTO billium_usage_source_completeness (id,source_ref,evidence_seq,body) VALUES
            ('usc_01J00000000000000000000001','tariffler',1,'{"rangeStartMicros":-42,"rangeEndMicros":"12"}'),
            ('usc_01J00000000000000000000002','tariffler',2,'{"rangeStartMicros":0,"rangeEndMicros":"9999999999999999999"}')"#)
        .execute(seed.conn()).await?;
    seed.commit().await?;

    // A real reader keeps the table lock for 0046 while 0045 can commit.
    let mut reader = store.begin_read(&ctx.scope).await?;
    let evidence = "SELECT body FROM billium_usage_source_completeness ORDER BY evidence_seq";
    let before: Vec<String> = sqlx::query_scalar(evidence)
        .fetch_all(reader.conn())
        .await?;
    let mut owner = owner_conn(pg).await?;
    sqlx::raw_sql("SET lock_timeout='500ms'; SET TIME ZONE 'Asia/Tokyo'; SET DateStyle='SQL, DMY'")
        .execute(&mut owner)
        .await?;
    let blocked = migrate_platform_paritone(owner, &schema).await;
    reader.commit().await?;
    assert!(
        matches!(blocked, Err(StoreError::Database(sqlx::Error::Database(ref e))) if e.code().as_deref()==Some("55P03")),
        "{blocked:?}"
    );
    let mut admin = owner_conn(pg).await?;
    let history = fetch_history(&mut admin, schema.as_str()).await?;
    assert_eq!(history.len(), 45);
    assert_eq!(history[44].5, "executed");
    assert_eq!(
        run_paritone(pg, &schema).await?,
        report(0, EXPECTED_COUNT - 45)
    );
    assert_eq!(run_paritone(pg, &schema).await?, report(0, 0));
    let after = fetch_history(&mut admin, schema.as_str()).await?;
    assert_eq!(after.len(), EXPECTED_COUNT);
    assert_eq!(&after[..45], history);

    let mut tx = store.begin_read(&ctx.scope).await?;
    let bodies: Vec<String> = sqlx::query_scalar(evidence).fetch_all(tx.conn()).await?;
    assert_eq!(bodies, before);
    let bounds: Vec<(i64, Option<i64>)> = sqlx::query_as(
        "SELECT range_start_micros, range_end_micros
         FROM billium_usage_source_completeness ORDER BY evidence_seq",
    )
    .fetch_all(tx.conn())
    .await?;
    assert_eq!(bounds, [(-42, Some(12)), (0, None)]);
    let facts: Vec<(Vec<u8>, bool)> = sqlx::query_as(
        "SELECT original,event_at=TIMESTAMPTZ '2026-10-17 10:00:00+00' FROM billium_usage_fact",
    )
    .fetch_all(tx.conn())
    .await?;
    assert_eq!(facts, [(ENRICHED.to_vec(), true)]);
    tx.commit().await?;
    let replay = usage
        .dispatch(&ctx, "retry", submission(2, ENRICHED)?)
        .await
        .map_err(|p| p.title)?;
    assert!(replay.replayed);
    assert_eq!(replay.body, first.body);
    Ok(())
}
