use super::migration::{build_legacy_migration, legacy_scripts};
use super::{BillingSchema, StoreError};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use std::fmt::Write as _;

const MANIFEST_JSON: &str = include_str!("../../../../migrations/manifest.json");
const DRIFT: &str = "RECONCILIATION_REQUIRED";

const AX_SCHEMA_MIGRATIONS_DDL: &str = "CREATE TABLE IF NOT EXISTS public.ax_schema_migrations (
  schema_namespace TEXT NOT NULL, package_name TEXT NOT NULL,
  dialect TEXT NOT NULL CHECK (dialect IN ('pg19', 'sqlite3mc')),
  version TEXT NOT NULL, sha256 TEXT NOT NULL, rendered_sha256 TEXT NOT NULL,
  owner_runtime TEXT NOT NULL CHECK (owner_runtime IN ('php', 'rust', 'shared_read')),
  min_reader_version TEXT NOT NULL, min_writer_version TEXT NOT NULL,
  adoption_source TEXT, applied_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (schema_namespace, package_name, dialect, version));
CREATE TABLE IF NOT EXISTS public.ax_schema_prefixes (
  schema_namespace TEXT NOT NULL, package_name TEXT NOT NULL, prefix TEXT NOT NULL,
  PRIMARY KEY (schema_namespace, prefix));";

const RECORD_SQL: &str = "INSERT INTO public.ax_schema_migrations
 (schema_namespace, package_name, dialect, version, sha256, rendered_sha256,
  owner_runtime, min_reader_version, min_writer_version, adoption_source)
 VALUES ($1, $2, 'pg19', $3, $4, $5, $6, $7, $8, $9)";

/// Outcome summary returned by [`migrate_platform_paritone`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParitoneMigrationReport {
    /// Versions imported from `_billium_platform_migrations` without re-execution.
    pub adopted: usize,
    /// Pending versions executed directly against the target schema.
    pub applied: usize,
    /// Total versions declared by `migrations/manifest.json`.
    pub total_versions: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: String,
    package_name: String,
    schema_namespace: String,
    dialect: String,
    owned_prefixes: Vec<String>,
    owner_runtime: String,
    min_reader_version: String,
    min_writer_version: String,
    migrations: Vec<ManifestStep>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestStep {
    version: i64,
    file: String,
    sha256: String,
    baseline: Option<String>,
    concurrently: Option<bool>,
}

struct VerifiedStep {
    version: i64,
    description: &'static str,
    template_sql: &'static str,
    template_sha256: String,
    rendered_sql: String,
    rendered_sha256: String,
}

