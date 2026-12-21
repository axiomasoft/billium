//! Compare historical snapshots on PG19 before rehearsing the dynamic HTTP writer.
#[path = "pg19_multiseller_rls_catalog_gate.rs"]
mod live;
#[path = "../../billium-store-pg/tests/support/lock_wait.rs"]
mod lock_wait;
mod shadow_oracle;

use billium_import::legacy_39cf0ef4::SCHEMA_HASH;
use live::{Host, Result};
use serde_json::{Value, json};
use std::process::Command;

const SCHOOL: &str = "seller:school:1";
const EXEC: &str = "execution-commands";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_and_rehearse() -> Result {
    let mut host = Host::start("rehearsal", SCHOOL).await?;
    host.register().await?;
    shadow_oracle::rehearse(&mut host).await?;
    invoice(&mut host).await?;
    payments(&mut host).await?;
    shadow_oracle::overage::rehearse(&host).await?;
    // Authority rollback always takes a fresh epoch. Prior leases and keys
    // must not regain write access when the previous route resumes.
    let bank = json!({"execution_id":"next","provider":"bank"});
    let write = command("next", "dispatchPayment", bank);
    for epoch in [2, 3] {
        let bump = host.post(live::BUMP, json!({}), 200).await?;
        assert_eq!(bump["authority_epoch"], epoch);
        assert_eq!(
            host.post(EXEC, write.clone(), 409).await?["code"],
            "stale_authority_epoch"
        );
        host.epoch = epoch;
    }
    let next = host.post(EXEC, write, 200).await?;
    let (n, last): (i64, i64) =
        sqlx::query_as("SELECT count(*),max(journal_seq) FROM billium_command_journal")
            .fetch_one(&mut host.owner)
            .await?;
    assert_eq!(n, last);
    assert_eq!(last.to_string(), next["journal_seq"]);
    Ok(())
}

fn command(key: &str, op: &str, input: Value) -> Value {
    json!({"commandKey":key,"command":{"operation":op,"input":input}})
}

async fn invoice(host: &mut Host) -> Result {
    let obl = "obl_01J00000000000000000000001";
    let inv = "inv_01J00000000000000000000001";
    let request = command(
        "order",
        "issueInvoiceForObligation",
        json!({
            "recordObligation":{"billingAccountRef":"a","obligationRef":obl,"customerRef":"buyer",
                "basisRef":"order","componentRef":"seat","termsDigest":format!("sha256:{}","a".repeat(64)),
                "money":{"minor":"60","currency":"RUB"}},
            "createInvoice":{"billingAccountRef":"a","invoiceRef":inv,"customerRef":"buyer",
                "lines":[{"obligationRef":obl,"taxMinor":"0"}]},
            "issueInvoice":{"billingAccountRef":"a","invoiceRef":inv}
        }),
    );
    let mut legacy = request.clone();
    legacy["specHash"] = SCHEMA_HASH.into();
    let route = "receivable-commands";
    assert_eq!(
        host.post(route, legacy, 409).await?["code"],
        "legacy_profile_verify_only"
    );
    // Disconnect after acceptance without consuming the receipt body.
    let first = host.signed(route, &request, false)?.send().await?;
    drop(first.error_for_status()?);
    let lookup = json!({"query":"findCommandReceipt","commandKey":"order"});
    let found = host.post("receipts/find-command", lookup, 200).await?;
    let replay = host.post(route, request, 200).await?;
    assert_eq!(found["receipt"]["result"], replay);
    assert_eq!(replay["receipt"]["invoiceNo"], "1");
    assert_eq!(found["receipt"]["hashProfile"], "2027-01");
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_seller_obligations),
        (SELECT count(*) FROM billium_seller_invoices),(SELECT count(*) FROM billium_host_tasks)",
    )
    .fetch_one(&mut host.owner)
    .await?;
    assert_eq!(counts, (1, 1, 1));
    Ok(())
}

