//! One host can select a logical tenant, an installation schema or a database.
//! Reuse every business key on purpose. The balance identifies the chosen book.
use std::error::Error;

use billium_ledger::ReadObligation;
use billium_ports::SemanticQuery;
use billium_store_pg::{BillingSchema, PgStore, migrate_platform};
use billium_testkit::TestPg19;
use sqlx::{
    Connection, PgConnection,
    postgres::{PgConnectOptions, PgPoolOptions},
};

#[path = "support/active_session.rs"]
mod active_session;
#[path = "support/customer_credit.rs"]
mod customer_credit;
#[path = "support/ledger.rs"]
mod ledger;
#[path = "support/receivables.rs"]
mod ledger_fixture;
mod support;

use customer_credit::{client, posting, seed};
use ledger::Ledger;
use ledger_fixture::accepted;
use support::TENANT;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

async fn outstanding(ledger: &Ledger) -> TestResult<i64> {
    let debt = ledger
        .store
        .execute(
            &ledger.ctx.scope,
            ReadObligation {
                account: "account".into(),
                reference: "bill".into(),
            },
        )
        .await
        .map_err(|p| format!("outstanding for {:?} {}", ledger.ctx.scope.parts(), p.title))?;
    Ok(debt.open.minor)
}

async fn charge(ledger: &Ledger, command: u64, minor: i64, replay: bool) -> TestResult {
    let result = ledger
        .dispatch(command, "post", &posting("post", minor)?)
        .await?;
    let body: serde_json::Value = accepted(&result)?.decode()?;
    assert_eq!(body["amount_minor"], minor.to_string());
    assert_eq!(result.replayed, replay);
    Ok(())
}

#[tokio::test]
async fn switches_between_rls_schema_and_database_preserve_independent_receipts() -> TestResult {
    let pg = TestPg19::shared()?;
    let owner: PgConnectOptions = pg.admin_url().parse()?;
    let fixture = support::Fixture::install(pg).await?;
    let (pool, store) = fixture.connect().await?;
    let mut admin = PgConnection::connect_with(&owner).await?;
    sqlx::query("CREATE DATABASE separate_book")
        .execute(&mut admin)
        .await?;
    let db = owner.clone().database("separate_book");
    let isolated = BillingSchema::new("other_book")?;
    let common = BillingSchema::new("billing_test")?;
    migrate_platform(PgConnection::connect_with(&owner).await?, &isolated).await?;
    migrate_platform(PgConnection::connect_with(&db).await?, &common).await?;
    let dedicated = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.clone().username("billium_app").password("fixture"))
        .await?;

    let primary = client(store.clone(), TENANT, 0)?;
    let shared = client(store, "ten_01J00000000000000000000001", 0)?;
    let schema = client(PgStore::new(pool.clone(), isolated), TENANT, 0)?;
    let database = client(PgStore::new(dedicated, common), TENANT, 0)?;
    active_session::install_active_session(pg, &primary.store, &primary.ctx.scope).await?;
    active_session::install_with_ids(
        pg,
        &shared.store,
        &shared.ctx.scope,
        [
            "ses_01J00000000000000000000001",
            "mod_01J00000000000000000000002",
            "mod_01J00000000000000000000003",
        ],
    )
    .await?;
    let local_ids = [
        "ses_01J00000000000000000000000",
        "mod_01J00000000000000000000000",
        "mod_01J00000000000000000000001",
    ];
    active_session::install_at(
        owner.options([("search_path", "other_book")]),
        &schema.store,
        &schema.ctx.scope,
        local_ids,
    )
    .await?;
    active_session::install_at(
        db.options([("search_path", "billing_test")]),
        &database.store,
        &database.ctx.scope,
        local_ids,
    )
    .await?;

    // Distinct schemas and databases even reuse primary keys. Within one
    // schema the internal ULIDs are unique across tenants.
    seed(&primary, 1, 100).await?;
    seed(&shared, 3, 200).await?;
    seed(&schema, 1, 300).await?;
    seed(&database, 1, 400).await?;
    tokio::try_join!(
        charge(&primary, 5, 11, false),
        charge(&shared, 6, 22, false),
        charge(&schema, 5, 33, false),
        charge(&database, 5, 44, false),
    )?;

    // Aborting a statement leaves PostgreSQL in a failed transaction. Drop
    // the request and immediately reuse its single backend in another schema.
    let mut failed = schema.store.begin_write(&schema.ctx.scope).await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(failed.conn())
        .await?;
    let err = sqlx::query("SELECT 1 / 0")
        .execute(failed.conn())
        .await
        .unwrap_err();
    assert_eq!(
        err.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("22012")
    );
    drop(failed);
    for (book, amount, remaining) in [
        (&primary, 11, 89),
        (&schema, 33, 267),
        (&shared, 22, 178),
        (&database, 44, 356),
        (&primary, 11, 89),
    ] {
        charge(book, 7, amount, true).await?;
        assert_eq!(outstanding(book).await?, remaining);
        let mut read = book.store.begin_read(&book.ctx.scope).await?;
        let counts: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM billium_idempotency_receipt),
                    (SELECT count(*) FROM billium_allocation),
                    (SELECT count(*) FROM billium_outbox_event)",
        )
        .fetch_one(read.conn())
        .await?;
        assert_eq!(counts, (3, 1, 2));
        read.commit().await?;
    }
    let idle: (i32, bool, bool) = sqlx::query_as(
        "SELECT pg_backend_pid(), nullif(current_setting('billium.tenant_id', true),'') IS NULL,
                to_regclass('billium_obligation') IS NULL",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(idle, (pid, true, true));
    Ok(())
}
