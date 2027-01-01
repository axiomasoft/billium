//! An operator turns accounting export on for a seller with history: the write-off and its
//! reversal arrive over signed HTTP, the writer is sealed, and the server command publishes them.
//! A second command then hands the right to acknowledge those facts to named owners.

#[path = "accounting_operator/ack_owner.rs"]
mod ack_owner;
#[path = "../../store-pg/tests/support/active_session.rs"]
mod active_session;
mod http_server;
#[path = "../../api/tests/support/signed_request.rs"]
mod signed_request;
#[path = "../../store-pg/tests/support/mod.rs"]
mod support;

use billium_store_pg::TenantScope;
use billium_testkit::TestPg19;
use billium_wire::{Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, verify_json};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use std::{
    collections::HashMap,
    error::Error,
    process::{Command, Output},
};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const SCOPE: (&str, &str, &str, &str) = (support::TENANT, "inst-test", "seller-a", "test");
const DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct Client {
    http: reqwest::Client,
    origin: String,
    signer: Ed25519Signer,
    verifier: Ed25519Verifier,
}

impl Client {
    async fn send(&self, key: &str, operation: &str, input: Value) -> Result<(u16, Value)> {
        let body = json!({
            "schema":"ledger.receivable.command.v1","sellerRef":"seller-a","environment":"test",
            "installationRef":"inst-test","commandKey":key,
            "command":{"operation":operation,"input":input}
        })
        .to_string();
        let path = "/billium/v1/sellers/seller-a/receivable-commands";
        let response = self
            .http
            .post(format!("{}{path}", self.origin))
            .header("content-type", "application/json")
            .headers(signed_request::headers(
                &self.signer,
                SCOPE,
                "POST",
                path,
                body.as_bytes(),
                Some(key),
            )?)
            .body(body)
            .send()
            .await?;
        let status = response.status().as_u16();
        let signature = response.headers()[WIRE_SIGNATURE_HEADER]
            .to_str()?
            .to_owned();
        let (_, reply) = verify_json(&self.verifier, &signature, &response.bytes().await?)?;
        Ok((status, reply.decode()?))
    }

    async fn accept(&self, key: &str, operation: &str, input: Value) -> Result<Value> {
        let (status, reply) = self.send(key, operation, input).await?;
        assert_eq!(status, 200, "{operation}: {reply}");
        Ok(reply)
    }
}

fn rub(minor: &str) -> Value {
    json!({"minor":minor,"currency":"RUB"})
}

fn operator(args: &[&str], database: &str, config: &Value) -> Result<Output> {
    let file = tempfile::NamedTempFile::new()?;
    std::fs::write(file.path(), config.to_string())?;
    Ok(Command::new(env!("CARGO_BIN_EXE_billium-server"))
        .args(args)
        .env("BILLIUM_HOST_CONFIG", file.path())
        .env("DATABASE_URL", database)
        .env("BILLIUM_SIGNING_SEED", hex::encode([23; 32]))
        .output()?)
}

fn backfill(database: &str, config: &Value) -> Result<Output> {
    operator(&["--backfill-accounting"], database, config)
}

fn refused(output: &Output, reason: &str) {
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && error.contains(reason),
        "{error}"
    );
}

