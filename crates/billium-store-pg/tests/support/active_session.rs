use billium_store_pg::{PgStore, TenantScope};
use billium_testkit::TestPg19;
use sqlx::{Connection, PgConnection, postgres::PgConnectOptions};
use std::error::Error;

pub(super) async fn install_active_session(
    pg: &TestPg19,
    store: &PgStore,
    scope: &TenantScope,
) -> Result<(), Box<dyn Error>> {
    install_with_ids(
        pg,
        store,
        scope,
        [
            "ses_01J00000000000000000000000",
            "mod_01J00000000000000000000000",
            "mod_01J00000000000000000000001",
        ],
    )
    .await
}

pub(super) async fn install_with_ids(
    pg: &TestPg19,
    store: &PgStore,
    scope: &TenantScope,
    ids: [&str; 3],
) -> Result<(), Box<dyn Error>> {
    let owner: PgConnectOptions = pg.admin_url().parse()?;
    install_at(
        owner.options([("search_path", "billing_test")]),
        store,
        scope,
        ids,
    )
    .await
}

pub(super) async fn install_at(
    owner: PgConnectOptions,
    store: &PgStore,
    scope: &TenantScope,
    [session, platform, ledger]: [&str; 3],
) -> Result<(), Box<dyn Error>> {
    // Pre-existing host control-plane state. The runtime can lock, but cannot activate a session.
    let mut seed = store.begin_write(scope).await?;
    let (tenant, installation, _, _) = scope.parts();
    let mut owner = PgConnection::connect_with(&owner).await?;
    sqlx::query(
        "INSERT INTO billium_financial_session
        (id, tenant_id, installation_ref, epoch, external_owner_session_ref, deployment_generation,
         external_attachment_generation, authority_epoch, state)
        VALUES ($3,$1,$2,1,'owner-1',1,1,1,'recovery')",
    )
    .bind(tenant)
    .bind(installation)
    .bind(session)
    .execute(&mut owner)
    .await?;
    sqlx::query("UPDATE billium_financial_session SET state='active', activation_certificate_ref='certificate:1' WHERE id=$1")
        .bind(session).execute(&mut owner).await?;

    sqlx::query("INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
        VALUES ($3,$1,$2,'platform','accepting',1,1,1),
               ($4,$1,$2,'ledger','accepting',1,1,1)")
        .bind(tenant).bind(installation).bind(platform).bind(ledger).execute(seed.conn()).await?;
    seed.commit().await?;

    Ok(())
}
