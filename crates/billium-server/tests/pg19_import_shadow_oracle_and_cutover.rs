//! Compare historical snapshots on PG19 before rehearsing the dynamic HTTP writer.
#[path = "pg19_multiseller_rls_catalog_gate.rs"]
mod live;

use billium_api::LedgerHost;
use billium_core::scan_json_strict;
use billium_import::edufy_39cf0ef4::{
    AcceptanceToken, PROFILE, ReceiptSource, SCHEMA_HASH, Scope, synthesize,
};
use billium_ports::CommandBus;
use billium_store_pg::multiseller::Store;
use billium_testkit::TestPg19;
use live::{Host, Result};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection, SqlSafeStr};
use std::{collections::BTreeMap, process::Command};

const SCHOOL: &str = "seller:school:1";
const SOURCE: &str = "39cf0ef4ef564e80561c64ed8672a4d4ce89efd5";
const ORACLE: &str = "a3910f4407d253e0277cb75ee8fb3abe20a08654";

// Run the actual anonymous Laravel migrations with their transaction boundaries.
// Only the four pending migrations run against the shadow copy.
const MIGRATE: &str = r#"
use Illuminate\Container\Container;
use Illuminate\Database\Capsule\Manager;
use Illuminate\Database\DatabaseManager;
use Illuminate\Support\Facades\Facade;
use Billium\Platform\Internal\Installation\RuntimeGrants;
use Billium\Ledger\Internal\Repositories\LedgerPrivileges;
require $argv[1].'/vendor/autoload.php';
require 'packages/core/src/Database/BilliumSchema.php';
$app = new Container;
Container::setInstance($app);
Facade::setFacadeApplication($app);
$config = new Illuminate\Config\Repository(['billium'=>['schema'=>$argv[2]]]);
$app->instance('config', $config);
$app->instance(Illuminate\Contracts\Config\Repository::class, $config);
$c = new Manager($app);
$url = parse_url($argv[3]);
$conn = ['driver'=>'pgsql','host'=>$url['host'],'port'=>$url['port'],'database'=>'postgres','password'=>$url['pass']];
$c->addConnection($conn+['username'=>'postgres']);
$c->addConnection($conn+['username'=>'billium_app'],'runtime');
$db = $c->getDatabaseManager();
$app->instance('db',$db);
$app->instance(DatabaseManager::class,$db);
$app->instance(RuntimeGrants::class,new RuntimeGrants('runtime'));
$app->instance(LedgerPrivileges::class,new LedgerPrivileges('runtime'));
$files = glob('packages/core/database/migrations/*/*.php');
usort($files,fn($a,$b)=>basename($a)<=>basename($b));
foreach ($files as $file) {
    if ($argv[4]==='upgrade' && !preg_match('/_(10000[567]|600006)_/', $file)) continue;
    $migration = require $file;
    if ($migration->withinTransaction) $db->transaction(fn()=>$migration->up());
    else $migration->up();
}
"#;

fn migrate(schema: &str, rev: &str) -> Result {
    let donor = std::env::var("BILLIUM_PHP_ROOT")
        .unwrap_or_else(|_| "/home/vostrikov/projects/packages/billium".into());
    let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let archive = dir.path().join("migrations.tar");
    let files = [
        "packages/core/database/migrations",
        "packages/core/resources/modules.json",
        "packages/core/src/Database/BilliumSchema.php",
    ];
    let mut git = Command::new("git");
    git.args(["-C", &donor, "archive", "-o"])
        .arg(&archive)
        .arg(rev)
        .args(files);
    let mut tar = Command::new("tar");
    tar.current_dir(&dir).args(["xf", "migrations.tar"]);
    let mut php = Command::new("php");
    let mode = if rev == SOURCE { "base" } else { "upgrade" };
    let url = TestPg19::shared()?.admin_url();
    php.current_dir(&dir)
        .args(["-r", MIGRATE, &donor, schema, &url, mode]);
    for mut cmd in [git, tar, php] {
        assert!(
            cmd.status()?.success(),
            "migration failed for {schema} at {rev}"
        );
    }
    Ok(())
}

