//! Production direct-import persistence (`PgHistory`), classification, and legacy receipt synthesis.
use super::super::live::{Host, Result};
use super::{DonorFixture, SCHOOL};
use billium_core::PrefixedUlid;
use billium_import::{
    ApplyHistory, HistoryExport, HistoryKey, HistoryRow, PreviewHistory,
    legacy_39cf0ef4::{
        AcceptanceToken, Change, LookupRow, Migration, PROFILE, ReceiptSource, SCHEMA_HASH, Scope,
        classify_and_backfill, synthesize,
    },
    seal_archive,
};
use billium_platform::{JsonObject, ReceiptResult};
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{BillingSchema, PgHistory, PgStore, TenantScope};
use billium_testkit::TestPg19;
use billium_wire::{Ed25519Signer, Ed25519Verifier};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::collections::{BTreeMap, HashMap};

const RECOVERY_TENANT: &str = "ten_01J00000000000000000000001";
const BATCH: &str = "legacy-39cf0ef4-direct";
const PLATFORM_CORE: &str =
    "packages/core/database/migrations/platform/2026_12_01_100001_create_billium_platform_core.php";
const DOC_EXTEND: &str = "packages/core/database/migrations/documents/2026_12_02_600005_extend_document_types_and_delivery_tracking.php";
const SAVED: [(&str, &str); 3] = [
    ("key-1", "saved-1"),
    ("key-2", "saved-2"),
    ("key-3", "saved-3"),
];

#[derive(Clone, Default)]
pub(super) struct DirectSnapshot {
    pub(super) tables: BTreeMap<String, Vec<Value>>,
    staged_documents: BTreeMap<String, Vec<Value>>,
    synthesized_sources: Vec<ReceiptSource>,
    applied_ports: Vec<&'static str>,
}

fn hex32(hex_str: &str) -> Result<[u8; 32]> {
    Ok(hex::decode(hex_str)?
        .try_into()
        .map_err(|_| "expected 32-byte digest")?)
}

fn receipt_scope() -> Scope {
    Scope {
        tenant_id: "tenant".into(),
        installation_ref: "inst".into(),
        environment: "test".into(),
        seller_ref: SCHOOL.into(),
    }
}

fn tokens(scope: &Scope) -> [AcceptanceToken<'_>; 3] {
    SAVED.map(|(command_key, token)| AcceptanceToken {
        scope,
        token: token.as_bytes(),
        command_key,
    })
}

fn str_ptr<'a>(row: &'a Value, ptr: &str) -> std::result::Result<&'a str, &'static str> {
    row.pointer(ptr)
        .and_then(Value::as_str)
        .ok_or("DIRECT_IMPORT_INVALID_ROW")
}

fn encode_source_row(table: &str, row: &Value) -> Result<HistoryRow> {
    let mut obj = row.as_object().ok_or("row object")?.clone();
    let source_id = if let Some(v) = obj.get("id") {
        let id = v
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| v.to_string());
        obj.insert("id".into(), Value::String(id.clone()));
        id
    } else {
        let (r, s, t) = (
            str_ptr(row, "/contract_revision")?,
            str_ptr(row, "/envelope_schema")?,
            str_ptr(row, "/event_type")?,
        );
        format!("{r}:{s}:{t}")
    };
    for (k, v) in obj.iter_mut() {
        let i64_wire = k.ends_with("_id") || k.ends_with("_minor") || k == "cursor_seq";
        if i64_wire && !v.is_null() && !v.is_string() {
            *v = Value::String(v.to_string());
        }
    }
    Ok(HistoryRow {
        key: HistoryKey {
            table: table.into(),
            source_id,
            revision: 1,
        },
        columns: JsonObject::encode(&Value::Object(obj))?,
    })
}

