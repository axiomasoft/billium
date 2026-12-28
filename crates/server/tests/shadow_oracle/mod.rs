//! Self-contained shadow-oracle (`39cf0ef4` -> `a3910f44`) vs independent direct-import rehearsal.
mod direct_import;
pub(crate) mod overage;

use super::live::{Host, Result};
use billium_api::LedgerHost;
use billium_core::scan_json_strict;
use billium_import::legacy_39cf0ef4::{LookupRow, PROFILE, SCHEMA_HASH};
use billium_ports::CommandBus;
use billium_store_pg::multiseller::Store;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection, SqlSafeStr};
use std::collections::BTreeMap;

pub(super) const SCHOOL: &str = "seller:school:1";
const DONOR_FIXTURE: &[u8] = include_bytes!("../fixtures/donor_39cf0ef4_vs_a3910f44.json");

#[derive(Deserialize)]
pub(super) struct DonorFixture {
    pub(super) source_rev: String,
    pub(super) oracle_rev: String,
    pub(super) source_migrations: Vec<SourceMigration>,
    pub(super) oracle_upgrades: Vec<UpgradeMigration>,
}

#[derive(Deserialize)]
pub(super) struct SourceMigration {
    pub(super) name: String,
    pub(super) source_sha256: String,
    pub(super) oracle_sha256: String,
    pub(super) source_ops_sha256: String,
    pub(super) oracle_ops_sha256: String,
    pub(super) within_transaction: bool,
    pub(super) sql: String,
}

#[derive(Deserialize)]
pub(super) struct UpgradeMigration {
    pub(super) within_transaction: bool,
    pub(super) sql: String,
}

type Manifest = BTreeMap<String, (i64, String)>;

async fn run_sql(db: &mut PgConnection, schema: &str, within_tx: bool, sql: &str) -> Result {
    let safe = AssertSqlSafe(sql.replace("__SCHEMA__", schema)).into_sql_str();
    if within_tx {
        let mut tx = db.begin().await?;
        sqlx::raw_sql(safe).execute(&mut *tx).await?;
        tx.commit().await?;
    } else {
        sqlx::raw_sql(safe).execute(&mut *db).await?;
    }
    Ok(())
}

async fn apply_base(db: &mut PgConnection, schema: &str, fixture: &DonorFixture) -> Result {
    let create = AssertSqlSafe(format!("CREATE SCHEMA {schema}")).into_sql_str();
    sqlx::raw_sql(create).execute(&mut *db).await?;
    for m in &fixture.source_migrations {
        run_sql(db, schema, m.within_transaction, &m.sql).await?;
    }
    Ok(())
}

async fn schema_tables(db: &mut PgConnection, schema: &str) -> Result<Vec<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT relname::text, format('%I.%I', nspname, relname) FROM pg_class
         JOIN pg_namespace ON relnamespace = pg_namespace.oid
         WHERE nspname = $1 AND relkind IN ('r', 'p') ORDER BY relname",
    )
    .bind(schema)
    .fetch_all(&mut *db)
    .await?)
}

async fn manifest(db: &mut PgConnection, schema: &str, expected_tables: usize) -> Result<Manifest> {
    let tables = schema_tables(db, schema).await?;
    assert_eq!(tables.len(), expected_tables, "{schema}");
    let mut result = BTreeMap::new();
    for (name, quoted) in tables {
        let q = AssertSqlSafe(format!(
            "SELECT count(*), coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)), '[]')::text FROM {quoted} t"
        ))
        .into_sql_str();
        let (n, rows): (i64, String) = sqlx::query_as(q).fetch_one(&mut *db).await?;
        result.insert(
            name,
            (n, scan_json_strict(rows.as_bytes())?.envelope_digest("")?),
        );
    }
    Ok(result)
}

