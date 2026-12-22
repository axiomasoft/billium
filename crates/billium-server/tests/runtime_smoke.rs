//! Profile and lifecycle smoke through the production server binary.

use billium_store_pg::TenantScope;
use billium_testkit::TestPg19;
use billium_wire::{Ed25519Signer, WIRE_SIGNATURE_HEADER, sign_json};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use std::{
    error::Error,
    process::Command,
    time::{Duration, Instant},
};

#[path = "../../billium-store-pg/tests/support/active_session.rs"]
mod active_session;
mod http_server;
#[path = "../../billium-api/tests/support/signed_request.rs"]
mod signed_request;
const SCOPE: (&str, &str, &str, &str) = (support::TENANT, "inst-test", "seller-a", "test");
#[path = "runtime_smoke/request_freshness.rs"]
mod request_freshness;
#[path = "runtime_smoke/shutdown.rs"]
mod shutdown;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

fn config(client: &SigningKey) -> Value {
    json!({
        "listen":"127.0.0.1:0","profile":"ledger-only","schema":"billing_test","tenant":support::TENANT,
        "installation":"inst-test","seller":"seller-a","environment":"test","client_kid":"client",
        "client_key":hex::encode(client.verifying_key().as_bytes()),"server_kid":"server",
        "source":"embedded-commerz","lineage":"L1","partition":"part-1","owner_session_ref":"owner-1",
        "deployment_generation":1,"attachment_generation":1,"authority_epoch":1,"epoch":1,
        "certificate":"certificate:1","expires_at":"2099-12-01T00:00:00Z"
    })
}

fn check_config(config: &Value) -> Result<std::process::Output, Box<dyn Error>> {
    let file = tempfile::NamedTempFile::new()?;
    std::fs::write(file.path(), config.to_string())?;
    Ok(Command::new(env!("CARGO_BIN_EXE_billium-server"))
        .arg("--check-config")
        .env("BILLIUM_HOST_CONFIG", file.path())
        .output()?)
}

#[test]
fn binary_selects_only_configured_components() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let mut config = config(&SigningKey::from_bytes(&[11; 32]));
    let minimal = check_config(&config)?;
    assert!(minimal.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&minimal.stdout)?,
        json!({
            "profile":"ledger-only","modules":["platform","ledger"],
            "accounting_export":false,"history_import":false,
            "accounting_wakeup":false,"otlp_metrics":false,"outgoing_payments":false
        })
    );
    for tenant in [
        None,
        Some(json!("")),
        Some(json!("shared")),
        Some(Value::Null),
    ] {
        let mut incomplete = config.clone();
        let fields = incomplete.as_object_mut().ok_or("expected a grant")?;
        fields.remove("tenant");
        if let Some(value) = tenant {
            fields.insert("tenant".into(), value);
        }
        let result = check_config(&incomplete)?;
        assert!(!result.status.success());
        assert!(!String::from_utf8(result.stderr)?.contains("owner-1"));
    }
    let mut unsupported = config.clone();
    unsupported["require_fresh_signatures"] = json!(false);
    assert!(!check_config(&unsupported)?.status.success());
    let mut nested = config.clone();
    let seller = nested.as_object_mut().unwrap().remove("seller").unwrap();
    let epoch = nested
        .as_object_mut()
        .unwrap()
        .remove("authority_epoch")
        .unwrap();
    nested["seller_routing"] =
        json!({"mode":"single_seller", "seller":seller, "authority_epoch":epoch});
    assert!(!check_config(&nested)?.status.success());
    config["profile"] = json!("standalone-billium");
    assert!(!check_config(&config)?.status.success());
    config["profile"] = json!("remote-billium");
    let remote = check_config(&config)?;
    assert_eq!(remote.status.success(), cfg!(feature = "remote"));
    if remote.status.success() {
        let selection: Value = serde_json::from_slice(&remote.stdout)?;
        assert_eq!(selection["outgoing_payments"], false);
        assert_eq!(selection["otlp_metrics"], false);
        assert_eq!(selection["accounting_wakeup"], false);
    }
    config["outgoing_payments"] = json!(true);
    assert!(!check_config(&config)?.status.success());
    let endpoint = json!({
        "url":"http://127.0.0.1:8081/spi", "kid":"provider",
        "public_key":hex::encode(SigningKey::from_bytes(&[37; 32]).verifying_key().as_bytes())
    });
    config["host_spi"] = json!({"payment":{
        "namespace":"checkout", "active":"qualified", "writer":endpoint,
        "drivers":{"qualified":{"endpoint":endpoint,"actions":["execute"]}}
    }});
    let configured = check_config(&config)?;
    assert_eq!(configured.status.success(), cfg!(feature = "remote"));
    if configured.status.success() {
        let selection: Value = serde_json::from_slice(&configured.stdout)?;
        assert_eq!(selection["outgoing_payments"], true);
        assert_eq!(
            selection["modules"],
            json!(["platform", "ledger", "execution"])
        );
        config["outgoing_payments"] = json!(false);
        assert!(!check_config(&config)?.status.success());
        config["outgoing_payments"] = json!(true);
        config["profile"] = json!("ledger-only");
        assert!(!check_config(&config)?.status.success());
    }
    assert!(start.elapsed() < Duration::from_secs(5));
    Ok(())
}

