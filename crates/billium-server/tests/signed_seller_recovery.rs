//! An external worker can lose its response after commit while the bank reports
//! the same capture independently. Recover using only the signed HTTP surface.
use billium_testkit::TestPg19;
use serde_json::{Value, json};
use signed_seller::{Host, Result};

#[expect(
    dead_code,
    reason = "This client uses no direct database probes or cutover operations"
)]
#[path = "http_server/signed_seller.rs"]
mod signed_seller;
#[expect(
    dead_code,
    reason = "Only installation is shared with the platform tests"
)]
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

const EXEC: &str = "execution-commands";
const BANK: &str = "observations";

fn command(key: &str, operation: &str, input: Value) -> Value {
    json!({"commandKey":key,"command":{"operation":operation,"input":input}})
}

fn lease(key: &str) -> Value {
    command(
        key,
        "leaseHostTasks",
        json!({"kinds":["dispatch_payment","fiscalize"],"max":10,"lease_ttl_sec":300}),
    )
}

struct Capture {
    seller: &'static str,
    money: Value,
    first: (&'static str, Value),
    late: (&'static str, Value),
}

fn status(provider: Option<&str>) -> Value {
    json!({"query":"paymentStatus","selector":{"paymentRef":"capture-1","sourceAuthority":provider}})
}

async fn lose_response(host: &Host, minor: &str, worker_first: bool) -> Result<Capture> {
    host.register().await?;
    // The other seller may already have the exact same provider and reference.
    host.post("queries", status(Some("psp")), 404).await?;
    let money = json!({"minor":minor,"currency":"RUB"});
    let request =
        json!({"provider":"psp","execution_id":"exec-1","action":"capture","money":money});
    let queued = host
        .post(
            EXEC,
            command("dispatch", "dispatchPayment", request.clone()),
            200,
        )
        .await?;
    let leased = host.post(EXEC, lease("claim"), 200).await?;
    let task = &leased["tasks"][0];
    assert_eq!(task["task_id"], queued["task_id"]);
    assert_eq!(task["payload"], request);

    let (worker_key, bank_key) = if worker_first {
        ("confirm", "corroborate")
    } else {
        ("corroborate", "confirm")
    };
    let mut result = request;
    result["outcome"] = "confirmed".into();
    result["external_payment_ref"] = "capture-1".into();
    let worker = (
        EXEC,
        command(
            worker_key,
            "completeHostTask",
            json!({"task_id":task["task_id"],"lease_token":task["lease_token"],"result":result}),
        ),
    );
    let bank = (
        BANK,
        json!({"commandKey":bank_key,"provider":"psp","external_payment_ref":"capture-1",
        "observation_ref":"statement-1","action":"capture","outcome":"confirmed","money":money}),
    );
    let (first, late) = if worker_first {
        (worker, bank)
    } else {
        (bank, worker)
    };

    // Wait for successful headers (commit), discard the response body and all
    // response identifiers. Recovery has only the original command and key.
    let response = host.signed(first.0, &first.1, false)?.send().await?;
    assert_eq!(response.status(), 200);
    drop(response);
    Ok(Capture {
        seller: host.seller,
        money,
        first,
        late,
    })
}

async fn recover(host: &mut Host, capture: Capture) -> Result<Value> {
    host.seller = capture.seller;
    let (route, original) = capture.first;
    let lookup = json!({"query":"findCommandReceipt","commandKey":"confirm"});
    let found = host
        .post("receipts/find-command", lookup.clone(), 200)
        .await?;
    let receipt = &found["receipt"];
    assert_eq!(found["seller_ref"], capture.seller);
    assert_eq!(receipt["seller_ref"], capture.seller);
    assert_eq!(receipt["commandKey"], "confirm");
    assert_eq!(
        receipt["commandClass"],
        if route == EXEC {
            "completeHostTask"
        } else {
            "receiveObservation"
        }
    );
    assert_eq!(receipt["journal_seq"], "4");
    let accepted = &receipt["result"];
    assert_eq!(accepted["seller_ref"], capture.seller);
    assert_eq!(accepted["corroborated"], false);
    assert_eq!(accepted["payment_journal_seq"], "4");
    assert!(accepted["fiscal_task_id"].is_string());

    let pending = host.post("queries", status(None), 200).await?;
    assert_eq!(pending["seller_ref"], capture.seller);
    assert_eq!(pending["sourceAuthority"], "psp");
    assert_eq!(pending["corroborated"], false);
    assert_eq!(pending["payment_journal_seq"], "4");
    // The fiscal task and payment event also advance the journal. Reads must not.
    assert_eq!(pending["journal_seq"], found["journal_seq"]);
    host.post("queries", status(Some("other")), 404).await?;

    // Each retry signs a fresh request while preserving the original business key.
    let (one, two) = tokio::try_join!(
        host.post(route, original.clone(), 200),
        host.post(route, original.clone(), 200)
    )?;
    assert_eq!(one, *accepted);
    assert_eq!(two, *accepted);
    let mut changed = original;
    let payment = if route == EXEC {
        &mut changed["command"]["input"]["result"]
    } else {
        &mut changed
    };
    payment["money"]["minor"] = "1".into();
    assert_eq!(
        host.post(route, changed, 409).await?["code"],
        "command_conflict"
    );
    assert_eq!(
        host.post("receipts/find-command", lookup, 200).await?,
        found
    );

    let (route, late) = capture.late;
    let corroborated = host.post(route, late.clone(), 200).await?;
    assert_eq!(corroborated["seller_ref"], capture.seller);
    assert_eq!(corroborated["corroborated"], true);
    assert_eq!(corroborated["payment_journal_seq"], "4");
    assert!(corroborated.get("fiscal_task_id").is_none());
    assert_eq!(host.post(route, late, 200).await?, corroborated);

    let confirmed = host.post("queries", status(Some("psp")), 200).await?;
    assert_eq!(confirmed["corroborated"], true);
    assert_eq!(confirmed["payment_journal_seq"], "4");
    assert_eq!(confirmed["journal_seq"], corroborated["journal_seq"]);

    let events = host
        .post(
            "events/pull",
            json!({"query":"pullDomainEvents","after_seq":"0","limit":10}),
            200,
        )
        .await?;
    assert_eq!(events["journal_seq"], "1");
    assert_eq!(
        events["events"].as_array().ok_or("missing events")?.len(),
        1
    );
    let event = &events["events"][0];
    assert_eq!(event["seller_ref"], capture.seller);
    assert_eq!(event["type"], "payment.outcome");
    assert_eq!(event["source_seq"], "4");
    assert_eq!(
        event["payload"]["fiscal_task_id"],
        accepted["fiscal_task_id"]
    );

    let leased = host.post(EXEC, lease("fiscal"), 200).await?;
    let work = leased["tasks"].as_array().ok_or("missing work")?;
    assert_eq!(work.len(), 1);
    assert_eq!(work[0]["kind"], "fiscalize");
    assert_eq!(work[0]["task_id"], accepted["fiscal_task_id"]);
    assert_eq!(work[0]["payload"]["money"], capture.money);
    assert_eq!(work[0]["payload"]["payment_journal_seq"], "4");
    let mut other = json!({"commandKey":"second-provider","provider":"other","external_payment_ref":"capture-1",
        "observation_ref":"statement-2","action":"capture","outcome":"confirmed"});
    other["money"] = capture.money;
    host.post(BANK, other, 200).await?;
    assert_eq!(
        host.post("queries", status(None), 409).await?["code"],
        "ambiguous_payment_reference"
    );
    assert_eq!(
        host.post("queries", status(Some("psp")), 200).await?["payment_journal_seq"],
        "4"
    );
    Ok(receipt.clone())
}

#[tokio::test]
async fn lost_capture_response_survives_restart_and_late_corroboration() -> Result {
    let mut host = Host::start("billium", "seller:first").await?;
    let worker_first = lose_response(&host, "1250050", true).await?;
    host.seller = "seller:second";
    let bank_first = lose_response(&host, "7551", false).await?;
    TestPg19::shared()?.restart()?;

    // Reuse the same pools, seller-relative keys and provider references.
    let first = recover(&mut host, worker_first).await?;
    let second = recover(&mut host, bank_first).await?;
    assert_ne!(first["opaqueDigest"], second["opaqueDigest"]);
    assert_ne!(
        first["result"]["fiscal_task_id"],
        second["result"]["fiscal_task_id"]
    );
    Ok(())
}