async fn seed_source_history(db: &mut PgConnection, schema: &str) -> Result {
    let d = format!("sha256:{}", "a".repeat(64));
    let scope = format!(
        r#"{{"installationRef":"inst","sellerRef":"{SCHOOL}","environment":"test","intentOwnerNamespace":null,"sourceAuthority":null}}"#
    );
    let sql = format!(
        "INSERT INTO {schema}.billium_idempotency_receipt
            (environment,seller_ref,command_kind,command_key,digest,outcome,result,financial_scope,created_at,completed_at)
         VALUES
            ('test','{SCHOOL}','invoice.issue','key-1','{d}','accepted',
             jsonb_build_object('class','invoice','body',jsonb_build_object('receiptRef','saved-1')),
             '{scope}','2026-12-01T00:00:00Z','2026-12-01T00:00:01Z'),
            ('test','{SCHOOL}','ledger.allocate','key-2','{d}','accepted',
             jsonb_build_object('class','allocate','body',jsonb_build_object('receiptRef','saved-2')),
             '{scope}','2026-12-01T00:00:02Z','2026-12-01T00:00:03Z'),
            ('test','{SCHOOL}','payment.observe','key-3','{d}','accepted',
             jsonb_build_object('class','payment','body',jsonb_build_object('receiptRef','saved-3')),
             '{scope}','2026-12-01T00:00:04Z','2026-12-01T00:00:05Z'),
            ('test','{SCHOOL}','payment.refund','key-refused','{d}','refused',
             jsonb_build_object('problem','billium.authorization.capacity_exceeded','detail','refused'),
             '{scope}','2026-12-01T00:00:06Z','2026-12-01T00:00:07Z');
         INSERT INTO {schema}.billium_allocation_receipt
            (installation_ref,seller_ref,environment,billing_account_ref,currency,receipt_ref,kind,
             semantic_digest,body,created_at)
         VALUES
            ('inst','{SCHOOL}','test','acct-1','RUB','saved-1','obligation',
             '{d}',jsonb_build_object('amountMinor','6000','currency','RUB'),'2026-12-01T00:00:01Z'),
            ('inst','{SCHOOL}','test','acct-1','RUB','saved-2','allocation',
             '{d}',jsonb_build_object('amountMinor','4000','currency','RUB'),'2026-12-01T00:00:03Z');
         INSERT INTO {schema}.billium_obligation
            (installation_ref,seller_ref,environment,billing_account_ref,currency,obligation_ref,basis_ref,
             customer_ref,component_ref,amount_due_minor,terms_digest,semantic_digest,receipt_ref,created_at)
         VALUES
            ('inst','{SCHOOL}','test','acct-1','RUB','obl_01J00000000000000000000011','order-1',
             'buyer-1','seat',6000,'{d}','{d}','saved-1','2026-12-01T00:00:01Z'),
            ('inst','{SCHOOL}','test','acct-1','RUB','obl_01J00000000000000000000012','order-2',
             'buyer-1','overage',4000,'{d}','{d}','saved-2','2026-12-01T00:00:03Z');
         INSERT INTO {schema}.billium_invoice
            (installation_ref,seller_ref,environment,billing_account_ref,currency,invoice_ref,customer_ref,
             status,subtotal_minor,tax_minor,total_minor,issued_at,created_at)
         VALUES
            ('inst','{SCHOOL}','test','acct-1','RUB','inv_01J00000000000000000000011','buyer-1',
             'issued',6000,0,6000,'2026-12-01T00:00:01Z','2026-12-01T00:00:01Z');
         INSERT INTO {schema}.billium_document_series
            (seller_ref,environment,series_ref,document_type,period_key,period_policy,timezone,prefix,
             padding,legal_entity_revision,next_number,active,series_digest,created_at,updated_at)
         VALUES
            ('{SCHOOL}','test','inv-main','invoice','2026','yearly','UTC','INV-2026-',
             6,1,2,true,'{d}','2026-12-01T00:00:00Z','2026-12-01T00:00:01Z');"
    );
    sqlx::raw_sql(AssertSqlSafe(sql).into_sql_str())
        .execute(&mut *db)
        .await?;
    Ok(())
}