pub(super) async fn persist_and_load_snapshot(
    host: &mut Host,
    exported: &BTreeMap<String, Vec<Value>>,
) -> Result<DirectSnapshot> {
    let (mut history_rows, mut keys) = (Vec::new(), Vec::new());
    for (table, rows) in exported {
        for row in rows {
            let encoded = encode_source_row(table, row)?;
            keys.push(encoded.key.clone());
            history_rows.push(encoded);
        }
    }
    assert_eq!(history_rows.len(), 18);

    let cursor = json!({"position":{"txId":"1","id":"18"},"token":"cur:18"});
    let mut export: HistoryExport = serde_json::from_value(json!({
        "scope":{"installationRef":"inst","sellerRef":SCHOOL,"environment":"test",
                 "sourceInstallation":"inst","sourceBook":"legacy-39cf0ef4"},
        "batchId":BATCH,"exportCutoff":"2026-12-01T00:00:10Z","snapshotToken":"snap:39cf0ef4",
        "snapshotCursor":cursor,"throughCursor":cursor,
        "sanitizationPolicy":{"piiRedacted":true,"secretsStripped":true,"policyVersion":"v1"},
        "snapshot":[],"tail":[]
    }))?;
    export.snapshot = history_rows;

    sqlx::query(
        "INSERT INTO billing_test.billium_financial_session
            (id,tenant_id,installation_ref,epoch,external_owner_session_ref,
             deployment_generation,external_attachment_generation,authority_epoch,state)
         VALUES ('ses_01J00000000000000000000009',$1,'inst',1,'recovery-owner',1,1,1,'recovery')",
    )
    .bind(RECOVERY_TENANT)
    .execute(&mut host.owner)
    .await?;

    let opts = TestPg19::shared()?
        .admin_url()
        .parse::<PgConnectOptions>()?
        .username("billium_app")
        .password("fixture");
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await?;
    let store = PgStore::new(pool, BillingSchema::new("billing_test")?);
    let scope = TenantScope::new(RECOVERY_TENANT, "inst", SCHOOL, "test")?;

    let key = SigningKey::from_bytes(&[41; 32]);
    let signer = Ed25519Signer::new("exporter".into(), key.clone());
    let verifier = Ed25519Verifier::new(HashMap::from([("exporter".into(), key.verifying_key())]));
    let importer = PgHistory::new(
        store.clone(),
        scope.clone(),
        "inst".into(),
        "legacy-39cf0ef4".into(),
        Box::new(verifier),
    )?;

    let signed = seal_archive(&signer, export).map_err(|e| format!("{e:?}"))?;
    let preview = importer
        .execute(&scope, PreviewHistory(signed.clone()))
        .await
        .map_err(|p| p.title)?;
    assert_eq!(preview.rows.len(), 18);
    assert!(preview.rows.iter().all(|r| r.quarantine_reason.is_none()));

    let req = |n, at: &str| -> Result<ApplyHistory> {
        Ok(ApplyHistory {
            id: PrefixedUlid::from_parts("cmd", 0, 0, n)?,
            received_at: at.parse()?,
            expected_digest: preview.digest.clone(),
            archive: signed.clone(),
        })
    };
    let first = importer
        .dispatch(&scope, BATCH, req(1, "2026-12-01T00:00:11Z")?)
        .await
        .map_err(|p| p.title)?;
    let replay = importer
        .dispatch(&scope, BATCH, req(2, "2026-12-01T00:00:12Z")?)
        .await
        .map_err(|p| p.title)?;
    assert!(!first.replayed && replay.replayed && first.id == replay.id);
    assert_eq!(first.result, replay.result);
    let ReceiptResult::Accepted { body, .. } = first.result else {
        return Err("history apply refused".into());
    };
    let expected =
        json!({"batchId":BATCH,"archiveDigest":preview.digest,"imported":18,"quarantined":0});
    assert_eq!(body.decode::<Value>()?, expected);

    let mut read_tx = store.begin_read(&scope).await?;
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_history_row WHERE quarantine_reason IS NULL),
                (SELECT count(*) FROM billium_history_archive)",
    )
    .fetch_one(read_tx.conn())
    .await?;
    read_tx.commit().await?;
    assert_eq!(counts, (18, 1));

    // Reconstruct the direct snapshot exclusively from rows persisted by PgHistory.
    let mut snapshot = DirectSnapshot::default();
    for key in keys {
        let persisted = importer
            .execute(&scope, key.clone())
            .await
            .map_err(|p| p.title)?
            .ok_or("persisted history row missing")?;
        let prefix = if key.table == "billium_idempotency_receipt" {
            "cmd"
        } else {
            "his"
        };
        assert!(persisted.quarantine_reason.is_none() && persisted.alias.prefix() == prefix);
        let value: Value = persisted.columns.decode()?;
        let is_doc = matches!(
            key.table.as_str(),
            "billium_document_series" | "billium_document_legal" | "billium_document_finalization"
        );
        let dst = if is_doc {
            &mut snapshot.staged_documents
        } else {
            &mut snapshot.tables
        };
        dst.entry(key.table).or_default().push(value);
    }
    assert!(
        !snapshot.tables.contains_key("billium_document_series")
            && !snapshot
                .tables
                .contains_key("billium_opaque_receipt_lookup")
    );
    Ok(snapshot)
}

