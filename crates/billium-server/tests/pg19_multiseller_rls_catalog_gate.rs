//! Live catalog and seller-policy probes. Also shared by the import rehearsal.
use billium_api::LedgerHost;
use billium_core::scan_json_strict;
use billium_ports::SemanticQuery;
use billium_store_pg::{
    CapabilityFlags, CheckServerAdmission, TenantScope,
    multiseller::{Registry, Store},
};
use billium_testkit::TestPg19;
use billium_wire::{Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, sign_json, verify_json};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use sqlx::{
    Connection, PgConnection, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{collections::HashMap, error::Error};
use tokio::sync::OnceCell;
#[path = "../../billium-store-pg/tests/support/active_session.rs"]
mod active_session;
#[expect(
    dead_code,
    reason = "only the shared financial context is needed for writer admission"
)]
#[path = "../../billium-store-pg/tests/support/receivables.rs"]
mod receivables;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;
static PLATFORM: OnceCell<support::Fixture> = OnceCell::const_new();

pub(crate) type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;
const SELLERS: [&str; 3] = ["seller:school:1", "seller:school:2", "seller:ministry:1"];
const REGISTER: &str = "/billium/v1/admin/sellers/register";
pub(crate) const BUMP: &str = "/billium/v1/admin/sellers/bump-epoch";

pub(crate) struct Host {
    pub(crate) owner: PgConnection,
    pub(crate) app: PgPool,
    registry: Registry,
    pub(crate) origin: String,
    pub(crate) epoch: i64,
    pub(crate) seller: &'static str,
}

fn verifier(kid: &str, seed: u8) -> Ed25519Verifier {
    Ed25519Verifier::new(HashMap::from([(
        kid.to_owned(),
        SigningKey::from_bytes(&[seed; 32]).verifying_key(),
    )]))
}

impl Host {
    pub(crate) async fn admit(&self) -> Result<billium_store_pg::multiseller::AdoptedSession> {
        let scope = billium_store_pg::MultiSellerScope {
            tenant_id: "tenant".into(),
            installation_ref: "inst".into(),
            environment: "test".into(),
            seller_ref: self.seller.into(),
        };
        self.registry
            .reserve_nonce(
                "host",
                &format!("{:016x}", getrandom::u64()?),
                jiff::Timestamp::now().as_second(),
            )
            .await
            .map_err(|e| format!("{e:?}"))?
            .admit(scope, self.epoch, CapabilityFlags::default())
            .await
            .map_err(|e| format!("{e:?}").into())
    }

