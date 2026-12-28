use billium_core::{DecimalId, PrefixedUlid, ProblemCode};
use billium_finbridge::FactProjector;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{
    AckAdmissionAction, AckAdmissionState, AckReceipt, AckTransitionCommand, AckTransitionRecord,
    AdmittedAckFacts, BillingSchema, PgStore, ReadAckState, TenantScope, migrate_platform_paritone,
};
use billium_testkit::TestPg19;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection, SqlSafeStr, postgres::PgConnectOptions};
use sqlx_core::migrate::{Migration, MigrationType, Migrator};
use std::{error::Error, fs, path::Path, time::Duration};

pub(super) type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

pub(super) async fn seed_fact(
    store: &PgStore,
    scope: &TenantScope,
    cursor: u64,
    effect: &str,
) -> Result {
    let examples: Vec<Value> = serde_json::from_slice(include_bytes!(
        "../../../../contracts/finbridge/fact_v1_examples.json"
    ))?;
    let mut draft = examples
        .into_iter()
        .find(|f| f["factType"] == "payment.captured")
        .ok_or("missing payment.captured fixture")?;
    for field in ["schema", "sourceFactRef", "digest"] {
        draft.as_object_mut().ok_or("not object")?.remove(field);
    }
    let (_, installation, seller, environment) = scope.parts();
    draft["installationRef"] = json!(installation);
    draft["sellerRef"] = json!(seller);
    draft["environment"] = json!(environment);
    draft["cursorSeq"] = json!(cursor.to_string());
    draft["aggregateRef"] = json!(format!("pay_effect_{cursor}_{effect}"));
    draft["revision"] = json!(1);
    let fact = FactProjector::new()?.project(&serde_json::to_vec(&draft)?)?;
    let (cmd_id, fct_id, evt_id) = (
        PrefixedUlid::from_parts("cmd", 0, 0, cursor)?,
        PrefixedUlid::from_parts("fct", 0, 0, cursor)?,
        PrefixedUlid::from_parts("evt", 0, 0, cursor)?,
    );
    let mut tx = store.begin_write(scope).await?;
    sqlx::query("INSERT INTO billium_idempotency_receipt (id,command_kind,command_key,digest) VALUES ($1,'payment.captured',$2,$3)")
        .bind(cmd_id.as_str()).bind(format!("seed-{cursor}-{effect}")).bind(fact.digest()).execute(tx.conn()).await?;
    sqlx::query("INSERT INTO billium_accounting_fact (id,receipt_id,event_id,cursor_seq,fact_type,aggregate_ref,source_fact_ref,digest,economic_sha256,envelope) VALUES ($1,$2,$3,$4,'payment.captured',$5,$6,$7,$8,$9)")
        .bind(fct_id.as_str()).bind(cmd_id.as_str()).bind(evt_id.as_str()).bind(i64::try_from(cursor)?)
        .bind(draft["aggregateRef"].as_str()).bind(fact.source_fact_ref()).bind(fact.digest())
        .bind(fact.economic_content_sha256()).bind(fact.canonical_bytes()).execute(tx.conn()).await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn transition(
    store: &PgStore,
    scope: &TenantScope,
    subscriber: &str,
    op_ref: &str,
    action: AckAdmissionAction,
    expected_generation: i64,
    owner_ref: Option<&str>,
) -> std::result::Result<AckTransitionRecord, ProblemCode> {
    store
        .dispatch(
            scope,
            op_ref,
            AckTransitionCommand {
                subscriber: subscriber.to_owned(),
                action,
                expected_generation,
                owner_ref: owner_ref.map(str::to_owned),
            },
        )
        .await
        .map_err(|p| p.code())
}

pub(super) async fn admitted_ack(
    store: &PgStore,
    scope: &TenantScope,
    subscriber: &str,
    attempt_ref: &str,
    owner_ref: &str,
    generation: i64,
    through: i64,
) -> std::result::Result<AckReceipt, ProblemCode> {
    let through = DecimalId::new(through).map_err(|_| ProblemCode::ValidationInvalid)?;
    store
        .dispatch(
            scope,
            attempt_ref,
            AdmittedAckFacts {
                subscriber: subscriber.to_owned(),
                owner_ref: owner_ref.to_owned(),
                generation,
                through,
            },
        )
        .await
        .map_err(|p| p.code())
}

pub(super) async fn reach_active_generation(
    store: &PgStore,
    scope: &TenantScope,
    subscriber: &str,
    owner: &str,
    target_gen: i64,
) -> Result {
    let opened = transition(
        store,
        scope,
        subscriber,
        &format!("{subscriber}-open-0"),
        AckAdmissionAction::OpenClosed,
        0,
        None,
    )
    .await?;
    assert_eq!(
        (opened.resulting_state, opened.next_generation),
        (AckAdmissionState::Frozen, 0)
    );
    for g in 0..target_gen {
        let assigned = transition(
            store,
            scope,
            subscriber,
            &format!("{subscriber}-assign-{}", g + 1),
            AckAdmissionAction::Assign,
            g,
            Some(owner),
        )
        .await?;
        assert_eq!(
            (assigned.resulting_state, assigned.next_generation),
            (AckAdmissionState::Active, g + 1)
        );
        if g + 1 < target_gen {
            let frozen = transition(
                store,
                scope,
                subscriber,
                &format!("{subscriber}-freeze-{}", g + 1),
                AckAdmissionAction::Freeze,
                g + 1,
                None,
            )
            .await?;
            assert_eq!(
                (frozen.resulting_state, frozen.next_generation),
                (AckAdmissionState::Frozen, g + 1)
            );
        }
    }
    Ok(())
}

pub(super) async fn wait_blocked(admin: &mut PgConnection, blocker: i32, waiter: i32) -> Result {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let blocked: bool = sqlx::query_scalar("SELECT $1 = ANY(pg_blocking_pids($2))")
                .bind(blocker)
                .bind(waiter)
                .fetch_one(&mut *admin)
                .await?;
            if blocked {
                return Ok::<_, Box<dyn Error>>(());
            }
            tokio::task::yield_now().await;
        }
    })
    .await??;
    Ok(())
}

