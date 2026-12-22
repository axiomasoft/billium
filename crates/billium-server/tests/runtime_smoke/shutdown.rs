use super::*;
#[cfg(unix)]
use billium_wire::{Ed25519Verifier, verify_json};
use sqlx::{Connection, PgConnection, Postgres, Transaction};
#[cfg(unix)]
#[path = "../../../billium-store-pg/tests/support/lock_wait.rs"]
mod lock_wait;

async fn block_admission(
    owner: &mut PgConnection,
) -> Result<Transaction<'_, Postgres>, sqlx::Error> {
    let mut barrier = owner.begin().await?;
    sqlx::query("LOCK TABLE billing_test.billium_financial_session IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *barrier)
        .await?;
    Ok(barrier)
}

pub(super) async fn readiness_recovers(
    pg: &TestPg19,
    http: &reqwest::Client,
    origin: &str,
) -> Result<(), Box<dyn Error>> {
    let mut owner = PgConnection::connect(&pg.admin_url()).await?;
    let barrier = block_admission(&mut owner).await?;
    let ready = || http.get(format!("{origin}/health/ready")).send();
    let unavailable = ready().await?;
    assert_eq!(unavailable.status(), 503);
    assert_eq!(
        unavailable.headers()["x-billium-readiness"],
        "billium.server.database_unavailable"
    );
    assert_eq!(
        http.get(format!("{origin}/health/live"))
            .send()
            .await?
            .status(),
        200
    );
    barrier.rollback().await?;
    let recovered = ready().await?;
    assert_eq!(recovered.status(), 200);
    assert_eq!(
        recovered.headers()["x-billium-readiness"],
        "billium.server.readiness"
    );
    Ok(())
}

#[cfg(unix)]
pub(super) fn signal(server: &http_server::Server, name: &str) -> Result<(), Box<dyn Error>> {
    assert!(
        Command::new("kill")
            .args([name, &server.0.id().to_string()])
            .status()?
            .success()
    );
    Ok(())
}