    pub(crate) async fn start(schema: &'static str, seller: &'static str) -> Result<Self> {
        // TestPg19::shared owns the one OnceLock and Docker stdin guard per binary.
        let pg = TestPg19::shared()?;
        let options: PgConnectOptions = pg.admin_url().parse()?;
        PLATFORM
            .get_or_try_init(|| async {
                let fixture = support::Fixture::install(pg).await?;
                let mut db = PgConnection::connect_with(&options).await?;
                sqlx::raw_sql(
                    "CREATE ROLE billium_cutover LOGIN PASSWORD 'fixture' NOSUPERUSER NOBYPASSRLS;
                CREATE ROLE billium_relay LOGIN PASSWORD 'fixture' NOSUPERUSER NOBYPASSRLS;
                CREATE ROLE billium_migrator;
                CREATE SCHEMA billium AUTHORIZATION billium_migrator;
                CREATE SCHEMA rehearsal AUTHORIZATION billium_migrator;
                GRANT USAGE ON SCHEMA billium, rehearsal TO billium_app, billium_relay;",
                )
                .execute(&mut db)
                .await?;
                Ok::<_, Box<dyn Error>>(fixture)
            })
            .await?;
        // The dynamic and platform projections have different receipt keys. Never
        // let CREATE IF NOT EXISTS silently reuse the platform lookup table.
        let options = options.options([("search_path", schema)]);
        let mut owner = PgConnection::connect_with(&options).await?;
        sqlx::raw_sql("SET ROLE billium_migrator;")
            .execute(&mut owner)
            .await?;
        let ddl = include_str!(
            "../../billium-store-pg/migrations/20261214_multiseller_rls_host_tasks.sql"
        );
        sqlx::raw_sql(ddl).execute(&mut owner).await?;
        sqlx::raw_sql(ddl).execute(&mut owner).await?;
        sqlx::query("RESET ROLE").execute(&mut owner).await?;
        let pool = |role: &str| {
            PgPoolOptions::new()
                .max_connections(1)
                .connect_with(options.clone().username(role).password("fixture"))
        };
        let app = pool("billium_app").await?;
        let registry = Registry::new(pool("billium_relay").await?);
        let flags = CapabilityFlags {
            incoming_observations: true,
            outgoing_payments: true,
            execution: true,
            receivables: true,
            documents: true,
            usage: true,
            ..Default::default()
        };
        let router = LedgerHost::dynamic_router(
            ("tenant".into(), "inst".into(), "test".into()),
            (verifier("host", 11), verifier("admin", 19)),
            Ed25519Signer::new("server".into(), SigningKey::from_bytes(&[23; 32])),
            registry.clone(),
            Store::new(app.clone()),
            flags,
            100,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, router).await });
        Ok(Self {
            owner,
            app,
            registry,
            origin,
            epoch: 1,
            seller,
        })
    }

    pub(crate) async fn post(&self, route: &str, body: Value, status: u16) -> Result<Value> {
        let admin = route.starts_with("/billium/v1/admin/");
        self.request(route, body, status, admin, None).await
    }

    async fn request(
        &self,
        route: &str,
        body: Value,
        status: u16,
        admin: bool,
        header: Option<&str>,
    ) -> Result<Value> {
        let mut req = self.signed(route, &body, admin)?;
        if let Some(other) = header {
            req = req.header("X-Billium-Seller-Ref", other);
        }
        let reply = req.send().await?;
        let actual = reply.status().as_u16();
        let sig = reply.headers()[WIRE_SIGNATURE_HEADER].to_str()?.to_owned();
        let (_, verified) = verify_json(&verifier("server", 23), &sig, &reply.bytes().await?)?;
        let value = verified.decode::<Value>()?;
        assert_eq!(actual, status, "{route}: {value}");
        Ok(value)
    }

    pub(crate) fn signed(
        &self,
        route: &str,
        body: &Value,
        admin: bool,
    ) -> Result<reqwest::RequestBuilder> {
        let path = if route.starts_with('/') {
            route.to_owned()
        } else {
            format!(
                "/billium/v1/sellers/{}/{route}",
                self.seller.replace(':', "%3A")
            )
        };
        let (kid, seed) = if admin { ("admin", 19) } else { ("host", 11) };
        let signer = Ed25519Signer::new(kid.into(), SigningKey::from_bytes(&[seed; 32]));
        let doc = scan_json_strict(&serde_json::to_vec(body)?)?;
        let envelope = json!({"schema":"billium.request.envelope.v2","kid":kid,
            "ts":jiff::Timestamp::now().as_second(),"nonce":format!("{:016x}",getrandom::u64()?),
            "method":"POST","path":path,"tenant":"tenant","installation":"inst","environment":"test",
            "seller_ref":self.seller,"authority_epoch":self.epoch,"command_key":body["commandKey"],
            "body_sha256":doc.envelope_digest("")?});
        let raw = scan_json_strict(&serde_json::to_vec(&envelope)?)?.canonical_bytes()?;
        Ok(reqwest::Client::new()
            .post(format!("{}{path}", self.origin))
            .header("Content-Type", "application/json")
            .header(WIRE_SIGNATURE_HEADER, sign_json(&signer, &raw)?)
            .header("X-Billium-Envelope", raw)
            .body(doc.canonical_bytes()?))
    }

    pub(crate) async fn register(&self) -> Result {
        let grants = json!({"enabledModules":["ledger","platform","receivables","execution",
            "outgoing_payments","incoming_observations","usage","documents"]});
        let result = self.post(REGISTER, grants, 200).await?;
        assert_eq!(result["journal_seq"], "1");
        Ok(())
    }
}