#[allow(dead_code)]
pub(super) async fn upgrade_from_47_preserves_legacy_ack(pg: &TestPg19, tenant: &str) -> Result {
    let schema = BillingSchema::new("ack_legacy_upgrade")?;
    let quoted = format!("\"{}\"", schema.as_str());
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    let manifest: Value = serde_json::from_str(&fs::read_to_string(root.join("manifest.json"))?)?;
    let steps = manifest["migrations"]
        .as_array()
        .ok_or("missing migrations")?;
    let mut prefix = Vec::with_capacity(47);
    for (idx, step) in steps.iter().take(47).enumerate() {
        let file = step["file"].as_str().ok_or("missing file")?;
        let raw = fs::read_to_string(root.join("pg19").join(file))?;
        let sql = AssertSqlSafe(raw.replace("__SCHEMA__", &quoted)).into_sql_str();
        prefix.push(Migration::new(
            i64::try_from(idx + 1)?,
            format!("pre-ack-{idx}").into(),
            MigrationType::Simple,
            sql,
            false,
        ));
    }
    let mut migrator = Migrator::with_migrations(prefix);
    migrator.dangerous_set_table_name(format!("{quoted}._billium_platform_migrations"));
    let owner_opts: PgConnectOptions = pg.admin_url().parse()?;
    let mut owner = PgConnection::connect_with(&owner_opts).await?;
    migrator.create_schema(quoted).run(&mut owner).await?;
    let app_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            owner_opts
                .clone()
                .username("billium_app")
                .password("fixture"),
        )
        .await?;
    let store = PgStore::new(app_pool, schema.clone());
    let scope = TenantScope::new(tenant, "inst", "seller-u", "test")?;
    seed_fact(&store, &scope, 40, "legacy").await?;
    // Simulate a pre-0048 writer before the admission table exists.
    let mut legacy_tx = store.begin_write(&scope).await?;
    sqlx::query(
        "INSERT INTO billium_accounting_ack (subscriber, through_seq) VALUES ('books', 40)",
    )
    .execute(legacy_tx.conn())
    .await?;
    legacy_tx.commit().await?;
    let report =
        migrate_platform_paritone(PgConnection::connect_with(&owner_opts).await?, &schema).await?;
    let expected_total = steps.len();
    let expected_applied = expected_total - 47;
    assert_eq!(
        (report.adopted, report.applied, report.total_versions),
        (47, expected_applied, expected_total)
    );
    let state = store
        .execute(
            &scope,
            ReadAckState {
                subscriber: "books".into(),
            },
        )
        .await
        .map_err(|p| p.title)?
        .ok_or("missing legacy ack state")?;
    assert_eq!(
        (
            state.through_seq,
            state.owner_ref,
            state.generation,
            state.admission
        ),
        (Some(40), None, None, None)
    );
    Ok(())
}