async fn export_all_tables(
    db: &mut PgConnection,
    source: &str,
    expected_tables: usize,
) -> Result<BTreeMap<String, Vec<Value>>> {
    let tables = schema_tables(db, source).await?;
    assert_eq!(tables.len(), expected_tables, "{source}");
    let mut exported: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (name, quoted) in &tables {
        let q = AssertSqlSafe(format!(
            "SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)), '[]')::text FROM {quoted} t"
        ))
        .into_sql_str();
        let raw: String = sqlx::query_scalar(q).fetch_one(&mut *db).await?;
        let rows: Vec<Value> = scan_json_strict(raw.as_bytes())?.decode()?;
        exported.insert(name.clone(), rows);
    }
    Ok(exported)
}

async fn insert_table_rows(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    target: &str,
    name: &str,
    rows: &[Value],
) -> Result {
    if rows.is_empty() {
        return Ok(());
    }
    let cols: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I', a.attname) FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = $1 AND c.relname = $2
           AND a.attnum > 0 AND NOT a.attisdropped AND a.attgenerated = '' ORDER BY a.attnum",
    )
    .bind(target)
    .bind(name)
    .fetch_all(&mut **tx)
    .await?;
    let list = cols.join(", ");
    let insert = AssertSqlSafe(format!(
        "INSERT INTO {target}.{name} ({list}) OVERRIDING SYSTEM VALUE
         SELECT {list} FROM jsonb_populate_recordset(null::{target}.{name}, $1::jsonb)"
    ))
    .into_sql_str();
    sqlx::query(insert)
        .bind(serde_json::to_string(rows)?)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn copy_schema_tables(
    db: &mut PgConnection,
    source: &str,
    target: &str,
    expected_tables: usize,
) -> Result {
    let exported = export_all_tables(db, source, expected_tables).await?;
    let mut tx = db.begin().await?;
    sqlx::query("SET LOCAL session_replication_role = 'replica'")
        .execute(&mut *tx)
        .await?;
    for (name, rows) in &exported {
        insert_table_rows(&mut tx, target, name, rows).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn materialize_tables(
    db: &mut PgConnection,
    target: &str,
    tables: &BTreeMap<String, Vec<Value>>,
) -> Result {
    const ORDER: [&str; 8] = [
        "billium_event_contract",
        "billium_outbox_watermark",
        "billium_idempotency_receipt",
        "billium_allocation_receipt",
        "billium_obligation",
        "billium_invoice",
        "billium_document_series",
        "billium_opaque_receipt_lookup",
    ];
    let mut tx = db.begin().await?;
    for name in ORDER {
        if let Some(rows) = tables.get(name) {
            insert_table_rows(&mut tx, target, name, rows).await?;
        }
    }
    for (name, rows) in tables {
        if !ORDER.contains(&name.as_str()) {
            insert_table_rows(&mut tx, target, name, rows).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

async fn index_and_verify_receipts(host: &mut Host, rows: Vec<LookupRow>) -> Result {
    let session = host.admit().await?;
    let index = LedgerHost::legacy_receipt_index(Store::new(host.app.clone()));
    let mut tx = host.owner.begin().await?;
    for row in &rows {
        assert_eq!(row.profile(), (PROFILE, SCHEMA_HASH));
        sqlx::query(
            "INSERT INTO billium_opaque_receipt_lookup SELECT r.* FROM
             jsonb_populate_record(null::billium_opaque_receipt_lookup, $1::jsonb || jsonb_build_object('created_at', now())) r",
        )
        .bind(json!(row).to_string())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    for row in rows {
        let digest = row.opaque_digest().to_owned();
        let expected = row.source().command_key.clone();
        index
            .dispatch(&session, &digest, row)
            .await
            .map_err(|e| format!("{e:?}"))?;
        let verify = json!({"query": "verifyLegacyReceipt", "opaqueDigest": digest});
        let reply = host.post("receipts/find-command", verify, 200).await?;
        assert_eq!(reply["receipt"]["command_key"], expected);
        assert_eq!(reply["receipt"]["hash_profile"], PROFILE);
        assert_eq!(reply["receipt"]["schema_hash"], SCHEMA_HASH);
    }
    Ok(())
}

pub(super) async fn rehearse(host: &mut Host) -> Result {
    let fixture: DonorFixture = scan_json_strict(DONOR_FIXTURE)?.decode()?;
    assert_eq!(
        fixture.source_rev,
        "39cf0ef4ef564e80561c64ed8672a4d4ce89efd5"
    );
    assert_eq!(
        fixture.oracle_rev,
        "a3910f4407d253e0277cb75ee8fb3abe20a08654"
    );

    // 1. Independently populated historical 39cf0ef4 source (152 tables).
    apply_base(&mut host.owner, "source_39cf", &fixture).await?;
    seed_source_history(&mut host.owner, "source_39cf").await?;
    let source_manifest = manifest(&mut host.owner, "source_39cf", 152).await?;

    // 2. Test-only shadow oracle: identical 152-table snapshot upgraded via a3910f44 -> 153 tables.
    apply_base(&mut host.owner, "shadow_a391", &fixture).await?;
    sqlx::raw_sql(
        "TRUNCATE shadow_a391.billium_event_contract, shadow_a391.billium_outbox_watermark CASCADE;",
    )
    .execute(&mut host.owner)
    .await?;
    copy_schema_tables(&mut host.owner, "source_39cf", "shadow_a391", 152).await?;
    assert_eq!(
        manifest(&mut host.owner, "shadow_a391", 152).await?,
        source_manifest
    );
    for up in &fixture.oracle_upgrades {
        run_sql(
            &mut host.owner,
            "shadow_a391",
            up.within_transaction,
            &up.sql,
        )
        .await?;
    }
    let expected = manifest(&mut host.owner, "shadow_a391", 153).await?;
    assert_eq!(expected["billium_opaque_receipt_lookup"].0, 3);

    // 3. Production direct-import path: export source_39cf read-only -> seal & persist via
    //    PgHistory (CommandBus<ApplyHistory>) -> read back via SemanticQuery<HistoryKey> ->
    //    classify 30 donor migrations with actual oracle_sha256 & run semantic backfills against
    //    the persisted snapshot -> materialize empty 153-table target strictly from persisted output.
    let exported = export_all_tables(&mut host.owner, "source_39cf", 152).await?;
    let mut snapshot = direct_import::persist_and_load_snapshot(host, &exported).await?;
    direct_import::classify_and_transform(&fixture, &mut snapshot)?;

    apply_base(&mut host.owner, "direct_import", &fixture).await?;
    sqlx::raw_sql(
        "TRUNCATE direct_import.billium_event_contract, direct_import.billium_outbox_watermark CASCADE;
         CREATE TABLE direct_import.billium_opaque_receipt_lookup (
             receipt_id bigint PRIMARY KEY REFERENCES direct_import.billium_idempotency_receipt(id) ON DELETE RESTRICT,
             installation_ref text NOT NULL, seller_ref text NOT NULL, environment text NOT NULL,
             receipt_class text NOT NULL, receipt_ref text NOT NULL);",
    )
    .execute(&mut host.owner)
    .await?;
    assert_eq!(
        manifest(&mut host.owner, "direct_import", 153)
            .await?
            .values()
            .map(|(n, _)| *n)
            .sum::<i64>(),
        0
    );

    materialize_tables(&mut host.owner, "direct_import", &snapshot.tables).await?;
    index_and_verify_receipts(host, snapshot.synthesize_rows()?).await?;

    let actual = manifest(&mut host.owner, "direct_import", 153).await?;
    for (tbl, count) in [
        ("billium_idempotency_receipt", 4),
        ("billium_opaque_receipt_lookup", 3),
        ("billium_obligation", 2),
        ("billium_invoice", 1),
        ("billium_allocation_receipt", 2),
        ("billium_document_series", 1),
        ("billium_event_contract", 7),
        ("billium_outbox_watermark", 1),
    ] {
        assert_eq!(actual[tbl].0, count, "{tbl}");
    }
    for (name, entry) in expected {
        assert_eq!(actual.get(&name), Some(&entry), "{name}");
    }
    println!(
        "39cf0ef4 -> a3910f44: 30 migrations classified (28 unchanged, 2 semantic), 152 -> 153 tables, persisted via PgHistory, business rows and JCS SHA-256 identical"
    );
    Ok(())
}
