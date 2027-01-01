use super::{BillingSchema, StoreError};
use sqlx::{AssertSqlSafe, PgConnection, SqlSafeStr};
use sqlx_core::migrate::{Migration, MigrationType, Migrator};

const PLATFORM: &str = include_str!("../../../../migrations/platform/0001_installation_state.sql");

pub(super) fn platform_scripts() -> [(i64, &'static str, &'static str); 52] {
    [
        (1, "installation state", PLATFORM),
        (
            2,
            "financial receipts",
            include_str!("../../../../migrations/platform/0002_financial_receipts.sql"),
        ),
        (
            3,
            "opaque receipt lookup",
            include_str!("../../../../migrations/platform/0003_opaque_receipt_lookup.sql"),
        ),
        (
            4,
            "delivery and custody",
            include_str!("../../../../migrations/platform/0004_delivery_and_custody.sql"),
        ),
        (
            5,
            "feed subscriptions",
            include_str!("../../../../migrations/platform/0005_feed_subscriptions.sql"),
        ),
        (
            6,
            "module authority",
            include_str!("../../../../migrations/platform/0006_module_authority.sql"),
        ),
        (
            7,
            "ledger receivables",
            include_str!("../../../../migrations/ledger/0007_receivables.sql"),
        ),
        (
            8,
            "receivable corrections",
            include_str!("../../../../migrations/ledger/0008_receivable_corrections.sql"),
        ),
        (
            9,
            "payment observations",
            include_str!("../../../../migrations/ledger/0009_payment_observations.sql"),
        ),
        (
            10,
            "usage admission",
            include_str!("../../../../migrations/usage/0010_usage_admission.sql"),
        ),
        (
            11,
            "ledger settlements",
            include_str!("../../../../migrations/ledger/0010_settlements.sql"),
        ),
        (
            12,
            "usage aggregates",
            include_str!("../../../../migrations/usage/0011_usage_aggregates.sql"),
        ),
        (
            13,
            "rating price versions",
            include_str!("../../../../migrations/rating/0013_price_versions.sql"),
        ),
        (
            14,
            "rating runs and frozen bookings",
            include_str!("../../../../migrations/rating/0014_rating_runs.sql"),
        ),
        (
            15,
            "document finalization and legal numbering",
            include_str!("../../../../migrations/documents/0015_legal_numbering.sql"),
        ),
        (
            16,
            "schedule revisions and booked periods",
            include_str!("../../../../migrations/schedule/0015_occurrences.sql"),
        ),
        (
            17,
            "linked original-period usage corrections",
            include_str!("../../../../migrations/schedule/0017_usage_corrections.sql"),
        ),
        (
            18,
            "document rendering and delivery",
            include_str!("../../../../migrations/documents/0016_rendering.sql"),
        ),
        (
            19,
            "execution admission",
            include_str!("../../../../migrations/execution/0019_admission.sql"),
        ),
        (
            20,
            "sponsored commercial slots",
            include_str!("../../../../migrations/schedule/0019_sponsored_slots.sql"),
        ),
        (
            21,
            "provider attempts",
            include_str!("../../../../migrations/execution/0020_provider_attempt.sql"),
        ),
        (
            22,
            "callback custody and charge effects",
            include_str!("../../../../migrations/execution/0022_callback_custody.sql"),
        ),
        (
            23,
            "collection consent and dispatch authority",
            include_str!("../../../../migrations/collection/0022_consent_authority.sql"),
        ),
        (
            24,
            "dunning policy, cases and reminder work",
            include_str!("../../../../migrations/collection/0024_dunning.sql"),
        ),
        (
            25,
            "original attempt reconciliation",
            include_str!("../../../../migrations/execution/0023_reconciliation.sql"),
        ),
        (
            26,
            "fiscal policies, receipts and evidence",
            include_str!("../../../../migrations/execution/0026_fiscal.sql"),
        ),
        (
            27,
            "immutable accounting facts",
            include_str!("../../../../migrations/finbridge/0026_accounting_facts.sql"),
        ),
        (
            28,
            "accounting subscriber acknowledgments",
            include_str!("../../../../migrations/finbridge/0028_accounting_ack.sql"),
        ),
        (
            29,
            "historical subledger balances",
            include_str!("../../../../migrations/finbridge/0029_balance_checkpoints.sql"),
        ),
        (
            30,
            "scoped history archives and source aliases",
            include_str!("../../../../migrations/platform/0030_history_archive.sql"),
        ),
        (
            31,
            "recovery tail completion receipts",
            include_str!("../../../../migrations/platform/0031_history_resume.sql"),
        ),
        (
            32,
            "financial authority cutover evidence",
            include_str!("../../../../migrations/platform/0032_authority_cutover.sql"),
        ),
        (
            33,
            "partial indexes for operational metrics",
            include_str!("../../../../migrations/platform/0033_operational_indexes.sql"),
        ),
        (
            34,
            "plain metric columns for usage fact lookups",
            include_str!("../../../../migrations/usage/0034_usage_fact_metric_columns.sql"),
        ),
        (
            35,
            "authenticated callback material and fiscal backoff",
            include_str!("../../../../migrations/execution/0035_callback_material.sql"),
        ),
        (
            36,
            "guarded dunning charge progression",
            include_str!("../../../../migrations/collection/0036_dunning_charge.sql"),
        ),
        (
            37,
            "document delivery history",
            include_str!("../../../../migrations/documents/0037_delivery_history.sql"),
        ),
        (
            38,
            "commercial correction tax and credit parts",
            include_str!("../../../../migrations/schedule/0038_commercial_corrections.sql"),
        ),
        (
            39,
            "document revision links and closing types",
            include_str!("../../../../migrations/documents/0039_document_revisions.sql"),
        ),
        (
            40,
            "document storage lifecycle",
            include_str!("../../../../migrations/documents/0040_document_storage.sql"),
        ),
        (
            41,
            "callback states and actual amounts",
            include_str!("../../../../migrations/execution/0041_callback_states.sql"),
        ),
        (
            42,
            "fiscal correction basis and independent policy",
            include_str!("../../../../migrations/execution/0042_fiscal_provenance.sql"),
        ),
        (
            43,
            "host tax policy frontier",
            include_str!("../../../../migrations/rating/0043_tax_policy.sql"),
        ),
        (
            44,
            "quote snapshots and booked charges",
            include_str!("../../../../migrations/rating/0044_quote_snapshots.sql"),
        ),
        (
            45,
            "usage fact event_at index",
            include_str!("../../../../migrations/usage/0045_usage_fact_event_at.sql"),
        ),
        (
            46,
            "usage completeness range index",
            include_str!("../../../../migrations/usage/0046_usage_completeness_range.sql"),
        ),
        (
            47,
            "single-seller HTTP nonce reservations",
            include_str!("../../../../migrations/platform/0047_http_nonce.sql"),
        ),
        (
            48,
            "accounting ACK admission state and owner generation",
            include_str!("../../../../migrations/finbridge/0048_accounting_ack_admission.sql"),
        ),
        (
            49,
            "invoice payment attempt binding",
            include_str!("../../../../migrations/execution/0049_invoice_payment_attempt.sql"),
        ),
        (
            50,
            "callback reconciliation quarantine",
            include_str!("../../../../migrations/execution/0050_callback_quarantine.sql"),
        ),
        (
            51,
            "refund hold reservations",
            include_str!("../../../../migrations/execution/0051_refund_holds.sql"),
        ),
        (
            52,
            "write-off reversals",
            include_str!("../../../../migrations/ledger/0052_write_off_reversals.sql"),
        ),
    ]
}

