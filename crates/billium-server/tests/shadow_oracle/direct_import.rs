//! Production direct-import classification, archive validation, and legacy receipt synthesis.
use super::super::live::{Host, Result};
use super::{DonorFixture, SCHOOL};
use billium_api::LedgerHost;
use billium_core::{UtcTimestamp, scan_json_strict};
use billium_import::{
    ArchiveScope, HistoryExport, HistoryKey, HistoryRow, SanitizationPolicy,
    edufy_39cf0ef4::{
        AcceptanceToken, Change, Migration, PROFILE, ReceiptSource, SCHEMA_HASH, Scope,
        classify_and_backfill, synthesize,
    },
    seal_archive, verify_archive,
};
use billium_platform::{FeedCursor, FeedPosition, JsonObject};
use billium_ports::CommandBus;
use billium_store_pg::multiseller::Store;
use billium_wire::{Ed25519Signer, Ed25519Verifier};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use sqlx::Connection;
use std::collections::{BTreeMap, HashMap};

const PLATFORM_CORE: &str =
    "packages/core/database/migrations/platform/2026_12_01_100001_create_billium_platform_core.php";
const DOC_EXTEND: &str = "packages/core/database/migrations/documents/2026_12_02_600005_extend_document_types_and_delivery_tracking.php";

fn hex32(hex_str: &str) -> Result<[u8; 32]> {
    Ok(hex::decode(hex_str)?
        .try_into()
        .map_err(|_| "expected 32-byte digest")?)
}

fn text_digest(text: &str) -> Result<[u8; 32]> {
    let digest = scan_json_strict(&serde_json::to_vec(text)?)?.envelope_digest("")?;
    hex32(digest.strip_prefix("sha256:").ok_or("sha256 prefix")?)
}

pub(super) fn classify_migrations(fixture: &DonorFixture) -> Result {
    assert_eq!(
        (
            fixture.source_migrations.len(),
            fixture.oracle_upgrades.len()
        ),
        (30, 4)
    );
    let (mut src, mut dst) = (BTreeMap::new(), BTreeMap::new());
    for m in &fixture.source_migrations {
        src.insert(
            m.name.clone(),
            Migration {
                checksum: hex32(&m.source_sha256)?,
                operations_digest: hex32(&m.source_ops_sha256)?,
            },
        );
        dst.insert(
            m.name.clone(),
            Migration {
                checksum: text_digest(&m.sql)?,
                operations_digest: hex32(&m.oracle_ops_sha256)?,
            },
        );
    }
    let mut ports: Vec<&'static str> = Vec::new();
    let changes = classify_and_backfill(&src, &dst, &mut ports, |name, plan| match name {
        PLATFORM_CORE => {
            plan.push("platform.opaque_receipt_lookup");
            Ok(())
        }
        DOC_EXTEND => {
            plan.push("documents.closing_validation");
            Ok(())
        }
        _ => Err("DIRECT_IMPORT_UNPORTED_SEMANTIC_MIGRATION"),
    })?;
    assert_eq!(changes.len(), 30);
    assert_eq!(
        (changes[PLATFORM_CORE], changes[DOC_EXTEND]),
        (Change::Semantic, Change::Semantic)
    );
    assert_eq!(
        changes.values().filter(|&&c| c == Change::Cosmetic).count(),
        28
    );
    assert_eq!(
        ports,
        [
            "documents.closing_validation",
            "platform.opaque_receipt_lookup"
        ]
    );
    dst.remove(DOC_EXTEND);
    let mut untouched = ports.clone();
    assert_eq!(
        classify_and_backfill(&src, &dst, &mut untouched, |_, _| Ok(())),
        Err("DIRECT_IMPORT_MISSING_MIGRATION")
    );
    assert_eq!(untouched, ports);
    Ok(())
}