#[tokio::test]
async fn operator_publishes_history_and_assigns_its_reader() -> Result {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let scope = TenantScope::new(SCOPE.0, SCOPE.1, SCOPE.2, SCOPE.3)?;
    active_session::install_active_session(pg, &store, &scope).await?;
    let client = SigningKey::from_bytes(&[11; 32]);
    let server = SigningKey::from_bytes(&[23; 32]);
    let mut config = json!({"listen":"127.0.0.1:0","schema":"billing_test","tenant":support::TENANT,
        "installation":"inst-test","seller":"seller-a","environment":"test","client_kid":"client",
        "client_key":hex::encode(client.verifying_key().as_bytes()),"server_kid":"server",
        "source":"embedded-commerz","lineage":"L1","partition":"part-1","owner_session_ref":"owner-1",
        "deployment_generation":1,"attachment_generation":1,"authority_epoch":1,"epoch":1,
        "certificate":"certificate:1","expires_at":"2099-12-01T00:00:00Z",
        "host_operations":{"receivables":true}});
    let (_server, origin) = http_server::start(pg, &config, &server)?;
    let client = Client {
        http: reqwest::Client::new(),
        origin,
        signer: Ed25519Signer::new("client".into(), client),
        verifier: Ed25519Verifier::new(HashMap::from([("server".into(), server.verifying_key())])),
    };
    let obligation = "obl_01J00000000000000000000001";
    client.accept("debt", "recordObligation", json!({
        "billingAccountRef":"account-1","obligationRef":obligation,"basisRef":"order","customerRef":"buyer-1",
        "componentRef":"item","termsDigest":DIGEST,"money":rub("12000")})).await?;
    client
        .accept(
            "draft",
            "createInvoice",
            json!({
        "billingAccountRef":"account-1","invoiceRef":"inv-1","customerRef":"buyer-1",
        "lines":[{"obligationRef":obligation,"taxMinor":"0"}]}),
        )
        .await?;
    client
        .accept(
            "issue",
            "issueInvoice",
            json!({"billingAccountRef":"account-1","invoiceRef":"inv-1"}),
        )
        .await?;
    client
        .accept(
            "write-off",
            "recordWriteOff",
            json!({
        "billingAccountRef":"account-1","correctionRef":"wo-1","invoiceRef":"inv-1",
        "money":rub("12000"),"reason":"bad_debt"}),
        )
        .await?;
    let reversal = |reference: &str, minor: &str| {
        json!({"billingAccountRef":"account-1","reversalRef":reference,"correctionRef":"wo-1",
            "invoiceRef":"inv-1","money":rub(minor),"reason":"buyer_paid"})
    };
    let first = client
        .accept("back", "reverseWriteOff", reversal("back", "5000"))
        .await?;
    assert_eq!(first["replayed"], false);
    assert_eq!(first["result"]["amount_minor"], "5000", "{first}");
    let replay = client
        .accept("back", "reverseWriteOff", reversal("back", "5000"))
        .await?;
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["receiptRef"], first["receiptRef"]);
    let (status, problem) = client
        .send("more", "reverseWriteOff", reversal("more", "7001"))
        .await?;
    assert_eq!(
        (status, &problem["code"]),
        (409, &json!("billium.allocation.exceeds_open")),
        "{problem}"
    );

    let mut database = reqwest::Url::parse(&pg.admin_url())?;
    database
        .set_username("billium_app")
        .map_err(|()| "invalid application URL")?;
    refused(
        &backfill(database.as_str(), &config)?,
        "accounting_tax_context",
    );
    config["accounting_tax_context"] =
        json!({"taxabilityClass":"STANDARD_TAXABLE","priceIncludesVat":true});
    // The writer is still admitted, so nothing may be published beside it.
    refused(
        &backfill(database.as_str(), &config)?,
        "billium.recovery.required",
    );
    let mut owner = PgConnection::connect(&pg.admin_url()).await?;
    sqlx::query("UPDATE billing_test.billium_financial_session SET state='sealed',sealed_at=clock_timestamp()")
        .execute(&mut owner)
        .await?;
    refused(
        &backfill(database.as_str(), &config)?,
        "billium.capability.unsupported",
    );

    config["accounting_write_off_reversals"] = json!(true);
    for published in [1, 0] {
        let output = backfill(database.as_str(), &config)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // The refused run had already published the invoice and the write-off.
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout)?,
            json!({"examined":3,"published":published,"historyPruned":false})
        );
    }
    let facts: Vec<(String, i64)> = sqlx::query_as(
        "SELECT f.fact_type,c.open_ar::bigint FROM billing_test.billium_accounting_fact f
         JOIN billing_test.billium_balance_checkpoint c USING (cursor_seq) ORDER BY cursor_seq",
    )
    .fetch_all(&mut owner)
    .await?;
    assert_eq!(
        facts,
        [
            ("invoice.issued".to_owned(), 12_000),
            ("write_off.recorded".to_owned(), 0),
            ("write_off.reversed".to_owned(), 5_000),
        ]
    );
    ack_owner::moves_between_named_owners(pg, database.as_str(), config, &server).await
}