fn apply_platform_core_backfill(
    state: &mut DirectSnapshot,
) -> std::result::Result<(), &'static str> {
    let scope = receipt_scope();
    let receipts = state
        .tables
        .get("billium_idempotency_receipt")
        .ok_or("DIRECT_IMPORT_MISSING_RECEIPTS")?;
    let (mut sources, mut refs) = (Vec::new(), BTreeMap::new());
    for row in receipts {
        if row.get("outcome").and_then(Value::as_str) != Some("accepted") {
            continue;
        }
        let coords = (
            str_ptr(row, "/financial_scope/installationRef")?,
            str_ptr(row, "/environment")?,
            str_ptr(row, "/seller_ref")?,
        );
        if coords
            != (
                &scope.installation_ref,
                &scope.environment,
                &scope.seller_ref,
            )
        {
            continue;
        }
        let id_str = str_ptr(row, "/id")?;
        let id: i64 = id_str.parse().map_err(|_| "DIRECT_IMPORT_INVALID_ROW")?;
        let receipt_ref = str_ptr(row, "/result/body/receiptRef")?.to_owned();
        refs.insert(id_str.to_owned(), receipt_ref.clone());
        sources.push(ReceiptSource {
            scope: scope.clone(),
            token: receipt_ref.into_bytes(),
            command_class: str_ptr(row, "/result/class")?.to_owned(),
            command_key: str_ptr(row, "/command_key")?.to_owned(),
            causation_ref: None,
            target_table: "billium_idempotency_receipt".into(),
            target_pk: id_str.to_owned(),
            kid: "legacy".into(),
            journal_seq: id,
        });
    }
    let bad = [AcceptanceToken {
        scope: &scope,
        token: b"missing-token",
        command_key: "key-1",
    }];
    if synthesize(&scope, "snapshot", sources.clone(), &bad).err()
        != Some("DIRECT_IMPORT_UNREPRODUCIBLE_TOKEN")
    {
        return Err("DIRECT_IMPORT_EXPECTED_TOKEN_FAILURE");
    }
    let accepted = tokens(&scope);
    let synthesized = synthesize(&scope, "snapshot", sources.clone(), &accepted)?;
    if synthesized.len() != accepted.len() {
        return Err("DIRECT_IMPORT_UNREPRODUCIBLE_TOKEN");
    }
    let lookup_rows = state
        .tables
        .entry("billium_opaque_receipt_lookup".into())
        .or_default();
    for row in synthesized {
        if row.profile() != (PROFILE, SCHEMA_HASH) {
            return Err("DIRECT_IMPORT_INVALID_PROFILE");
        }
        let s = row.source();
        let receipt_ref = refs
            .get(&s.target_pk)
            .ok_or("DIRECT_IMPORT_MISSING_RECEIPT_REF")?;
        lookup_rows.push(json!({
            "receipt_id": s.target_pk, "installation_ref": s.scope.installation_ref,
            "seller_ref": s.scope.seller_ref, "environment": s.scope.environment,
            "receipt_class": s.command_class, "receipt_ref": receipt_ref,
        }));
    }
    state.synthesized_sources = sources;
    state.applied_ports.push("platform.opaque_receipt_lookup");
    Ok(())
}

fn apply_doc_extend_backfill(state: &mut DirectSnapshot) -> std::result::Result<(), &'static str> {
    let staged = std::mem::take(&mut state.staged_documents);
    if !staged.contains_key("billium_document_series") {
        return Err("DIRECT_IMPORT_MISSING_DOCUMENT_SERIES");
    }
    for (table, rows) in staged {
        for row in &rows {
            let kind = str_ptr(row, "/document_type")?;
            if !matches!(
                kind,
                "invoice" | "credit_note" | "correction" | "act" | "upd"
            ) {
                return Err("DIRECT_IMPORT_INVALID_DOCUMENT_TYPE");
            }
            if table == "billium_document_series"
                && (row.get("next_number").and_then(Value::as_i64).unwrap_or(0) < 1
                    || str_ptr(row, "/series_digest")?.is_empty())
            {
                return Err("DIRECT_IMPORT_INVALID_DOCUMENT_SERIES");
            }
            let unlinked = row.get("linked_invoice_ref").is_none_or(Value::is_null)
                || row
                    .get("linked_invoice_document_id")
                    .is_none_or(Value::is_null);
            if table == "billium_document_legal" && matches!(kind, "act" | "upd") && unlinked {
                return Err("DIRECT_IMPORT_UNLINKED_CLOSING_DOCUMENT");
            }
        }
        state.tables.entry(table).or_default().extend(rows);
    }
    state.applied_ports.push("documents.closing_validation");
    Ok(())
}