fn drift(code: &str) -> StoreError {
    StoreError::MigrationDrift(code.to_owned())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn validate_prefixes(prefixes: &[String], others: &[String]) -> Result<(), StoreError> {
    if prefixes.is_empty() {
        return Err(drift("INVALID_PREFIX"));
    }
    for (idx, p) in prefixes.iter().enumerate() {
        let valid = p.len() >= 2
            && p.ends_with('_')
            && p.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && p.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !valid || ["pg_", "ax_", "sql_"].iter().any(|r| p.starts_with(r)) {
            return Err(drift("INVALID_PREFIX"));
        }
        if others
            .iter()
            .chain(&prefixes[..idx])
            .any(|q| p.starts_with(q) || q.starts_with(p))
        {
            return Err(drift("PREFIX_COLLISION"));
        }
    }
    Ok(())
}

fn load_verified_plan(schema: &str) -> Result<(Manifest, Vec<VerifiedStep>), StoreError> {
    let m: Manifest = serde_json::from_str(MANIFEST_JSON)
        .map_err(|err| StoreError::MigrationDrift(format!("INVALID_MANIFEST: {err}")))?;
    validate_prefixes(&m.owned_prefixes, &[])?;
    let scripts = legacy_scripts();
    if m.format != "paritone-migrations.v1"
        || m.dialect != "pg19"
        || m.owner_runtime != "rust"
        || m.package_name.is_empty()
        || m.schema_namespace.is_empty()
        || m.min_reader_version.is_empty()
        || m.min_writer_version.is_empty()
        || m.migrations.len() != scripts.len()
    {
        return Err(drift("INVALID_MANIFEST"));
    }
    let mut steps = Vec::with_capacity(scripts.len());
    let mut last_ver = 0_i64;
    for (step, (version, description, template_sql)) in m.migrations.iter().zip(scripts) {
        let valid_file = step.file.ends_with(".sql")
            && step.file.len() > 4
            && step.file[..step.file.len() - 4]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if step.version != version
            || step.version <= last_ver
            || !valid_file
            || step.baseline.is_some()
            || step.concurrently == Some(true)
        {
            return Err(drift("INVALID_MANIFEST"));
        }
        let template_sha256 = sha256_hex(template_sql.as_bytes());
        if template_sha256 != step.sha256 {
            return Err(drift(DRIFT));
        }
        last_ver = step.version;
        let rendered_sql = template_sql.replace("__SCHEMA__", schema);
        let rendered_sha256 = sha256_hex(rendered_sql.as_bytes());
        steps.push(VerifiedStep {
            version,
            description,
            template_sql,
            template_sha256,
            rendered_sql,
            rendered_sha256,
        });
    }
    Ok((m, steps))
}

async fn record_step(
    conn: &mut PgConnection,
    schema: &str,
    m: &Manifest,
    s: &VerifiedStep,
    source: &str,
) -> Result<(), StoreError> {
    sqlx::query(RECORD_SQL)
        .bind(schema)
        .bind(&m.package_name)
        .bind(s.version.to_string())
        .bind(&s.template_sha256)
        .bind(&s.rendered_sha256)
        .bind(&m.owner_runtime)
        .bind(&m.min_reader_version)
        .bind(&m.min_writer_version)
        .bind(source)
        .execute(conn)
        .await?;
    Ok(())
}

/// Applies `migrations/manifest.json` on PostgreSQL 19 into `schema`, recording
/// history in `public.ax_schema_migrations` and adopting any existing rows from
/// `"{schema}"._billium_platform_migrations` (`adoption_source = 'legacy_adopt'`)
/// without re-executing already-applied migrations.
pub async fn migrate_platform_paritone(
    mut owner: PgConnection,
    schema: &BillingSchema,
) -> Result<ParitoneMigrationReport, StoreError> {
    let ns = schema.as_str();
    if !ns.as_bytes().first().is_some_and(u8::is_ascii_lowercase) {
        return Err(StoreError::InvalidSchema);
    }
    let ver: i32 =
        sqlx::query_scalar("SELECT pg_catalog.current_setting('server_version_num')::integer")
            .fetch_one(&mut owner)
            .await?;
    if ver < 190_000 || ver / 10_000 != 19 {
        return Err(StoreError::UnsupportedVersion);
    }
    let probe = sqlx::query("SHOW pool_mode").execute(&mut owner).await;
    if !matches!(probe, Err(sqlx::Error::Database(ref e)) if e.code().as_deref() == Some("42704")) {
        return Err(drift("DIRECT_DSN_REQUIRED"));
    }

    let (m, steps) = load_verified_plan(ns)?;
    let quoted = format!("\"{ns}\"");
    sqlx::query("SELECT pg_catalog.pg_advisory_lock(pg_catalog.hashtextextended('ax_mig:' || $1 || ':' || $2, 0))")
        .bind(ns)
        .bind(&m.package_name)
        .execute(&mut owner)
        .await?;

    let mut tx = owner.begin().await?;
    sqlx::query("SELECT pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtextextended('ax_schema_prefixes', 0))")
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(AssertSqlSafe(format!(
        "CREATE SCHEMA IF NOT EXISTS {quoted}"
    )))
    .execute(&mut *tx)
    .await?;
    sqlx::raw_sql(AX_SCHEMA_MIGRATIONS_DDL)
        .execute(&mut *tx)
        .await?;

    let others: Vec<String> = sqlx::query_scalar(
        "SELECT prefix FROM public.ax_schema_prefixes WHERE schema_namespace = $1 AND package_name <> $2",
    )
    .bind(ns)
    .bind(&m.package_name)
    .fetch_all(&mut *tx)
    .await?;
    validate_prefixes(&m.owned_prefixes, &others)?;
    sqlx::query(
        "INSERT INTO public.ax_schema_prefixes (schema_namespace, package_name, prefix)
         SELECT $1, $2, unnest($3::text[]) ON CONFLICT DO NOTHING",
    )
    .bind(ns)
    .bind(&m.package_name)
    .bind(&m.owned_prefixes)
    .execute(&mut *tx)
    .await?;

    let history: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT version, sha256, rendered_sha256 FROM public.ax_schema_migrations
         WHERE schema_namespace = $1 AND package_name = $2 AND dialect = 'pg19'
         ORDER BY length(version), version",
    )
    .bind(ns)
    .bind(&m.package_name)
    .fetch_all(&mut *tx)
    .await?;
    if history.len() > steps.len()
        || steps.iter().zip(&history).any(|(s, (v, t, r))| {
            s.version.to_string() != *v || s.template_sha256 != *t || s.rendered_sha256 != *r
        })
    {
        return Err(drift(DRIFT));
    }

    let has_legacy: bool = sqlx::query_scalar("SELECT pg_catalog.to_regclass($1) IS NOT NULL")
        .bind(format!("{quoted}._billium_platform_migrations"))
        .fetch_one(&mut *tx)
        .await?;
    let mut adopted = 0_usize;
    if has_legacy {
        let q = format!(
            "SELECT version, success, checksum FROM {quoted}._billium_platform_migrations ORDER BY version"
        );
        let legacy: Vec<(i64, bool, Vec<u8>)> =
            sqlx::query_as(AssertSqlSafe(q)).fetch_all(&mut *tx).await?;
        if legacy.len() > steps.len() {
            return Err(drift(DRIFT));
        }
        for (s, (v, ok, csum)) in steps.iter().zip(&legacy) {
            let exp = build_legacy_migration(s.version, s.description, s.template_sql, &quoted);
            if !*ok || *v != s.version || csum.as_slice() != exp.checksum.as_ref() {
                return Err(drift(DRIFT));
            }
        }
        for step in &steps[history.len()..legacy.len().max(history.len())] {
            record_step(&mut tx, ns, &m, step, "legacy_adopt").await?;
            adopted += 1;
        }
    }
    tx.commit().await?;

    let mut applied = 0_usize;
    for step in &steps[history.len() + adopted..] {
        let mut stx = owner.begin().await?;
        sqlx::query(
            "SELECT pg_catalog.set_config('search_path', quote_ident($1) || ',public', false)",
        )
        .bind(ns)
        .execute(&mut *stx)
        .await?;
        sqlx::raw_sql(AssertSqlSafe(step.rendered_sql.as_str()))
            .execute(&mut *stx)
            .await?;
        sqlx::raw_sql("SET search_path = public")
            .execute(&mut *stx)
            .await?;
        record_step(&mut stx, ns, &m, step, "executed").await?;
        stx.commit().await?;
        applied += 1;
    }

    Ok(ParitoneMigrationReport {
        adopted,
        applied,
        total_versions: steps.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::{StoreError, load_verified_plan, validate_prefixes};

    #[test]
    fn manifest_and_prefix_contracts_hold() -> Result<(), StoreError> {
        let (ma, sa) = load_verified_plan("billium_a")?;
        let (_, sb) = load_verified_plan("billium_b")?;
        assert_eq!(
            (ma.format.as_str(), ma.dialect.as_str()),
            ("paritone-migrations.v1", "pg19")
        );
        assert_eq!(
            (ma.owned_prefixes.as_slice(), sa.len(), sb.len()),
            (&["billium_".to_owned()][..], 46, 46)
        );
        assert_eq!(sa[0].template_sha256, sb[0].template_sha256);
        assert_ne!(sa[0].rendered_sha256, sb[0].rendered_sha256);
        assert!(validate_prefixes(&["billium_".to_owned()], &[]).is_ok());
        for bad in ["pg_custom_", "ax_custom_", "sql_custom_"] {
            assert!(validate_prefixes(&[bad.to_owned()], &[]).is_err());
        }
        assert!(
            validate_prefixes(&["billium_ledger_".to_owned()], &["billium_".to_owned()]).is_err()
        );
        Ok(())
    }
}