#[cfg(unix)]
pub(super) async fn exited(server: &mut http_server::Server) -> Result<(), Box<dyn Error>> {
    let status = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(status) = server.0.try_wait()? {
                return Ok::<_, std::io::Error>(status);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    assert!(status.success());
    Ok(())
}

#[cfg(unix)]
pub(super) async fn drain_and_replay(
    pg: &TestPg19,
    http: &reqwest::Client,
    config: &Value,
    signer: &Ed25519Signer,
    key: &SigningKey,
) -> Result<(), Box<dyn Error>> {
    let (mut server, origin) = http_server::start(pg, config, key)?;
    let body = include_str!(
        "../../../billium-store-pg/tests/fixtures/apply-gap-parked-then-drained.jsonl"
    )
    .lines()
    .next()
    .ok_or("missing observation")?;
    let path = "/billium/v1/sellers/seller-a/observations";
    let request_builder = |base: &str| -> Result<_, Box<dyn Error>> {
        let headers = signed_request::headers(signer, SCOPE, "POST", path, body.as_bytes(), None)?;
        Ok(http
            .post(format!("{base}{path}"))
            .header("content-type", "application/json")
            .headers(headers)
            .body(body))
    };
    let verifier = Ed25519Verifier::new(std::collections::HashMap::from([(
        "server".into(),
        key.verifying_key(),
    )]));
    let mut owner = PgConnection::connect(&pg.admin_url()).await?;
    let barrier = block_admission(&mut owner).await?;
    let mut monitor = PgConnection::connect(&pg.admin_url()).await?;
    let payment = tokio::spawn(request_builder(&origin)?.send());
    lock_wait::blocked_writer(&mut monitor).await?;
    let request = tokio::spawn(http.get(format!("{origin}/health/ready")).send());
    lock_wait::blocked_writers(&mut monitor, 2).await?;
    signal(&server, "-TERM")?;
    // The listener must stop accepting before we release the admitted request.
    let addr = origin.strip_prefix("http://").ok_or("missing address")?;
    tokio::time::timeout(Duration::from_secs(1), async {
        while !listener_closed(tokio::net::TcpStream::connect(addr).await.map(drop))? {
            tokio::task::yield_now().await;
        }
        Ok::<_, std::io::Error>(())
    })
    .await??;
    assert!(server.0.try_wait()?.is_none());
    barrier.rollback().await?;
    let response = request.await??;
    assert_eq!(response.status(), 503);
    assert_eq!(
        response.headers()["x-billium-readiness"],
        "billium.server.draining"
    );
    let first = receipt(&verifier, payment.await??, false).await?;
    exited(&mut server).await?;
    let (_next, base) = http_server::start(pg, config, key)?;
    let replay = receipt(&verifier, request_builder(&base)?.send().await?, true).await?;
    assert_eq!(replay, first);
    Ok(())
}

#[cfg(unix)]
fn listener_closed(probe: std::io::Result<()>) -> std::io::Result<bool> {
    use std::io::ErrorKind;
    match probe {
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => Ok(true),
        // A probe racing listener shutdown can be reset. Require a fresh refusal.
        Err(e) if e.kind() == ErrorKind::ConnectionReset => Ok(false),
        Ok(()) => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
#[test]
fn listener_reset_requires_another_probe() -> std::io::Result<()> {
    use std::io::ErrorKind;
    assert!(!listener_closed(Ok(()))?);
    assert!(!listener_closed(Err(ErrorKind::ConnectionReset.into()))?);
    assert!(listener_closed(Err(ErrorKind::ConnectionRefused.into()))?);
    assert_eq!(
        listener_closed(Err(ErrorKind::TimedOut.into()))
            .unwrap_err()
            .kind(),
        ErrorKind::TimedOut
    );
    Ok(())
}

#[cfg(unix)]
async fn receipt(
    verifier: &Ed25519Verifier,
    response: reqwest::Response,
    replayed: bool,
) -> Result<Value, Box<dyn Error>> {
    assert_eq!(response.status(), 200);
    let sig = response.headers()[WIRE_SIGNATURE_HEADER]
        .to_str()?
        .to_owned();
    let bytes = response.bytes().await?;
    let (_, doc) = verify_json(verifier, &sig, &bytes)?;
    let receipt: Value = doc.decode()?;
    assert_eq!(receipt["receiptRef"], "observation:embedded-commerz:op-1#1");
    assert_eq!(receipt["replayed"], replayed);
    assert!(receipt["body"].is_object());
    Ok(receipt["body"].clone())
}

#[cfg(unix)]
#[tokio::test]
async fn dynamic_server_handles_interrupt_during_relay_outage() -> Result<(), Box<dyn Error>> {
    use std::io::Read;
    let key = |seed| {
        hex::encode(
            SigningKey::from_bytes(&[seed; 32])
                .verifying_key()
                .as_bytes(),
        )
    };
    let config = json!({
        "listen":"127.0.0.1:0","schema":"dynamic_test","tenant":"tenant","installation":"inst",
        "environment":"test","server_kid":"server",
        "seller_routing":{"mode":"dynamic_installation","trusted_host_keys":{"host":key(11)},
        "admin_keys":{"admin":key(19)},"max_rps_per_seller":10}
    });
    // Accept one connection but hold the PostgreSQL handshake until SIGINT.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("postgres://{}/postgres", listener.local_addr()?);
    let (mut server, origin) =
        http_server::start_at(&url, &config, &SigningKey::from_bytes(&[23; 32]))?;
    let (connection, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await??;
    assert!(origin.starts_with("http://127.0.0.1:"));
    signal(&server, "-INT")?;
    drop(listener);
    drop(connection);
    exited(&mut server).await?;
    let mut log = String::new();
    server
        .0
        .stderr
        .take()
        .ok_or("missing diagnostics")?
        .read_to_string(&mut log)?;
    assert_eq!(log.trim(), "billium.server.nonce_prune_unavailable");
    Ok(())
}