pub(super) fn classify_and_transform(
    fixture: &DonorFixture,
    snapshot: &mut DirectSnapshot,
) -> Result {
    assert_eq!(
        (
            fixture.source_migrations.len(),
            fixture.oracle_upgrades.len()
        ),
        (30, 4)
    );
    let (mut src, mut dst) = (BTreeMap::new(), BTreeMap::new());
    for m in &fixture.source_migrations {
        let mk = |c: &str, o: &str| -> Result<Migration> {
            Ok(Migration {
                checksum: hex32(c)?,
                operations_digest: hex32(o)?,
            })
        };
        src.insert(m.name.clone(), mk(&m.source_sha256, &m.source_ops_sha256)?);
        dst.insert(m.name.clone(), mk(&m.oracle_sha256, &m.oracle_ops_sha256)?);
    }

    let before = (snapshot.tables.clone(), snapshot.staged_documents.clone());
    let unchanged = fixture
        .source_migrations
        .iter()
        .find(|m| m.source_sha256 == m.oracle_sha256)
        .ok_or("expected unchanged migration")?
        .name
        .clone();

    let saved_dst = dst.remove(DOC_EXTEND).ok_or("DOC_EXTEND")?;
    let err = classify_and_backfill(&src, &dst, snapshot, |_, _| Ok(()));
    assert_eq!(err, Err("DIRECT_IMPORT_MISSING_MIGRATION"));
    dst.insert(DOC_EXTEND.into(), saved_dst);

    dst.get_mut(&unchanged)
        .ok_or("unchanged")?
        .operations_digest[0] ^= 0xff;
    let err = classify_and_backfill(&src, &dst, snapshot, |_, _| Ok(()));
    assert_eq!(err, Err("DIRECT_IMPORT_INCONSISTENT_MANIFEST"));
    dst.get_mut(&unchanged)
        .ok_or("unchanged")?
        .operations_digest[0] ^= 0xff;

    let saved_src = src.remove(&unchanged).ok_or("unchanged src")?;
    let err = classify_and_backfill(&src, &dst, snapshot, |_, _| Ok(()));
    assert_eq!(err, Err("DIRECT_IMPORT_UNEXPECTED_MIGRATION_COUNT"));
    src.insert(unchanged, saved_src);
    assert_eq!(
        (&snapshot.tables, &snapshot.staged_documents),
        (&before.0, &before.1)
    );

    let changes = classify_and_backfill(&src, &dst, snapshot, |name, state| match name {
        PLATFORM_CORE => apply_platform_core_backfill(state),
        DOC_EXTEND => apply_doc_extend_backfill(state),
        _ => Err("DIRECT_IMPORT_UNPORTED_SEMANTIC_MIGRATION"),
    })?;
    let cosmetic = changes.values().filter(|&&c| c == Change::Cosmetic).count();
    assert_eq!(
        (changes.len(), src.len() - changes.len(), cosmetic),
        (2, 28, 0)
    );
    assert_eq!(
        (changes[PLATFORM_CORE], changes[DOC_EXTEND]),
        (Change::Semantic, Change::Semantic)
    );
    assert_eq!(
        snapshot.applied_ports,
        [
            "documents.closing_validation",
            "platform.opaque_receipt_lookup"
        ]
    );
    assert!(snapshot.staged_documents.is_empty());
    assert_eq!(snapshot.tables["billium_opaque_receipt_lookup"].len(), 3);
    assert_eq!(snapshot.tables["billium_document_series"].len(), 1);
    Ok(())
}

impl DirectSnapshot {
    pub(super) fn synthesize_rows(&self) -> Result<Vec<LookupRow>> {
        let scope = receipt_scope();
        let accepted = tokens(&scope);
        let rows = synthesize(
            &scope,
            "snapshot",
            self.synthesized_sources.clone(),
            &accepted,
        )?;
        assert_eq!(rows.len(), accepted.len());
        Ok(rows)
    }
}