type Manifest = BTreeMap<String, (i64, String)>;
async fn manifest(db: &mut PgConnection, schema: &str, count: usize) -> Result<Manifest> {
    let tables:Vec<(String,String)>=sqlx::query_as(
        "SELECT relname::text,format('%I.%I',nspname,relname) FROM pg_class
         JOIN pg_namespace ON relnamespace=pg_namespace.oid WHERE nspname=$1 AND relkind IN ('r','p')")
        .bind(schema).fetch_all(&mut *db).await?;
    assert_eq!(tables.len(), count, "{schema}");
    let mut result = BTreeMap::new();
    for (name, quoted) in tables {
        // Both identifiers are quoted by PostgreSQL's %I above.
        let query=AssertSqlSafe(format!("SELECT count(*),coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)),'[]')::text FROM {quoted} t")).into_sql_str();
        let (n, rows): (i64, String) = sqlx::query_as(query).fetch_one(&mut *db).await?;
        result.insert(
            name,
            (n, scan_json_strict(rows.as_bytes())?.envelope_digest("")?),
        );
    }
    Ok(result)
}

async fn shadow(host: &mut Host) -> Result {
    for schema in ["direct", "shadow"] {
        migrate(schema, SOURCE)?;
    }
    sqlx::raw_sql("INSERT INTO direct.billium_idempotency_receipt
       (environment,seller_ref,command_kind,command_key,digest,outcome,result,financial_scope,created_at,completed_at)
       SELECT 'test','seller:school:1','invoice.issue', 'key-'||n,'sha256:'||repeat('a',64),'accepted',
       jsonb_build_object('class','invoice','body',jsonb_build_object('receiptRef','saved-'||n)),
       '{\"installationRef\":\"inst\",\"sellerRef\":\"seller:school:1\",\"environment\":\"test\",\"intentOwnerNamespace\":null,\"sourceAuthority\":null}',
       '2026-12-01T00:00:00Z','2026-12-01T00:00:01Z' FROM generate_series(1,3) n;
       TRUNCATE shadow.billium_outbox_watermark;
       INSERT INTO shadow.billium_outbox_watermark SELECT * FROM direct.billium_outbox_watermark;
       INSERT INTO shadow.billium_idempotency_receipt OVERRIDING SYSTEM VALUE SELECT * FROM direct.billium_idempotency_receipt;")
        .execute(&mut host.owner).await?;
    let source = manifest(&mut host.owner, "direct", 152).await?;
    for (name, row) in manifest(&mut host.owner, "shadow", 152).await? {
        assert_eq!(source.get(&name), Some(&row), "{name}");
    }
    migrate("shadow", ORACLE)?;
    direct(host).await?;
    let actual = manifest(&mut host.owner, "direct", 153).await?;
    let expected = manifest(&mut host.owner, "shadow", 153).await?;
    assert_eq!(expected["billium_opaque_receipt_lookup"].0, 3);
    for (name, entry) in expected {
        assert_eq!(actual.get(&name), Some(&entry), "{name}");
    }
    println!("39cf0ef4 → a3910f44: 152 → 153 tables, counts and JCS SHA-256 identical");
    Ok(())
}

async fn direct(host: &mut Host) -> Result {
    let scope = Scope {
        tenant_id: "tenant".into(),
        installation_ref: "inst".into(),
        environment: "test".into(),
        seller_ref: SCHOOL.into(),
    };
    let saved = [
        ("key-1", "saved-1"),
        ("key-2", "saved-2"),
        ("key-3", "saved-3"),
    ];
    let tokens = saved.map(|(command_key, token)| AcceptanceToken {
        scope: &scope,
        token: token.as_bytes(),
        command_key,
    });
    let records:Vec<(i64,String,String,String)>=sqlx::query_as("SELECT id,command_key,result->>'class',result#>>'{body,receiptRef}'
        FROM direct.billium_idempotency_receipt WHERE outcome='accepted' AND financial_scope->>'installationRef'=$1
        AND environment=$2 AND seller_ref=$3").bind(&scope.installation_ref).bind(&scope.environment)
        .bind(SCHOOL).fetch_all(&mut host.owner).await?;
    let rows = synthesize(
        &scope,
        "snapshot",
        records
            .into_iter()
            .map(|(id, command_key, command_class, token)| ReceiptSource {
                scope: scope.clone(),
                token: token.into_bytes(),
                command_class,
                command_key,
                causation_ref: None,
                target_table: "billium_idempotency_receipt".into(),
                target_pk: id.to_string(),
                kid: "legacy".into(),
                journal_seq: id,
            }),
        &tokens,
    )?;
    assert_eq!(rows.len(), tokens.len());
    let session = host.admit().await?;
    let index = LedgerHost::legacy_receipt_index(Store::new(host.app.clone()));
    let mut tx = host.owner.begin().await?;
    sqlx::query(
        "CREATE TABLE direct.billium_opaque_receipt_lookup(
        receipt_id bigint PRIMARY KEY REFERENCES direct.billium_idempotency_receipt(id),
        installation_ref text NOT NULL,seller_ref text NOT NULL,environment text NOT NULL,
        receipt_class text NOT NULL,receipt_ref text NOT NULL)",
    )
    .execute(&mut *tx)
    .await?;
    for row in &rows {
        assert_eq!(row.profile(), (PROFILE, SCHEMA_HASH));
        sqlx::query("INSERT INTO billium_opaque_receipt_lookup SELECT r.* FROM
           jsonb_populate_record(null::billium_opaque_receipt_lookup,$1::jsonb||jsonb_build_object('created_at',now())) r")
            .bind(json!(row).to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO direct.billium_opaque_receipt_lookup
            SELECT target_pk::bigint,r.installation_ref,r.seller_ref,r.environment,command_class,result#>>'{body,receiptRef}'
            FROM billium_opaque_receipt_lookup r JOIN direct.billium_idempotency_receipt d ON d.id=target_pk::bigint
            WHERE opaque_digest=$1 AND opaque_digest='sha256:'||encode(sha256(convert_to(result#>>'{body,receiptRef}','UTF8')),'hex')").bind(row.opaque_digest()).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    for row in rows {
        let digest = row.opaque_digest().to_owned();
        let expected = row.source().command_key.clone();
        index
            .dispatch(&session, &digest, row)
            .await
            .map_err(|e| format!("{e:?}"))?;
        let verify = json!({"query":"verifyLegacyReceipt","opaqueDigest":digest});
        let reply = host.post("receipts/find-command", verify, 200).await?;
        assert_eq!(reply["receipt"]["command_key"], expected);
        assert_eq!(reply["receipt"]["schema_hash"], SCHEMA_HASH);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_and_rehearse() -> Result {
    let mut host = Host::start("rehearsal", SCHOOL).await?;
    host.register().await?;
    shadow(&mut host).await?;
    invoice(&mut host).await?;
    payments(&mut host).await?;
    overage(&host).await?;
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

const EXEC: &str = "execution-commands";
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

fn worker(host: &Host, key: &str) -> Result<Value> {
    let script = r#"
require '../../bridges/billium-laravel/vendor/autoload.php';
$transport = new Billium\Laravel\Wire\SignedTransport(new Illuminate\Http\Client\Factory,
    $argv[1],'host',str_repeat('0b',32),'server',$argv[2],
    ['tenant'=>'tenant','installation_ref'=>'inst','environment'=>'test']);
$client = new Billium\Laravel\ExecutionTaskClient($transport);
$lease = $client->leaseHostTasks($argv[3],['dispatch_payment'],1,30,1,$argv[4]);
$task = $lease['tasks'][0];
if ($argv[4]!=='crash') {
    $task['receipt']=$client->completeHostTask($argv[3],$task['task_id'],$task['lease_token'],
        $task['payload'],1,'complete-'.$task['idempotency_key']);
}
echo json_encode($task,JSON_THROW_ON_ERROR);
if ($argv[4]==='crash') exit(73);
"#;
    let server = ed25519_dalek::SigningKey::from_bytes(&[23; 32]);
    let public = hex::encode(server.verifying_key().as_bytes());
    let args = ["-r", script, &host.origin, &public, host.seller, key];
    let output = Command::new("php").args(args).output()?;
    assert_eq!(
        output.status.code(),
        Some(if key == "crash" { 73 } else { 0 }),
        "{output:?}"
    );
    Ok(serde_json::from_slice(&output.stdout)?)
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
        let finish = |task: &Value| {
            command(
                &format!("complete-{action}"),
                "completeHostTask",
                json!({"task_id":task["task_id"],"lease_token":task["lease_token"],"result":fact}),
            )
        };
        let task = if action == "capture" {
            let lost = worker(host, "crash")?;
            sqlx::query("UPDATE billium_host_tasks SET lease_expires_at=now()-interval '1 second' WHERE state='leased'")
                .execute(&mut host.owner).await?;
            let retry = worker(host, "restart")?;
            assert_eq!(lost["task_id"], retry["task_id"]);
            assert_ne!(lost["lease_token"], retry["lease_token"]);
            host.post(EXEC, finish(&lost), 409).await?;
            retry
        } else {
            worker(host, "refund-lease")?
        };
        assert_eq!(task["task_id"], queued["task_id"]);
        let payment = host.post(EXEC, finish(&task), 200).await?;
        assert_eq!(payment, task["receipt"]);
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
    assert_eq!(events["events"].as_array().ok_or("events")?.len(), 3);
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

async fn overage(host: &Host) -> Result {
    let root = std::env::var("EDUFY_MASTER_PLAN")
        .unwrap_or_else(|_| "/home/vostrikov/projects/edufy/plans/MASTER-PLAN".into());
    let file =
        format!("{root}/examples/golden-vectors/billium-overage-and-leaf-ledger.vectors.json");
    let vector: Value = scan_json_strict(&std::fs::read(file)?)?.decode()?;
    let ledger = &vector["leaf_cost_ledger_aggregation"];
    let mut leaves = BTreeMap::new();
    let mut duplicates = 0;
    for event in ledger["events_in_arrival_order"]
        .as_array()
        .ok_or("leaf events")?
    {
        let provider = event["provider"].as_str().ok_or("leaf identity")?;
        let id = event["provider_leaf_id"].as_str().ok_or("leaf identity")?;
        if let Some(old) = event["supersedes"].as_str() {
            assert_eq!(leaves.remove(&(provider, old)), Some(None));
        }
        if let Some(old) = event["adjusts"].as_str() {
            assert!(leaves.contains_key(&(provider, old)));
        }
        let cost = event["cost_minor"].as_i64();
        if let Some(prev) = leaves.insert((provider, id), cost) {
            assert_eq!(prev, cost);
            duplicates += 1;
        }
        if cost.is_none() {
            assert_eq!(leaves.values().flatten().sum::<i64>(), 7);
        }
    }
    let final_state = &ledger["expected_final"];
    assert_eq!(final_state["deduplicated_duplicates"], duplicates);
    assert_eq!(leaves.values().copied().sum::<Option<i64>>(), Some(9));
    let orphan = &vector["out_of_order_adjustment_hold"]["events"][0];
    let orphan_pending = !leaves.contains_key(&(
        orphan["provider"].as_str().ok_or("orphan provider")?,
        orphan["adjusts"].as_str().ok_or("orphan adjusts")?,
    ));
    assert_eq!(
        vector["out_of_order_adjustment_hold"]["expected"]["orphan_pending"],
        orphan_pending
    );
    let tariff = &vector["tariffler_overage_single_freeze_rounding"];
    let window = json!({"metricRef":"ai_credits_overage","metricVersion":"v1","windowRef":"w"});
    let mut metric = window.clone();
    metric["unit"] = "credit".into();
    metric["tariff"] = json!({"rounding_mode":tariff["rounding_mode"]});
    for field in [
        "credit_scale",
        "price_block_size_credits",
        "price_per_block_minor_rub",
    ] {
        metric["tariff"][field] = tariff[field].to_string().into();
    }
    let route = "usage-commands";
    host.post(route, command("metric", "registerMetric", metric), 200)
        .await?;
    let mut fact = json!({"schema":"usage.fact.v2","sellerRef":SCHOOL,"source":"meter","factId":"credits","unit":"credit",
        "metricRef":"ai_credits_overage","metricVersion":"v1","windowRef":"w","revision":1,
        "value":{"kind":"decimal","quantity":tariff["credits_decimal"]}});
    for (op, expected) in [
        ("ingestUsageFacts", "expected_money_minor_rub"),
        ("correctUsageFact", "expected_replacement_money_minor_rub"),
    ] {
        fact["digest"] = scan_json_strict(&serde_json::to_vec(&fact)?)?
            .envelope_digest("digest")?
            .into();
        let batch = if op == "ingestUsageFacts" {
            json!([fact])
        } else {
            fact.clone()
        };
        host.post(route, command(op, op, batch), 200).await?;
        let step = |name: &str| command(&format!("{name}-{op}"), name, window.clone());
        host.post(route, step("closeUsageWindow"), 200).await?;
        let freeze = step("freezeWindowAggregate");
        let result = host.post(route, freeze.clone(), 200).await?;
        assert_eq!(result, host.post(route, freeze, 200).await?);
        assert_eq!(
            result["receipt"]["aggregate"]["money"],
            json!({"minor":tariff[expected].to_string(),"currency":"RUB"})
        );
        fact["correction"] = json!({"correctionRef":"replace","supersedesRevision":1,"originalFactDigest":fact["digest"]});
        fact["revision"] = 2.into();
        fact["value"]["quantity"] = "1.0000".into();
    }
    Ok(())
}
