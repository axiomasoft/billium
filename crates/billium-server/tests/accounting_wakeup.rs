//! Capture the production worker's HTTP attempts across a rejection and a server restart.
#![cfg(feature = "remote")]

#[path = "../../billium-store-pg/tests/support/active_session.rs"]
mod active_session;
mod http_server;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;
#[path = "../../billium-api/tests/support/wakeup_fact.rs"]
mod wakeup_fact;

use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    routing::post,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use billium_store_pg::TenantScope;
use billium_testkit::TestPg19;
use billium_wire::WIRE_SIGNATURE_HEADER;
use ed25519_dalek::{Signature, SigningKey, VerifyingKey};
use serde_json::{Value, json};
use std::{collections::HashSet, error::Error, time::Duration};

struct Attempt {
    method: Method,
    target: Uri,
    headers: HeaderMap,
    body: Bytes,
}

impl Attempt {
    fn verify(
        &self,
        golden: &Value,
        key: &VerifyingKey,
        seen: &mut HashSet<String>,
    ) -> Result<(), Box<dyn Error>> {
        assert_eq!(self.method.as_str(), golden["method"]);
        assert_eq!(self.target.to_string(), golden["target"]);
        assert_eq!(self.headers["content-type"], "application/json");
        let signature = self.headers[WIRE_SIGNATURE_HEADER].to_str()?;
        let fields = signature.split(';').collect::<Vec<_>>();
        let ["ed25519", "kid=key", ts, nonce, sig] = fields.as_slice() else {
            return Err("unexpected producer signature fields".into());
        };
        let ts = ts
            .strip_prefix("ts=")
            .ok_or("missing timestamp")?
            .parse::<i64>()?;
        assert!(ts.abs_diff(jiff::Timestamp::now().as_second()) <= 30);
        let nonce = nonce.strip_prefix("nonce=").ok_or("missing nonce")?;
        assert_eq!(URL_SAFE_NO_PAD.decode(nonce)?.len(), 16);
        assert!(seen.insert(nonce.to_owned()), "repeated nonce");
        let sig = URL_SAFE_NO_PAD.decode(sig.strip_prefix("sig=").ok_or("missing signature")?)?;
        let mut frame = format!(
            "AXIOMA-WIRE-V1\n{}\n{}\n{ts}\n{nonce}\n",
            self.method, self.target
        )
        .into_bytes();
        frame.extend_from_slice(&self.body);
        key.verify_strict(&frame, &Signature::from_slice(&sig)?)?;
        Ok(())
    }
}

#[tokio::test]
async fn scoped_wakeup_survives_retry_and_process_restart() -> Result<(), Box<dyn Error>> {
    let golden: Value = serde_json::from_str(include_str!(
        "../../../conformance/finbridge/accounting-wakeup.json"
    ))?;
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let scope = TenantScope::new(
        support::TENANT,
        "inst_axioma_cloud_ru1",
        "seller_axioma_ooo",
        "test",
    )?;
    active_session::install_active_session(pg, &store, &scope).await?;
    wakeup_fact::seed(&store, &scope).await?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let target = golden["target"].as_str().ok_or("missing target")?;
    let endpoint = format!("http://{}{target}", listener.local_addr()?);
    let (send, mut received) = tokio::sync::mpsc::channel(1);
    let router = Router::new().route(
        target,
        post(
            move |method: Method, target: Uri, headers: HeaderMap, body: Bytes| {
                let send = send.clone();
                async move {
                    let (reply, status) = tokio::sync::oneshot::channel();
                    send.send((
                        Attempt {
                            method,
                            target,
                            headers,
                            body,
                        },
                        reply,
                    ))
                    .await
                    .unwrap();
                    status.await.unwrap()
                }
            },
        ),
    );
    let receiver = tokio::spawn(async move { axum::serve(listener, router).await });
    let server_key = SigningKey::from_bytes(&[2; 32]);
    let verifier = VerifyingKey::from_bytes(
        &URL_SAFE_NO_PAD
            .decode(golden["publicKey"].as_str().ok_or("missing public key")?)?
            .try_into()
            .map_err(|_| "invalid public key")?,
    )?;
    let ingress = SigningKey::from_bytes(&[11; 32]);
    let mut config = json!({
        "listen":"127.0.0.1:0","profile":"ledger-only","schema":"billing_test","tenant":support::TENANT,
        "installation":"inst_axioma_cloud_ru1","seller":"seller_axioma_ooo","environment":"test","client_kid":"client",
        "client_key":hex::encode(ingress.verifying_key().as_bytes()),"server_kid":"key",
        "source":"embedded-commerz","lineage":"L1","partition":"part-1","owner_session_ref":"owner-1",
        "deployment_generation":1,"attachment_generation":1,"authority_epoch":1,"epoch":1,
        "certificate":"certificate:1","expires_at":"2099-12-01T00:00:00Z",
        "accounting_subscriber":{"subscriber":"books","kid":"subscriber-key","public_key":hex::encode(ingress.verifying_key().as_bytes()),"wakeup_url":endpoint}
    });
    let mut seen = HashSet::new();
    for (subscriber, outcomes) in [
        (
            "books",
            &[StatusCode::SERVICE_UNAVAILABLE, StatusCode::OK][..],
        ),
        ("books", &[StatusCode::OK][..]),
        ("books-secondary", &[StatusCode::OK][..]),
    ] {
        config["accounting_subscriber"]["subscriber"] = json!(subscriber);
        let (_process, _) = http_server::start(pg, &config, &server_key)?;
        for outcome in outcomes {
            let (attempt, reply) = tokio::time::timeout(Duration::from_secs(20), received.recv())
                .await?
                .ok_or("missing wakeup")?;
            attempt.verify(&golden, &verifier, &mut seen)?;
            let body = golden["canonicalBody"]
                .as_str()
                .ok_or("missing body")?
                .replace("\"books\"", &format!("\"{subscriber}\""));
            assert_eq!(attempt.body.as_ref(), body.as_bytes());
            let expected_key = if subscriber == "books" {
                golden["idempotencyKey"].as_str().ok_or("missing key")?
            } else {
                "0493b6f711690d7ec16bbf658dbdb127c9b9ff433327d88f63f3ab3384d7fd65"
            };
            assert_eq!(attempt.headers["Idempotency-Key"], expected_key);
            reply.send(*outcome).map_err(|_| "connection closed")?;
        }
    }
    receiver.abort();
    Ok(())
}