async fn catalog(db: &mut PgConnection) -> Result {
    let (version, safe): (i32, bool) = sqlx::query_as(
        "SELECT current_setting('server_version_num')::int/10000,
         NOT rolbypassrls AND NOT rolsuper FROM pg_roles WHERE rolname='billium_app'",
    )
    .fetch_one(&mut *db)
    .await?;
    assert_eq!((version, safe), (19, true));
    let mode: String = sqlx::query_scalar(
        "SELECT mode FROM billium_hash_profiles WHERE profile_id=$1 AND schema_hash=$2",
    )
    .bind(billium_import::edufy_39cf0ef4::PROFILE)
    .bind(billium_import::edufy_39cf0ef4::SCHEMA_HASH)
    .fetch_one(&mut *db)
    .await?;
    assert_eq!(mode, "verify_only");
    for (schema, min) in [("billium", 10), ("billing_test", 91)] {
        let (total,violations):(i64,Vec<String>)=sqlx::query_as(
            "SELECT count(*), coalesce(array_agg(c.relname::text ORDER BY c.relname)
             FILTER (WHERE NOT c.relrowsecurity OR NOT c.relforcerowsecurity OR c.relowner=r.oid),'{}')
             FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
             JOIN pg_roles r ON r.rolname='billium_app'
             WHERE n.nspname=$1 AND c.relkind IN ('r','p') AND (n.nspname <> 'billing_test' OR c.relname <> '_billium_platform_migrations')")
             .bind(schema).fetch_one(&mut *db).await?;
        println!("{schema}: {total} tables, violations {violations:?}");
        assert!(total >= min && violations.is_empty());
    }
    Ok(())
}

fn denied<T: std::fmt::Debug>(
    outcome: std::result::Result<T, sqlx::Error>,
    missing: bool,
) -> Result {
    let Err(sqlx::Error::Database(db)) = outcome else {
        return Err(format!("expected a database policy error: {outcome:?}").into());
    };
    assert_eq!(db.code().as_deref(), Some("42501"), "{db}");
    if missing {
        assert!(
            db.message()
                .contains("billium_rls_missing_guc: app.seller_ref"),
            "{db}"
        );
    }
    Ok(())
}

