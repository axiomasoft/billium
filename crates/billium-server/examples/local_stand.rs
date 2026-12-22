//! Disposable loopback installation. Only the test container can be provisioned here.
#![forbid(unsafe_code)]
use billium_core::PrefixedUlid;
use billium_store_pg::TenantScope;
use billium_testkit::TestPg19;
use ed25519_dalek::SigningKey;
use std::{env, error::Error, io::Write, path::Path, process::Command, time::Duration};
use tempfile::NamedTempFile;

#[path = "../../billium-store-pg/tests/support/active_session.rs"]
mod active_session;
#[path = "../tests/http_server/ledger.rs"]
mod ledger;
#[path = "../tests/http_server/process.rs"]
mod process;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

const EXAMPLE: &str = "bridges/billium-laravel/examples/first-payment.php";
type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn signing_key() -> Result<SigningKey> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)?;
    Ok(SigningKey::from_bytes(&bytes))
}

fn client_file(
    scope: &TenantScope,
    origin: &str,
    client: &SigningKey,
    server: &SigningKey,
) -> Result<NamedTempFile> {
    let mut file = NamedTempFile::new()?;
    for (name, value) in ledger::client_env(scope, origin, client, server) {
        writeln!(file, "{name}={value}")?;
    }
    file.flush()?;
    Ok(file)
}

fn check_payment(grant: &Path, expected: &str, success: bool) -> Result<()> {
    let reply = Command::new("php").arg(EXAMPLE).arg(grant).output()?;
    let output = if success {
        &reply.stdout
    } else {
        &reply.stderr
    };
    if reply.status.success() != success || std::str::from_utf8(output)?.trim() != expected {
        return Err(format!("Laravel check failed while expecting {expected}").into());
    }
    if success {
        println!("{expected}");
    } else {
        println!("Wrong tenant rejected as expected ({expected})");
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let check = match env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [arg] if arg == "--check" => true,
        _ => return Err("usage: tools/bin/local-stand.sh [--check]".into()),
    };
    let executable = env::current_exe()?;
    let binary = executable
        .parent()
        .and_then(Path::parent)
        .ok_or("missing Cargo build directory")?
        .join("billium-server");
    if !binary.is_file() {
        return Err("run tools/bin/local-stand.sh to build billium-server".into());
    }
    let mut high = [0; 2];
    getrandom::fill(&mut high)?;
    let tenant = PrefixedUlid::from_parts(
        "ten",
        jiff::Timestamp::now().as_millisecond().try_into()?,
        u16::from_be_bytes(high),
        getrandom::u64()?,
    )?;
    let scope = TenantScope::new(tenant.as_str(), "inst-test", "seller-a", "test")?;
    let pg = TestPg19::start()?;
    let fixture = support::Fixture::install(&pg).await?;
    let (pool, store) = fixture.connect().await?;
    active_session::install_active_session(&pg, &store, &scope).await?;
    pool.close().await;

    let client = signing_key()?;
    let server = signing_key()?;
    let config = ledger::config(&scope, &client);
    let (mut child, origin) = process::launch(&binary, &pg.admin_url(), &config, &server, None)?;
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?
        .get(format!("{origin}/health/ready"))
        .send()
        .await?
        .error_for_status()?;
    let grant = client_file(&scope, &origin, &client, &server)?;
    println!("Billium ready at {origin} (temporary PostgreSQL 19, tenant {tenant})");
    if check {
        let other = TenantScope::new(support::TENANT, "inst-test", "seller-a", "test")?;
        let wrong = client_file(&other, &origin, &client, &server)?;
        check_payment(wrong.path(), "Billium HTTP 401", false)?;
        check_payment(
            grant.path(),
            "Accepted observation:embedded-commerz:op-1#1",
            true,
        )?;
        check_payment(
            grant.path(),
            "Replayed observation:embedded-commerz:op-1#1",
            true,
        )?;
        println!("Local Laravel check passed");
        return Ok(());
    }

    println!(
        "Laravel environment file (private): {}",
        grant.path().display()
    );
    println!("php {EXAMPLE} \"{}\"", grant.path().display());
    println!("Ctrl+C stops the server and removes this database and environment file.");
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        tokio::select! {
            result = tokio::signal::ctrl_c() => return Ok(result?),
            _ = async {
                #[cfg(unix)]
                terminate.recv().await;
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            } => return Ok(()),
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                if let Some(status) = child.0.try_wait()? {
                    return Err(format!("Billium server stopped ({status})").into());
                }
            }
        }
    }
}
