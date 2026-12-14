//! PG19 end-to-end tests for Draft -> Accepted -> Booked QuoteSnapshot lifecycle.
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, header};
use billium_api::*;
use billium_core::{DecimalId, PrefixedUlid, ProblemCode, scan_json_strict};
use billium_platform::{ObservationGrant, ReceiptResult};
use billium_ports::{CommandBus, SemanticQuery};
use billium_rating::{DraftQuoteInput, QuoteCommand, QuoteOp, QuoteSnapshot, ReadQuote};
use billium_store_pg::{FinancialContext, ObservationContext, PgPricing, TenantScope};
use billium_testkit::TestPg19;
use billium_wire::{Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, sign_json, verify_json};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use std::{collections::HashMap, error::Error};
use tower::ServiceExt;

#[path = "../../billium-store-pg/tests/support/isolation.rs"]
mod isolation;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

const DRAFT_JSON: &str = r#"{
  "billing_account_ref":"acct-prof-1","source_revision":"plan-rev-1","currency":"RUB",
  "period_start":"2026-12-01T00:00:00Z","period_end":"2027-01-01T00:00:00Z",
  "lines":[
    {"line_ref":"license-prof","base_amount":{"currency":"RUB","minor":"1005"},"quantity":"3","numerator":"1","denominator":"2","rounding_mode":"HALF_EVEN","tax_regime":"CATALOG_EXEMPT_A","tax_exemption_basis":"CATALOG_BASIS_01","revrec_policy":"POINT_IN_TIME"},
    {"line_ref":"seat-proration","base_amount":{"currency":"RUB","minor":"249000"},"quantity":"5","numerator":"15","denominator":"31","rounding_mode":"HALF_EVEN","tax_regime":"STANDARD_TAXABLE","revrec_policy":"OVER_TIME_DAILY"},
    {"line_ref":"tradein-credit","base_amount":{"currency":"RUB","minor":"-1005"},"quantity":"1","numerator":"1","denominator":"2","rounding_mode":"FLOOR","tax_regime":"STANDARD_TAXABLE","revrec_policy":"CONSUMPTION_BURNDOWN"},
    {"line_ref":"large-i128","base_amount":{"currency":"RUB","minor":"9000000000000"},"quantity":"100","numerator":"1000000000","denominator":"1000000000","rounding_mode":"HALF_EVEN","tax_regime":"STANDARD_TAXABLE","revrec_policy":"OVER_TIME_DAILY"}
  ]}"#;

type Res<T> = Result<T, Box<dyn Error>>;
struct Api(Router, Ed25519Signer, Ed25519Verifier);

impl Api {
    async fn go(&self, path: &str, key: &str, mut body: Value) -> Res<(u16, Value)> {
        let sc = match path.rsplit('/').next() {
            Some("draft") => "rating.quote.draft.v1",
            Some("accept") => "rating.quote.accept.v1",
            _ => "rating.quote.book.v1",
        };
        if let Some(o) = body.as_object_mut() {
            o.insert("schema".into(), json!(sc));
            o.insert("installationRef".into(), json!("inst-q"));
            o.insert("environment".into(), json!("test"));
            o.insert("sellerRef".into(), json!("seller-q"));
            o.insert("commandKey".into(), json!(key));
        }
        let raw = scan_json_strict(body.to_string().as_bytes())?.canonical_bytes()?;
        let sig = sign_json(&self.1, &raw)?;
        let req = Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(WIRE_SIGNATURE_HEADER, sig)
            .header("Idempotency-Key", key)
            .body(Body::from(raw))?;
        let resp = self.0.clone().oneshot(req).await?;
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
        let st = resp.status().as_u16();
        let rsig = resp.headers()[WIRE_SIGNATURE_HEADER].to_str()?.to_owned();
        let bytes = to_bytes(resp.into_body(), 65_536).await?;
        Ok((st, verify_json(&self.2, &rsig, &bytes)?.1.decode()?))
    }

    async fn ok(&self, p: &str, k: &str, b: Value) -> Res<Value> {
        let (st, v) = self.go(p, k, b).await?;
        assert_eq!(st, 200);
        Ok(v)
    }

    async fn bad(&self, p: &str, k: &str, b: Value, st: u16, code: &str) -> Res<()> {
        let (got, v) = self.go(p, k, b).await?;
        assert_eq!((got, v["code"].as_str()), (st, Some(code)));
        Ok(())
    }
}

