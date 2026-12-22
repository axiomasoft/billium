//! Composer discovery and legal invoice issuance through the standalone Rust server.
use billium_store_pg::TenantScope;
use billium_testkit::TestPg19;
use ed25519_dalek::SigningKey;
use serde_json::json;
use std::{
    error::Error,
    process::Command,
    time::{Duration, Instant},
};

#[path = "../../billium-store-pg/tests/support/active_session.rs"]
mod active_session;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

mod http_server;
#[path = "http_server/ledger.rs"]
mod ledger;

#[tokio::test]
#[ignore = "install the clean Composer host in conformance/clients/laravel before running"]
async fn clean_laravel_host_issues_document() -> Result<(), Box<dyn Error>> {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let scope = TenantScope::new(support::TENANT, "inst-test", "seller-a", "test")?;
    active_session::install_active_session(pg, &store, &scope).await?;
    let mut setup = store.begin_write(&scope).await?;
    sqlx::query(
        "INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
         VALUES ('mod_01J00000000000000000000002',current_setting('billium.tenant_id'),
                 current_setting('billium.installation_ref'),'documents','accepting',1,1,1)",
    )
    .execute(setup.conn())
    .await?;
    setup.commit().await?;

    let bootstrap = tempfile::tempdir()?;
    std::fs::create_dir(bootstrap.path().join("cache"))?;
    let start = Instant::now();
    let client = SigningKey::from_bytes(&[11; 32]);
    let server = SigningKey::from_bytes(&[23; 32]);
    let mut config = ledger::config(&scope, &client);
    config["host_operations"] = json!({"receivables":true,"documents":true});
    let (first_server, origin) = http_server::start(pg, &config, &server)?;
    let mut php = Command::new("php");
    php.arg(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../conformance/clients/laravel/issue-invoice.php"
    ))
    .arg(bootstrap.path())
    .envs(ledger::client_env(&scope, &origin, &client, &server));
    let committed = php.env("BILLIUM_DROP_RESPONSE", "1").output()?;
    assert!(
        committed.status.success(),
        "{}",
        String::from_utf8_lossy(&committed.stderr)
    );
    // Laravel can render a boot or transport exception on stdout and still exit 0.
    let receipt = std::str::from_utf8(&committed.stdout)?;
    assert!(
        billium_core::PrefixedUlid::parse_with_prefix("cmd", receipt.trim_end()).is_ok(),
        "expected the committed command receipt, got {receipt:?}"
    );
    drop(first_server);
    let restart_started = Instant::now();
    pg.restart()?;
    let restart_time = restart_started.elapsed();
    let (_successor, origin) = http_server::start(pg, &config, &server)?;
    php.env_remove("BILLIUM_DROP_RESPONSE")
        .arg("replay")
        .env("BILLIUM_ORIGIN", origin)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let left = php.spawn()?;
    let right = php.spawn()?;
    for child in [left, right] {
        let retry = child.wait_with_output()?;
        assert!(
            retry.status.success(),
            "{}",
            String::from_utf8_lossy(&retry.stderr)
        );
        assert_eq!(std::str::from_utf8(&retry.stdout)?, receipt);
    }
    let elapsed = start.elapsed() - restart_time;
    println!("Laravel document smoke completed in {elapsed:.3?} after fixture setup");
    assert!(
        elapsed < Duration::from_secs(5),
        "smoke ran for {elapsed:?}"
    );
    Ok(())
}