async fn isolation(app: &PgPool) -> Result {
    const INSERT: &str = "INSERT INTO billium_seller_obligations
        VALUES ('tenant','inst','test',$1,'probe','{}',1)";
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(app)
        .await?;
    // Deliberately omit the fourth coordinate in these policy-level probes.
    for state in ["missing", "empty", "reset"] {
        for write in [false, true] {
            let mut tx = app.begin().await?;
            sqlx::query("SELECT set_config('app.tenant_id','tenant',true),
                set_config('app.installation_ref','inst',true),set_config('app.environment','test',true)")
                .execute(&mut *tx).await?;
            if state == "empty" {
                sqlx::query("SET LOCAL app.seller_ref = ''")
                    .execute(&mut *tx)
                    .await?;
            }
            let (backend, current): (i32, Option<String>) =
                sqlx::query_as("SELECT pg_backend_pid(),current_setting('app.seller_ref',true)")
                    .fetch_one(&mut *tx)
                    .await?;
            assert_eq!(backend, pid);
            assert_eq!(current.as_deref(), (state != "missing").then_some(""));
            let probe = if write {
                sqlx::query(INSERT).bind(SELLERS[0])
            } else {
                sqlx::query("SELECT * FROM billium_seller_counters")
            };
            denied(probe.fetch_all(&mut *tx).await, true)?;
            tx.rollback().await?;
        }
        if state == "empty" {
            let mut tx = app.begin().await?;
            sqlx::query("SET LOCAL app.seller_ref='seller:school:1'")
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            sqlx::query("RESET ALL").execute(app).await?;
        }
    }
    for seller in SELLERS {
        for target in SELLERS {
            let mut tx = app.begin().await?;
            sqlx::query("SELECT set_config('app.tenant_id','tenant',true),
                set_config('app.installation_ref','inst',true),set_config('app.environment','test',true),
                set_config('app.seller_ref',$1,true)").bind(seller).execute(&mut *tx).await?;
            let visible: Vec<String> =
                sqlx::query_scalar("SELECT seller_ref FROM billium_seller_counters")
                    .fetch_all(&mut *tx)
                    .await?;
            assert_eq!(visible, [seller]);
            let write = sqlx::query(INSERT).bind(target).execute(&mut *tx).await;
            if seller == target {
                assert_eq!(write?.rows_affected(), 1);
            } else {
                denied(write, false)?;
            }
            tx.rollback().await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn forced_catalog_and_runtime_scope() -> Result {
    let mut host = Host::start("billium", SELLERS[0]).await?;
    for seller in SELLERS {
        host.seller = seller;
        host.register().await?;
    }
    isolation(&host.app).await?;
    catalog(&mut host.owner).await?;
    for route in [REGISTER, BUMP] {
        assert_eq!(
            host.request(route, json!({}), 403, false, None).await?["code"],
            "admin_key_required"
        );
    }
    let body = json!({"query":"findCommandReceipt","commandKey":"absent"});
    let splice = host
        .request("receipts/find-command", body, 403, false, Some(SELLERS[0]))
        .await?;
    assert_eq!(splice["code"], "seller_scope_mismatch");
    authority_cutover(&mut host).await?;
    let stale = host.admit().await?;
    let owner_options: PgConnectOptions = TestPg19::shared()?.admin_url().parse()?;
    let owner = PgPool::connect_with(owner_options.options([("search_path", "billium")])).await?;
    assert!(matches!(
        Store::new(owner.clone()).begin_scoped(&stale, false).await,
        Err(billium_store_pg::multiseller::Error::Unavailable)
    ));
    assert!(matches!(
        Registry::new(owner)
            .reserve_nonce("host", "wrong-role", 1)
            .await,
        Err(billium_store_pg::multiseller::Error::Unavailable)
    ));
    // A concurrent epoch change must not advance the watermark of a read
    // that was admitted against the old registry and journal snapshot.
    let store = Store::new(host.app.clone());
    let mut snapshot = store.begin_scoped(&stale, false).await.unwrap();
    let before = snapshot.current_seq().await.unwrap();
    host.post(BUMP, json!({}), 200).await?;
    assert_eq!(snapshot.current_seq().await.unwrap(), before);
    snapshot.commit().await.unwrap();
    assert!(matches!(
        store.begin_scoped(&stale, true).await,
        Err(billium_store_pg::multiseller::Error::Stale)
    ));
    Ok(())
}

// Exercise the platform grant boundary as well as the dynamic seller epoch.
// Fail the seal receipt insert after updating the writer to prove atomic rollback.
async fn authority_cutover(host: &mut Host) -> Result {
    let pg = TestPg19::shared()?;
    let (_, store) = PLATFORM.get().ok_or("platform fixture")?.connect().await?;
    let scope = TenantScope::new(support::TENANT, "inst", host.seller, "test")?;
    active_session::install_active_session(pg, &store, &scope).await?;
    let old = receivables::context(&scope)?;
    let check = || CheckServerAdmission(vec!["ledger"]);
    store.execute(&old, check()).await.map_err(|p| p.code())?;
    let grants = include_str!("../../../deploy/authority-cutover-grants.sql")
        .replace(":\"schema\"", "billing_test");
    sqlx::raw_sql(sqlx::SqlSafeStr::into_sql_str(sqlx::AssertSqlSafe(grants)))
        .execute(&mut host.owner)
        .await?;
    let source = SigningKey::from_bytes(&[31; 32]);
    let authority = SigningKey::from_bytes(&[32; 32]);
    let coords = json!({"tenant":support::TENANT,"installation":"inst","environment":"test","seller":host.seller});
    let config = json!({"schema":"billing_test","scope":coords,
        "source_kid":"source","source_key":hex::encode(source.verifying_key().as_bytes()),
        "authority_kid":"control","authority_key":hex::encode(authority.verifying_key().as_bytes())});
    let plan = json!({"schema":"billium.authority.cutover.v1","scope":coords,
        "evidenceDigest":scan_json_strict(include_bytes!("../../../conformance/import/frozen-tail.json"))?.envelope_digest("")?,
        "source":{"id":"ses_01J00000000000000000000000","ownerSessionRef":"owner-1",
          "deploymentGeneration":"1","attachmentGeneration":"1","authorityEpoch":"1","epoch":"1"},
        "target":{"id":"ses_01J00000000000000000000001","ownerSessionRef":"owner-2",
          "deploymentGeneration":"2","attachmentGeneration":"1","authorityEpoch":"2","epoch":"2"}});
    let digest = scan_json_strict(&serde_json::to_vec(&plan)?)?.envelope_digest("")?;
    let proof = |kind: &str, kid: &str, key: &SigningKey| -> Result<Value> {
        let doc = json!({"kind":kind,"planDigest":digest,"expiresAt":"2099-12-01T00:00:00Z"});
        let sig = sign_json(
            &Ed25519Signer::new(kid.into(), key.clone()),
            &serde_json::to_vec(&doc)?,
        )?;
        Ok(json!({"document":doc,"signature":sig}))
    };
    let mut packet =
        json!({"plan":plan,"freeze":proof("sourceFreezeCertificate","source",&source)?});
    let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let settings = dir.path().join("settings");
    let file = dir.path().join("packet");
    std::fs::write(&settings, config.to_string())?;
    let run = |request: &Value| -> Result<std::process::Output> {
        std::fs::write(&file, request.to_string())?;
        Ok(
            std::process::Command::new(env!("CARGO_BIN_EXE_billium-server"))
                .arg("--authority-cutover")
                .arg(&file)
                .env("BILLIUM_CUTOVER_CONFIG", &settings)
                .env(
                    "BILLIUM_CUTOVER_DATABASE_URL",
                    pg.admin_url()
                        .replace("postgres:fixture", "billium_cutover:fixture"),
                )
                .output()?,
        )
    };
    sqlx::query("REVOKE INSERT (source_epoch) ON billing_test.billium_authority_cutover FROM billium_cutover")
        .execute(&mut host.owner).await?;
    assert!(!run(&packet)?.status.success());
    store.execute(&old, check()).await.map_err(|p| p.code())?;
    sqlx::query(
        "GRANT INSERT (source_epoch) ON billing_test.billium_authority_cutover TO billium_cutover",
    )
    .execute(&mut host.owner)
    .await?;
    assert!(run(&packet)?.status.success());
    packet["activation"] = json!({"retirement":proof("retirementProof","source",&source)?,
        "certificate":proof("activationCertificate","control",&authority)?});
    let active = run(&packet)?;
    assert!(
        active.status.success(),
        "{}",
        String::from_utf8_lossy(&active.stderr)
    );
    assert_eq!(run(&packet)?.stdout, active.stdout);
    assert_eq!(
        store.execute(&old, check()).await.err().map(|p| p.code()),
        Some(billium_core::ProblemCode::RecoveryRequired)
    );
    let mut next = receivables::context(&scope)?;
    let session = next.session.as_mut().ok_or("session")?;
    session.owner_session_ref = "owner-2".into();
    session.deployment_generation = 2;
    session.authority_epoch = 2;
    session.epoch = 2;
    session.certificate = serde_json::from_slice::<Value>(&active.stdout)?["certificateDigest"]
        .as_str()
        .ok_or("activation certificate")?
        .into();
    store.execute(&next, check()).await.map_err(|p| p.code())?;
    Ok(())
}
