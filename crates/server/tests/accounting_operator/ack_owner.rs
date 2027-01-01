//! ACK ownership through the operator command and the signed accounting routes.
use super::{Client, Result, SCOPE, http_server, operator, refused, signed_request};
use billium_testkit::TestPg19;
use billium_wire::{Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, verify_json};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use std::collections::HashMap;

const ROOT: &str = "/billium/v1/sellers/seller-a/accounting";

fn context(schema: &str) -> Value {
    json!({"schema":schema,"tenantRef":SCOPE.0,"installationRef":SCOPE.1,"sellerRef":SCOPE.2,
        "environment":SCOPE.3,"subscriberRef":"books"})
}

fn owned(owner: &str, generation: &str, attempt: &str, cursor: &str) -> Value {
    let mut ack = context("billium.accounting.ack.v2");
    ack["ownerRef"] = json!(owner);
    ack["generation"] = json!(generation);
    ack["attemptRef"] = json!(attempt);
    ack["ackedCursorSeq"] = json!(cursor);
    ack
}

/// Every successful reply must satisfy the published contract.
fn matches_contract(name: &str, reply: &Value) -> Result {
    let contract: Value = serde_json::from_str(include_str!(
        "../../../../contracts/openapi/accounting-export.json"
    ))?;
    let schema = &contract["components"]["schemas"][name];
    assert!(jsonschema::is_valid(schema, reply), "{name}: {reply}");
    Ok(())
}

impl Client {
    async fn accounting(
        &self,
        signer: &Ed25519Signer,
        target: &str,
        ack: Option<&Value>,
    ) -> Result<(u16, Value)> {
        let (method, input) = if let Some(ack) = ack {
            ("POST", ack.to_string())
        } else {
            let mut input = context("billium.accounting.request.v1");
            input["method"] = json!("GET");
            input["target"] = json!(target);
            ("GET", input.to_string())
        };
        let headers =
            signed_request::headers(signer, SCOPE, method, target, input.as_bytes(), None)?;
        let url = format!("{}{target}", self.origin);
        let request = match ack {
            Some(_) => self
                .http
                .post(url)
                .header("content-type", "application/json")
                .body(input),
            None => self.http.get(url),
        };
        let response = request.headers(headers).send().await?;
        let status = response.status().as_u16();
        let signature = response.headers()[WIRE_SIGNATURE_HEADER]
            .to_str()?
            .to_owned();
        let (_, reply) = verify_json(&self.verifier, &signature, &response.bytes().await?)?;
        Ok((status, reply.decode()?))
    }
}

struct Console<'a> {
    database: &'a str,
    config: Value,
}

impl Console<'_> {
    fn run(&self, transition: &Value) -> Result<std::process::Output> {
        let file = tempfile::NamedTempFile::new()?;
        std::fs::write(file.path(), transition.to_string())?;
        let path = file.path().to_str().ok_or("temporary path")?;
        operator(
            &["--accounting-ack-owner", path],
            self.database,
            &self.config,
        )
    }

    fn apply(&self, transition: &Value) -> Result<Value> {
        let output = self.run(transition)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }
}

fn step(operation: &str, action: &str, generation: &str, owner: Option<&str>) -> Value {
    json!({"operationRef":operation,"action":action,"expectedGeneration":generation,"ownerRef":owner})
}

