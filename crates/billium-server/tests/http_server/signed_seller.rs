//! Loopback Envelope V2 host shared by the independent PG19 integration binaries.
use super::support;
use billium_api::LedgerHost;
use billium_core::scan_json_strict;
use billium_store_pg::{
    CapabilityFlags,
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

pub(super) static PLATFORM: OnceCell<support::Fixture> = OnceCell::const_new();

pub(crate) type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;
pub(super) const REGISTER: &str = "/billium/v1/admin/sellers/register";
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
            "../../../billium-store-pg/migrations/20261214_multiseller_rls_host_tasks.sql"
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

    pub(super) async fn request(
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