#[tokio::test]
async fn binary_reports_readiness_and_drains() -> Result<(), Box<dyn Error>> {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let scope = TenantScope::new(support::TENANT, "inst-test", "seller-a", "test")?;
    active_session::install_active_session(pg, &store, &scope).await?;
    let start = Instant::now();
    let client = SigningKey::from_bytes(&[11; 32]);
    let server_key = SigningKey::from_bytes(&[23; 32]);
    let config = config(&client);
    let signer = Ed25519Signer::new("client".into(), client);
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()?;
    let image = std::env::var("BILLIUM_SMOKE_IMAGE").ok();
    let (mut server, origin) =
        http_server::start_process(&pg.admin_url(), &config, &server_key, image.as_deref())?;
    assert_eq!(
        http.get(format!("{origin}/health/live"))
            .send()
            .await?
            .status(),
        200
    );
    let ready = http.get(format!("{origin}/health/ready")).send().await?;
    assert_eq!(ready.status(), 200);
    assert_eq!(
        ready.headers()["x-billium-readiness"],
        "billium.server.readiness"
    );
    let path = "/billium/ready";
    let headers = || {
        signed_request::headers(
            &signer,
            SCOPE,
            "GET",
            path,
            json!({"method":"GET","path":path}).to_string().as_bytes(),
            None,
        )
    };
    assert_eq!(
        http.get(format!("{origin}{path}")).send().await?.status(),
        401
    );
    assert_eq!(
        http.get(format!("{origin}{path}"))
            .headers(headers()?)
            .send()
            .await?
            .status(),
        200
    );
    #[cfg(unix)]
    {
        shutdown::signal(&server, "-TERM")?;
        shutdown::exited(&mut server).await?;
        if image.is_some() {
            println!("Container readiness and graceful shutdown passed");
        }
    }
    #[cfg(not(unix))]
    drop(server);
    // Mounting the accounting subscriber requires signed seller requests.
    {
        let mut independent = config.clone();
        independent["accounting_subscriber"] = json!({
            "subscriber":"books", "kid":"subscriber",
            "public_key":independent["client_key"],
        });
        let (_server, base) = http_server::start(pg, &independent, &server_key)?;
        let path = "/billium/v1/sellers/seller-a/accounting/facts";
        assert_eq!(
            http.get(format!("{base}{path}")).send().await?.status(),
            401
        );
    }
    if cfg!(feature = "remote") {
        let mut config = config.clone();
        config["profile"] = json!("remote-billium");
        config["accounting_tax_context"] = json!({"taxabilityClass":"out_of_scope"});
        let collector = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        config["otlp_metrics"] =
            json!({"endpoint":format!("http://{}/v1/metrics", collector.local_addr()?)});
        let (metrics, mut reports) = tokio::sync::mpsc::channel(1);
        let collector = tokio::spawn(async move {
            let router = axum::Router::new().route(
                "/v1/metrics",
                axum::routing::post(move |body: String| async move {
                    let _ = metrics.try_send(body);
                    axum::http::StatusCode::OK
                }),
            );
            axum::serve(collector, router).await
        });
        let (_remote, origin) = http_server::start(pg, &config, &server_key)?;
        assert_eq!(
            http.get(format!("{origin}/health/live"))
                .send()
                .await?
                .status(),
            200
        );
        let ready = http.get(format!("{origin}/health/ready")).send().await?;
        assert_eq!(ready.status(), 503);
        assert_eq!(
            ready.headers()["x-billium-readiness"],
            "billium.server.outgoing_disabled"
        );
        assert_eq!(
            http.get(format!("{origin}{path}"))
                .headers(headers()?)
                .send()
                .await?
                .status(),
            503
        );
        for route in ["observations", "payments/execute", "receivable-commands"] {
            assert_eq!(
                http.post(format!("{origin}/billium/v1/sellers/seller-a/{route}"))
                    .send()
                    .await?
                    .status(),
                404
            );
        }
        let report = tokio::time::timeout(Duration::from_secs(2), reports.recv())
            .await?
            .ok_or("missing OTLP report")?;
        collector.abort();
        let body: Value = serde_json::from_str(&report)?;
        let gauges = body["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
            .as_array()
            .ok_or("missing gauges")?;
        assert_eq!(gauges.len(), 13);
        let value = |name: &str| -> Result<i64, Box<dyn Error>> {
            let metric = gauges
                .iter()
                .find(|m| m["name"] == name)
                .ok_or_else(|| format!("missing gauge {name}"))?;
            let unit = match name {
                "billium_outbox_lag_seconds" => "s",
                "billium_pool_acquire_wait_us" | "billium_pool_acquire_max_us" => "us",
                _ => "1",
            };
            assert_eq!(metric["unit"], unit, "{name}");
            assert_eq!(
                metric["gauge"]["dataPoints"].as_array().map(Vec::len),
                Some(1)
            );
            Ok(metric["gauge"]["dataPoints"][0]["asInt"]
                .as_str()
                .ok_or("missing asInt")?
                .parse()?)
        };
        assert_eq!(value("billium_outbox_lag_seconds")?, 0);
        assert_eq!(value("billium_execution_unknown")?, 0);
        assert!(value("billium_pool_acquire_count")? > 0);
        assert!(value("billium_pool_acquire_wait_us")? >= 0);
        assert!(value("billium_pool_acquire_max_us")? >= 0);
        for name in [
            "billium_outbox_parked_total",
            "billium_outbox_expired_claims",
            "billium_execution_expired_windows",
            "billium_pool_acquire_timeouts",
            "billium_pg_lock_timeouts",
            "billium_pg_deadlocks",
            "billium_pg_statement_timeouts",
            "billium_pg_serialization_failures",
        ] {
            assert_eq!(value(name)?, 0, "{name}");
        }
    }
    assert!(start.elapsed() < Duration::from_secs(5));
    request_freshness::verify(pg, &http, &config, &signer, &server_key).await?;
    // Separate fault checks from the healthy startup budget.
    {
        let (_process, base) = http_server::start(pg, &config, &server_key)?;
        shutdown::readiness_recovers(pg, &http, &base).await?;
    }
    #[cfg(unix)]
    {
        shutdown::drain_and_replay(pg, &http, &config, &signer, &server_key).await?;
        let mut tx = store.begin_read(&scope).await?;
        let amounts: Vec<i64> =
            sqlx::query_scalar("SELECT captured_minor FROM billium_payment_revision")
                .fetch_all(tx.conn())
                .await?;
        assert_eq!(amounts, [1_000]);
        tx.commit().await?;
    }
    Ok(())
}

#[test]
fn rejects_bad_limits_and_identifies_missing_settings_without_secrets() -> Result<(), Box<dyn Error>>
{
    let mut config = config(&SigningKey::from_bytes(&[11; 32]));
    for bad in [
        json!(0),
        json!(-1),
        json!(4_294_967_296_u64),
        json!("8"),
        Value::Null,
    ] {
        config["max_connections"] = bad;
        assert!(!check_config(&config)?.status.success());
    }
    config["max_connections"] = json!(1);
    assert!(check_config(&config)?.status.success());
    let file = tempfile::NamedTempFile::new()?;
    std::fs::write(file.path(), config.to_string())?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_billium-server"));
    command.env_clear();
    for missing in [
        "BILLIUM_HOST_CONFIG",
        "BILLIUM_SIGNING_SEED",
        "DATABASE_URL",
    ] {
        let output = command.output()?;
        assert!(!output.status.success());
        let message = String::from_utf8(output.stderr)?;
        assert!(message.contains(missing), "{message}");
        assert!(!message.contains(&"09".repeat(32)));
        if missing == "BILLIUM_HOST_CONFIG" {
            command.env(missing, file.path());
        } else {
            command.env(missing, "09".repeat(32));
        }
    }
    let output = command
        .env("DATABASE_URL", "postgres://user:private@localhost:bad")
        .output()?;
    assert!(!output.status.success());
    let message = String::from_utf8(output.stderr)?;
    assert!(message.contains("invalid PostgreSQL"));
    assert!(!message.contains("private"));
    Ok(())
}