fn worker(host: &Host, key: &str, mode: &str) -> Result<Value> {
    let script = r#"
require '../../bridges/billium-laravel/vendor/autoload.php';
$transport = new Billium\Laravel\Wire\SignedTransport(new Illuminate\Http\Client\Factory,
    $argv[1],'host',str_repeat('0b',32),'server',$argv[2],
    ['tenant'=>'tenant','installation_ref'=>'inst','environment'=>'test']);
$client = new Billium\Laravel\ExecutionTaskClient($transport);
$lease = $client->leaseHostTasks($argv[3],['dispatch_payment'],1,30,1,$argv[4]);
$task = $lease['tasks'][0];
if ($argv[5]==='complete') {
    $task['receipt']=$client->completeHostTask($argv[3],$task['task_id'],$task['lease_token'],
        $task['payload'],1,'complete-'.$task['idempotency_key']);
}
echo json_encode($task,JSON_THROW_ON_ERROR);
if ($argv[5]==='crash') exit(73);
"#;
    let server = ed25519_dalek::SigningKey::from_bytes(&[23; 32]);
    let public = hex::encode(server.verifying_key().as_bytes());
    let args = ["-r", script, &host.origin, &public, host.seller, key, mode];
    let output = Command::new("php").args(args).output()?;
    assert_eq!(
        output.status.code(),
        Some(if mode == "crash" { 73 } else { 0 }),
        "{output:?}"
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn complete_worker_task(host: &Host, task: &Value) -> Result<Value> {
    let script = r#"
require '../../bridges/billium-laravel/vendor/autoload.php';
$transport = new Billium\Laravel\Wire\SignedTransport(new Illuminate\Http\Client\Factory,
    $argv[1],'host',str_repeat('0b',32),'server',$argv[2],
    ['tenant'=>'tenant','installation_ref'=>'inst','environment'=>'test']);
$client = new Billium\Laravel\ExecutionTaskClient($transport);
$task = json_decode($argv[4], true, 512, JSON_THROW_ON_ERROR);
$receipt = $client->completeHostTask($argv[3],$task['task_id'],$task['lease_token'],
    $task['payload'],1,'complete-'.$task['idempotency_key']);
echo json_encode($receipt,JSON_THROW_ON_ERROR);
"#;
    let server = ed25519_dalek::SigningKey::from_bytes(&[23; 32]);
    let public = hex::encode(server.verifying_key().as_bytes());
    let encoded = serde_json::to_string(task)?;
    let args = ["-r", script, &host.origin, &public, host.seller, &encoded];
    let output = Command::new("php").args(args).output()?;
    assert!(output.status.success(), "{output:?}");
    Ok(serde_json::from_slice(&output.stdout)?)
}

async fn expired_heartbeat(host: &mut Host, task: &Value) -> Result {
    use sqlx::{Connection, PgConnection};
    let task_id = task["task_id"].as_str().ok_or("task id")?;
    let heartbeat = command(
        "expired-heartbeat",
        "heartbeatHostTask",
        json!({"task_id":task_id,"lease_token":task["lease_token"]}),
    );
    let db = billium_testkit::TestPg19::shared()?.admin_url();
    let mut observer = PgConnection::connect(&db).await?;
    let mut owner = PgConnection::connect(&db).await?;
    sqlx::query("UPDATE billium_host_tasks SET lease_expires_at=clock_timestamp()+interval '500 milliseconds'
                 WHERE task_id=$1 AND state='leased'")
        .bind(task_id).execute(&mut host.owner).await?;
    let mut blocker = owner.begin().await?;
    sqlx::query("SELECT FROM rehearsal.billium_host_tasks WHERE task_id=$1 FOR UPDATE")
        .bind(task_id)
        .fetch_one(&mut *blocker)
        .await?;
    let release = async {
        lock_wait::blocked_writer(&mut observer).await?;
        sqlx::query("SELECT pg_sleep_until(lease_expires_at) FROM rehearsal.billium_host_tasks WHERE task_id=$1")
            .bind(task_id).execute(&mut *blocker).await?;
        blocker.commit().await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (reply, released) = tokio::join!(host.post(EXEC, heartbeat, 409), release);
    released?;
    assert_eq!(reply?["code"], "command_conflict");
    Ok(())
}

async fn payments(host: &mut Host) -> Result {
    use billium_core::{Money, MoneyAllocation, ProblemCode};
    use billium_execution::reserve_capacity;
    let rub = "RUB".parse()?;
    let shares = MoneyAllocation::allocate_indexed(Money::new(100, rub), &[60, 40])?;
    for (action, amount) in [("capture", 60), ("refund", 15)] {
        let fact = json!({"provider":"psp","execution_id":action,"external_payment_ref":action,
            "action":action,"outcome":"confirmed","money":{"minor":amount.to_string(),"currency":"RUB"}});
        let dispatch = command(action, "dispatchPayment", fact.clone());
        let queued = host.post(EXEC, dispatch, 200).await?;
        let finish_with = |key: &str, task: &Value| {
            command(
                key,
                "completeHostTask",
                json!({"task_id":task["task_id"],"lease_token":task["lease_token"],"result":fact}),
            )
        };
        let (task, worker_receipt) = if action == "capture" {
            let lost = worker(host, "crash", "crash")?;
            expired_heartbeat(host, &lost).await?;
            // Reacquire lease without completing yet so stale-token rejection hits lease CAS directly.
            let retry = worker(host, "restart", "lease-only")?;
            assert_eq!(lost["task_id"], retry["task_id"]);
            assert_ne!(lost["lease_token"], retry["lease_token"]);
            let stale = host
                .post(EXEC, finish_with("stale-capture-lease", &lost), 409)
                .await?;
            assert_eq!(stale["code"], "command_conflict");
            let state: String =
                sqlx::query_scalar("SELECT state FROM billium_host_tasks WHERE task_id = $1")
                    .bind(retry["task_id"].as_str().ok_or("task_id")?)
                    .fetch_one(&mut host.owner)
                    .await?;
            assert_eq!(state, "leased");
            let receipt = complete_worker_task(host, &retry)?;
            (retry, receipt)
        } else {
            let mut completed = worker(host, "refund-lease", "complete")?;
            let receipt = completed["receipt"].take();
            (completed, receipt)
        };
        assert_eq!(task["task_id"], queued["task_id"]);
        let payment = host
            .post(EXEC, finish_with(&format!("complete-{action}"), &task), 200)
            .await?;
        assert_eq!(payment, worker_receipt);
        assert_eq!(payment["corroborated"], false);
        if action == "capture" {
            let bank = json!({"commandKey":"bank","provider":"psp","external_payment_ref":action,"observation_ref":"statement"});
            let corroboration = host.post("observations", bank.clone(), 200).await?;
            assert_eq!(corroboration["corroborated"], true);
            assert_eq!(corroboration["payment_journal_seq"], payment["journal_seq"]);
            assert_eq!(corroboration, host.post("observations", bank, 200).await?);
        }
    }
    let pull = json!({"query":"pullDomainEvents","after_seq":"0","limit":10});
    let events = host.post("events/pull", pull, 200).await?;
    let list = events["events"].as_array().ok_or("events")?;
    // 1 legacy allocation.applied + 1 invoice.issued + 2 payment.outcome (corroboration adds 0).
    assert_eq!(list.len(), 4);
    for (after, limit, end) in [(0, 1, 1), (1, 2, 3), (2, 5, 4), (3, 1, 4), (4, 1, 4)] {
        let query = json!({"query":"pullDomainEvents","after_seq":after.to_string(),"limit":limit});
        let page = host.post("events/pull", query, 200).await?;
        assert_eq!(page["journal_seq"], "4");
        assert_eq!(page["events"], json!(&list[after..end]));
    }
    assert_eq!(list[0]["type"], "allocation.applied");
    assert_eq!(
        list[0]["payload"]["references"]["profile"],
        billium_import::legacy_39cf0ef4::PROFILE
    );
    let (facts,confirmed,refund):(i64,i64,i64)=sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE corroborated_at IS NOT NULL AND observation_ref='statement'),
        (SELECT sum((result_json#>>'{money,minor}')::bigint)::bigint FROM billium_host_tasks WHERE state='completed' AND result_json->>'action'='refund')
        FROM billium_payment_external_facts").fetch_one(&mut host.owner).await?;
    assert_eq!((facts, confirmed, refund), (2, 1, 15));
    let balance = reserve_capacity(shares[0], Money::new(refund, rub))?;
    assert_eq!((balance, shares[1].minor), (45, 40));
    assert_eq!(
        reserve_capacity(Money::new(balance, rub), Money::new(46, rub)),
        Err(ProblemCode::AuthorizationCapacityExceeded)
    );
    Ok(())
}