pub(super) async fn moves_between_named_owners(
    pg: &TestPg19,
    database: &str,
    mut config: Value,
    server: &SigningKey,
) -> Result {
    let (old_key, new_key) = (
        SigningKey::from_bytes(&[31; 32]),
        SigningKey::from_bytes(&[41; 32]),
    );
    let public = |key: &SigningKey| hex::encode(key.verifying_key().as_bytes());
    let plain = config.clone();
    config["accounting_subscriber"] = json!({
        "subscriber":"books","kid":"old-kid","public_key":public(&old_key),
        "additional_keys":{"new-kid":public(&new_key)},
        "owner_keys":{"old-kid":"old","new-kid":"new"}
    });
    for (field, value) in [
        ("seller_routes_only", json!(false)),
        ("owner_keys", json!({"lost-kid":"old"})),
        ("owner_keys", json!({"old-kid":""})),
    ] {
        let mut bad = config.clone();
        bad["accounting_subscriber"][field] = value;
        let output = operator(&["--check-config"], database, &bad)?;
        assert!(!output.status.success(), "{field}");
    }
    let (_server, origin) = http_server::start(pg, &config, server)?;
    let client = Client {
        http: reqwest::Client::new(),
        origin,
        signer: Ed25519Signer::new("old-kid".into(), old_key),
        verifier: Ed25519Verifier::new(HashMap::from([("server".into(), server.verifying_key())])),
    };
    let new = Ed25519Signer::new("new-kid".into(), new_key);
    for removed in ["facts", "reconciliation/account-62", "cursors/ack"] {
        let url = format!("{}/api/v1/aifina/{removed}", client.origin);
        assert_eq!(client.http.get(url).send().await?.status(), 404);
    }

    // Without an owner the subscription accepts the plain ACK.
    let path = format!("{ROOT}/cursors/ack");
    let mut plain_ack = context("billium.accounting.ack.v1");
    plain_ack["ackedCursorSeq"] = json!("1");
    let (status, receipt) = client
        .accounting(&client.signer, &path, Some(&plain_ack))
        .await?;
    assert_eq!(status, 200, "{receipt}");
    matches_contract("Receipt", &receipt)?;

    let console = Console { database, config };
    let unset = Console {
        database,
        config: plain,
    };
    let open = step("open", "openClosed", "0", None);
    refused(&unset.run(&open)?, "accounting_subscriber");
    let assign_old = step("assign-old", "assign", "0", Some("old"));
    refused(&console.run(&assign_old)?, "apply openClosed");
    assert_eq!(console.apply(&open)?["state"], "frozen");
    refused(
        &console.run(&step("typo", "assign", "0", Some("odl")))?,
        "bind a key to this owner",
    );
    let first = console.apply(&assign_old)?;
    assert_eq!(
        (&first["state"], &first["generation"], &first["ownerRef"]),
        (&json!("active"), &json!("1"), &json!("old"))
    );
    assert_eq!(console.apply(&assign_old)?, first);

    plain_ack["ackedCursorSeq"] = json!("2");
    let by_old = owned("old", "1", "old-2", "2");
    for (case, signer, ack, expected) in [
        ("ownerless", &client.signer, &plain_ack, 403),
        ("key of another owner", &new, &by_old, 403),
        ("owner", &client.signer, &by_old, 200),
        ("replay", &client.signer, &by_old, 200),
    ] {
        let (status, reply) = client.accounting(signer, &path, Some(ack)).await?;
        assert_eq!(status, expected, "{case}: {reply}");
        if status == 200 {
            matches_contract("OwnedReceipt", &reply)?;
            assert_eq!(reply["acceptedSeq"], "2");
        }
    }

    // A handoff first closes the gate. The new owner continues from the same watermark.
    let assign_new = step("assign-new", "assign", "1", Some("new"));
    refused(&console.run(&assign_new)?, "another state or generation");
    console.apply(&step("freeze-old", "freeze", "1", None))?;
    let late = owned("old", "1", "old-3", "3");
    let (status, _) = client
        .accounting(&client.signer, &path, Some(&late))
        .await?;
    assert_eq!(status, 403);
    let second = console.apply(&assign_new)?;
    assert_eq!(
        (&second["generation"], &second["previousOwnerRef"]),
        (&json!("2"), &json!("old"))
    );
    for (signer, ack, expected) in [
        (&client.signer, late, 403),
        (&new, owned("new", "2", "new-3", "3"), 200),
    ] {
        let (status, reply) = client.accounting(signer, &path, Some(&ack)).await?;
        assert_eq!(status, expected, "{reply}");
    }
    for (attempt, found) in [("old-2", true), ("new-3", true), ("old-3", false)] {
        let target = format!("{path}/outcome?attemptRef={attempt}");
        let (status, outcome) = client.accounting(&new, &target, None).await?;
        assert_eq!(status, 200, "{outcome}");
        matches_contract("AckOutcome", &outcome)?;
        assert_eq!(outcome["found"], found, "{attempt}");
        assert_eq!(outcome["currentThroughSeq"], "3");
        assert_eq!(outcome["admission"]["ownerRef"], "new");
    }
    Ok(())
}