pub(super) fn verify_exported_archive(exported: &BTreeMap<String, Vec<Value>>) -> Result {
    let mut snapshot = Vec::new();
    for table in [
        "billium_idempotency_receipt",
        "billium_obligation",
        "billium_invoice",
        "billium_allocation_receipt",
        "billium_document_series",
    ] {
        for row in &exported[table] {
            let mut obj = row.as_object().ok_or("row object")?.clone();
            let id = obj["id"].to_string();
            obj.insert("id".into(), Value::String(id.clone()));
            for (k, v) in obj.iter_mut() {
                if (k.ends_with("_id") || k.ends_with("_minor") || k == "cursor_seq")
                    && !v.is_null()
                    && !v.is_string()
                {
                    *v = Value::String(v.to_string());
                }
            }
            snapshot.push(HistoryRow {
                key: HistoryKey {
                    table: table.into(),
                    source_id: id,
                    revision: 1,
                },
                columns: JsonObject::encode(&Value::Object(obj))?,
            });
        }
    }
    assert_eq!(snapshot.len(), 10);
    let scope = ArchiveScope {
        installation_ref: "inst".into(),
        seller_ref: SCHOOL.into(),
        environment: "test".into(),
        source_installation: "inst".into(),
        source_book: "edufy-39cf0ef4".into(),
    };
    let cursor = FeedCursor {
        position: FeedPosition {
            tx_id: 1,
            ordinal: 9,
        },
        token: "cur:9".into(),
    };
    let export = HistoryExport {
        scope: scope.clone(),
        batch_id: "edufy-39cf0ef4-direct".into(),
        export_cutoff: "2026-12-01T00:00:10Z".parse::<UtcTimestamp>()?,
        snapshot_token: "snap:39cf0ef4".into(),
        snapshot_cursor: cursor.clone(),
        through_cursor: cursor,
        sanitization_policy: SanitizationPolicy {
            pii_redacted: true,
            secrets_stripped: true,
            policy_version: "v1".into(),
        },
        snapshot,
        tail: Vec::new(),
    };
    let key = SigningKey::from_bytes(&[41; 32]);
    let signer = Ed25519Signer::new("exporter".into(), key.clone());
    let verifier = Ed25519Verifier::new(HashMap::from([("exporter".into(), key.verifying_key())]));
    let signed = seal_archive(&signer, export).map_err(|e| format!("{e:?}"))?;
    let preview = verify_archive(&verifier, &scope, &signed).map_err(|e| format!("{e:?}"))?;
    assert_eq!(preview.rows.len(), 10);
    assert!(preview.rows.iter().all(|r| r.quarantine_reason.is_none()));
    Ok(())
}

pub(super) async fn synthesize_and_verify(host: &mut Host) -> Result {
    let scope = Scope {
        tenant_id: "tenant".into(),
        installation_ref: "inst".into(),
        environment: "test".into(),
        seller_ref: SCHOOL.into(),
    };
    let saved = [
        ("key-1", "saved-1"),
        ("key-2", "saved-2"),
        ("key-3", "saved-3"),
    ];
    let tokens = saved.map(|(command_key, token)| AcceptanceToken {
        scope: &scope,
        token: token.as_bytes(),
        command_key,
    });
    let records: Vec<(i64, String, String, String)> = sqlx::query_as(
        "SELECT id, command_key, result->>'class', result#>>'{body,receiptRef}'
         FROM direct_import.billium_idempotency_receipt
         WHERE outcome = 'accepted' AND financial_scope->>'installationRef' = $1
           AND environment = $2 AND seller_ref = $3 ORDER BY id",
    )
    .bind(&scope.installation_ref)
    .bind(&scope.environment)
    .bind(SCHOOL)
    .fetch_all(&mut host.owner)
    .await?;
    let sources: Vec<_> = records
        .into_iter()
        .map(|(id, command_key, command_class, token)| ReceiptSource {
            scope: scope.clone(),
            token: token.into_bytes(),
            command_class,
            command_key,
            causation_ref: None,
            target_table: "billium_idempotency_receipt".into(),
            target_pk: id.to_string(),
            kid: "legacy".into(),
            journal_seq: id,
        })
        .collect();
    let bad = [AcceptanceToken {
        scope: &scope,
        token: b"missing-token",
        command_key: "key-1",
    }];
    assert_eq!(
        synthesize(&scope, "snapshot", sources.clone(), &bad).err(),
        Some("DIRECT_IMPORT_UNREPRODUCIBLE_TOKEN")
    );
    let rows = synthesize(&scope, "snapshot", sources, &tokens)?;
    assert_eq!(rows.len(), tokens.len());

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
        sqlx::query(
            "INSERT INTO direct_import.billium_opaque_receipt_lookup
             SELECT target_pk::bigint, r.installation_ref, r.seller_ref, r.environment, command_class, result#>>'{body,receiptRef}'
             FROM billium_opaque_receipt_lookup r JOIN direct_import.billium_idempotency_receipt d ON d.id = target_pk::bigint
             WHERE opaque_digest = $1 AND opaque_digest = 'sha256:' || encode(sha256(convert_to(result#>>'{body,receiptRef}', 'UTF8')), 'hex')",
        )
        .bind(row.opaque_digest())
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