fn kp(seed: u8, kid: &str) -> (Ed25519Signer, Ed25519Verifier) {
    let k = SigningKey::from_bytes(&[seed; 32]);
    let v = Ed25519Verifier::new(HashMap::from([(kid.into(), k.verifying_key())]));
    (Ed25519Signer::new(kid.into(), k), v)
}

#[tokio::test]
async fn draft_accept_book_lifecycle_enforces_digest_i128_and_rls() -> Res<()> {
    let fx = support::Fixture::install(TestPg19::shared()?).await?;
    let (_, store) = fx.connect().await?;
    let scope = TenantScope::new(support::TENANT, "inst-q", "seller-q", "test")?;
    let mut tx = store.begin_write(&scope).await?;
    sqlx::query("INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation) VALUES ('mod_01J00000000000000000000000',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'platform','accepting',1,1,1),('mod_01J00000000000000000000001',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'rating','accepting',1,2,1)").execute(tx.conn()).await?;
    tx.commit().await?;

    let ((sign, ingress), (server, ver)) = (kp(11, "client"), kp(12, "server"));
    let grant = ObservationGrant {
        channel: "payment.observation".into(),
        source: "host".into(),
        lineage: "L1".into(),
        partition: "p1".into(),
        origin: None,
    };
    let financial = FinancialContext {
        scope: scope.clone(),
        session: None,
    };
    let context = ObservationContext { financial, grant };
    let host = LedgerHost {
        store: store.clone(),
        context,
        verifier: ingress,
        signer: server,
    };
    let ops = HostOperations {
        commercial: true,
        ..Default::default()
    };
    let app = router_with_host_operations(
        host,
        HttpProfile::LedgerOnly,
        LegacyBindings::default(),
        ops,
    )?;
    let api = Api(app, sign, ver);

    let draft_body: Value = serde_json::from_str(DRAFT_JSON)?;
    let draft = api
        .ok("/quotes/draft", "draft-1", draft_body.clone())
        .await?;
    assert_eq!(
        (draft["state"].as_str(), draft["replayed"].as_bool()),
        (Some("DRAFT"), Some(false))
    );
    let qid = draft["quote_id"].as_str().ok_or("q")?.to_owned();
    let digest = draft["revision_digest"].as_str().ok_or("d")?.to_owned();
    assert!(qid.starts_with("qte_") && digest.starts_with("sha256:"));

    // Hand-calculated i128 expectations: 1508, 602419, -503, 900000000000000; sum = 900000000603424.
    let exp = [
        ("1508", "CATALOG_EXEMPT_A", "POINT_IN_TIME"),
        ("602419", "STANDARD_TAXABLE", "OVER_TIME_DAILY"),
        ("-503", "STANDARD_TAXABLE", "CONSUMPTION_BURNDOWN"),
        ("900000000000000", "STANDARD_TAXABLE", "OVER_TIME_DAILY"),
    ];
    for (i, (m, t, rr)) in exp.into_iter().enumerate() {
        let l = &draft["lines"][i];
        assert_eq!(l["amount"], json!({"currency":"RUB","minor":m}));
        assert_eq!(
            (l["tax_regime"].as_str(), l["revrec_policy"].as_str()),
            (Some(t), Some(rr))
        );
    }
    assert_eq!(draft["lines"][0]["tax_exemption_basis"], "CATALOG_BASIS_01");
    assert_eq!(
        draft["total_amount"],
        json!({"currency":"RUB","minor":"900000000603424"})
    );

    let basis = json!({"seller_ref":"seller-q","environment":"test","billing_account_ref":"acct-prof-1","source_revision":"plan-rev-1","currency":"RUB","period_start":"2026-12-01T00:00:00Z","period_end":"2027-01-01T00:00:00Z","expires_at":draft["expires_at"],"lines":draft["lines"],"total_amount":{"currency":"RUB","minor":"900000000603424"}});
    let calc =
        scan_json_strict(basis.to_string().as_bytes())?.envelope_digest("revision_digest")?;
    assert_eq!(digest, calc);

    let (u_acc, u_book) = (
        format!("/quotes/{qid}/accept"),
        format!("/quotes/{qid}/book"),
    );
    let s_book = format!("/billium/v1/sellers/seller-q/quotes/{qid}/book");
    let s_other = format!("/billium/v1/sellers/other-seller/quotes/{qid}/book");
    let bk = json!({"revision_digest":digest});
    let mut bad_ccy = draft_body.clone();
    bad_ccy["lines"][0]["base_amount"]["currency"] = json!("USD");
    let z = format!("sha256:{}", "0".repeat(64));
    api.bad(
        &u_book,
        "b0",
        json!({}),
        409,
        "billium.invoice.transition_invalid",
    )
    .await?;
    api.bad(
        &u_acc,
        "ad",
        json!({"revision_digest":z}),
        409,
        "QUOTE_STALE",
    )
    .await?;
    api.bad(
        &u_acc,
        "ar",
        json!({"revision_digest":digest,"source_revision":"plan-rev-2"}),
        409,
        "QUOTE_STALE",
    )
    .await?;
    api.bad(&s_other, "b1", bk.clone(), 403, "billium.auth.denied")
        .await?;
    api.bad(
        "/billium/v1/sellers/seller-q/quotes/draft",
        "bc",
        bad_ccy,
        400,
        "billium.money.currency_mismatch",
    )
    .await?;

    let ok_acc = json!({"revision_digest":digest,"source_revision":"plan-rev-1"});
    let acc = api.ok(&u_acc, "acc-ok", ok_acc).await?;
    assert_eq!(
        (acc["state"].as_str(), acc["revision_digest"].as_str()),
        (Some("ACCEPTED"), Some(digest.as_str()))
    );

    let booked = api.ok(&u_book, "book-1", bk.clone()).await?;
    let chg = booked["charge_id"].as_str().ok_or("chg")?.to_owned();
    assert_eq!(
        (booked["state"].as_str(), booked["replayed"].as_bool()),
        (Some("BOOKED"), Some(false))
    );
    assert!(chg.starts_with("chg_"));

    let r1 = api.ok(&s_book, "book-1", bk.clone()).await?;
    let r2 = api.ok(&u_book, "book-2", bk).await?;
    assert_eq!(
        (r1["replayed"].as_bool(), r1["charge_id"].as_str()),
        (Some(true), Some(chg.as_str()))
    );
    assert_eq!(
        (r2["state"].as_str(), r2["charge_id"].as_str()),
        (Some("BOOKED"), Some(chg.as_str()))
    );

    let mut read = store.begin_read(&scope).await?;
    let counts: (i64, i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM billium_rating_quote),(SELECT count(*) FROM billium_rating_booked_charge),(SELECT total_minor FROM billium_rating_booked_charge WHERE id=$1),(SELECT count(*) FROM billium_outbox_event WHERE type='rating.quote.booked.v1')").bind(&chg).fetch_one(read.conn()).await?;
    assert_eq!(counts, (1, 1, 900_000_000_603_424, 1));
    read.commit().await?;
    let tbls = isolation::tables!("billium_rating_quote", "billium_rating_booked_charge");
    isolation::assert_isolated(&store, &scope, tbls).await?;

    let pricing = PgPricing::new(store);
    let mut ttl_in: DraftQuoteInput = serde_json::from_value(draft_body)?;
    ttl_in.ttl_seconds = Some(DecimalId::new(60)?);
    let id1 = PrefixedUlid::from_parts("cmd", 1_700_000_000_000, 0, 90)?;
    let id2 = PrefixedUlid::from_parts("cmd", 1_700_000_000_000, 0, 91)?;
    let c1 = QuoteCommand {
        id: id1,
        received_at: "2026-12-01T00:00:00Z".parse()?,
        op: QuoteOp::Draft(ttl_in),
    };
    let res = pricing
        .dispatch(&scope, "ttl-d", c1)
        .await
        .map_err(|p| p.title)?;
    let ReceiptResult::Accepted { body, .. } = res.result else {
        return Err("draft".into());
    };
    let snap: QuoteSnapshot = body.decode()?;
    let read_q = pricing
        .execute(&scope, ReadQuote(snap.quote_id.clone()))
        .await
        .map_err(|p| p.title)?;
    assert_eq!(read_q, Some(snap.clone()));
    let op2 = QuoteOp::Accept(snap.quote_id, snap.revision_digest, None);
    let c2 = QuoteCommand {
        id: id2,
        received_at: "2026-12-01T00:01:01Z".parse()?,
        op: op2,
    };
    assert_eq!(
        pricing.dispatch(&scope, "ttl-a", c2).await.err(),
        Some(ProblemCode::QuoteStale.into())
    );
    Ok(())
}