pub(super) fn sqlx_migration(
    version: i64,
    name: &'static str,
    script: &'static str,
    quoted: &str,
) -> Migration {
    // The only substitution in the static migration is a validated, quoted identifier.
    let sql = AssertSqlSafe(script.replace("__SCHEMA__", quoted)).into_sql_str();
    Migration::new(version, name.into(), MigrationType::Simple, sql, false)
}

/// Applies checksummed platform DDL as the migration owner. Provision a separate
/// NOSUPERUSER NOBYPASSRLS billium_app role before installation. The dedicated
/// owner connection closes on return, releasing migration locks even on failure.
pub async fn migrate_platform(
    mut owner: PgConnection,
    schema: &BillingSchema,
) -> Result<(), StoreError> {
    let major: i32 = sqlx::query_scalar(
        "SELECT pg_catalog.current_setting('server_version_num')::integer / 10000",
    )
    .fetch_one(&mut owner)
    .await?;
    if major != 19 {
        return Err(StoreError::UnsupportedVersion);
    }
    let quoted = format!("\"{}\"", schema.0);
    let migrations = platform_scripts()
        .into_iter()
        .map(|(version, name, script)| sqlx_migration(version, name, script, &quoted))
        .collect();
    let mut migrator = Migrator::with_migrations(migrations);
    migrator.dangerous_set_table_name(format!("{quoted}._billium_platform_migrations"));
    migrator.create_schema(quoted).run(&mut owner).await?;
    Ok(())
}
