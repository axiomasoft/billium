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
use billium_wire::{Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, verify_json};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use std::{collections::HashMap, error::Error};
use tower::ServiceExt;

#[path = "../../billium-store-pg/tests/support/isolation.rs"]
mod isolation;
#[path = "support/signed_request.rs"]
mod signed_request;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

const DRAFT_JSON: &str = r#"{
  "billing_account_ref":"acct-prof-1","source_revision":"plan-rev-1","currency":"RUB",
  "period_start":"2026-12-01T00:00:00Z","period_end":"2027-01-01T00:00:00Z",
  "lines":[
    {"line_ref":"license-prof","base_amount":{"currency":"RUB","minor":"1005"},"quantity":"3","numerator":"1","denominator":"2","rounding_mode":"HALF_EVEN","tax_regime":"CATALOG_EXEMPT_A","tax_exemption_basis":"CATALOG_BASIS_01","revrec_policy":"POINT_IN_TIME"},
    {"line_ref":"seat-proration","base_amount":{"currency":"RUB","minor":"249000"},"quantity":"5","numerator":"15","denominator":"31","rounding_mode":"HALF_EVEN","tax_regime":"STANDARD_TAXABLE","revrec_policy":"OVER_TIME_DAILY"},
    {"line_ref":"tradein-credit","base_amount":{"currency":"RUB","minor":"-1005"},"quantity":"1","numerator":"1","denominator":"2","rounding_mode":"HALF_EVEN","tax_regime":"STANDARD_TAXABLE","revrec_policy":"CONSUMPTION_BURNDOWN"},
    {"line_ref":"large-i128","base_amount":{"currency":"RUB","minor":"9000000000000"},"quantity":"100","numerator":"1000000000","denominator":"1000000000","rounding_mode":"HALF_EVEN","tax_regime":"STANDARD_TAXABLE","revrec_policy":"OVER_TIME_DAILY"}
  ]}"#;
const TIE_EVEN_JSON: &str = r#"{"billing_account_ref":"acct-prof-2","source_revision":"plan-rev-1","currency":"RUB","period_start":"2026-12-01T00:00:00Z","period_end":"2027-01-01T00:00:00Z","lines":[{"line_ref":"tie-even-pos","base_amount":{"currency":"RUB","minor":"1005"},"quantity":"1","numerator":"1","denominator":"2","rounding_mode":"HALF_EVEN","tax_regime":"STANDARD_TAXABLE","revrec_policy":"POINT_IN_TIME"}]}"#;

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
        let headers = signed_request::headers(
            &self.1,
            (support::TENANT, "inst-q", "seller-q", "test"),
            "POST",
            path,
            &raw,
            Some(key),
        )?;
        let mut req = Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(raw))?;
        req.headers_mut().extend(headers);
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
    (
        Ed25519Signer::new(kid.into(), k.clone()),
        Ed25519Verifier::new(HashMap::from([(kid.into(), k.verifying_key())])),
    )
}

fn rub(minor: &str) -> Value {
    json!({"currency": "RUB", "minor": minor})
}

#[tokio::test]
async fn draft_accept_book_lifecycle_enforces_digest_i128_and_rls() -> Res<()> {
    let fx = support::Fixture::install(TestPg19::shared()?).await?;
    let (_, store) = fx.connect().await?;
    let scope = TenantScope::new(support::TENANT, "inst-q", "seller-q", "test")?;
    let mut tx = store.begin_write(&scope).await?;
    sqlx::query("INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation) VALUES ('mod_01J00000000000000000000000',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'platform','accepting',1,1,1),('mod_01J00000000000000000000001',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'rating','accepting',1,2,1)").execute(tx.conn()).await?;
    tx.commit().await?;

    let ((sign, verifier), (signer, ver)) = (kp(11, "client"), kp(12, "server"));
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
    let host = LedgerHost {
        store: store.clone(),
        context: ObservationContext { financial, grant },
        verifier,
        signer,
    };
    let ops = HostOperations {
        commercial: true,
        ..Default::default()
    };
    let api = Api(
        router_with_host_spi(
            host,
            HttpProfile::LedgerOnly,
            SellerBindings::default(),
            ops,
            HostSpi::default(),
        )?,
        sign,
        ver,
    );

    let draft_body: Value = serde_json::from_str(DRAFT_JSON)?;
    let draft = api.ok("/quotes/draft", "d1", draft_body.clone()).await?;
    assert_eq!(draft["state"].as_str(), Some("DRAFT"));
    assert_eq!(draft["replayed"].as_bool(), Some(false));
    let q = draft["quote_id"].as_str().ok_or("q")?.to_owned();
    let d = draft["revision_digest"].as_str().ok_or("d")?.to_owned();
    assert!(q.starts_with("qte_") && d.starts_with("sha256:"));

    // Hand-calculated HalfEven expectations: 1508, 602419, -502, 900000000000000; sum = 900000000603425.
    let exp = [
        ("1508", "CATALOG_EXEMPT_A", "POINT_IN_TIME"),
        ("602419", "STANDARD_TAXABLE", "OVER_TIME_DAILY"),
        ("-502", "STANDARD_TAXABLE", "CONSUMPTION_BURNDOWN"),
        ("900000000000000", "STANDARD_TAXABLE", "OVER_TIME_DAILY"),
    ];
    for (i, (m, t, rr)) in exp.into_iter().enumerate() {
        let l = &draft["lines"][i];
        assert_eq!(l["amount"], rub(m));
        assert_eq!(
            (l["tax_regime"].as_str(), l["revrec_policy"].as_str()),
            (Some(t), Some(rr))
        );
    }
    assert_eq!(draft["lines"][0]["tax_exemption_basis"], "CATALOG_BASIS_01");
    assert_eq!(draft["total_amount"], rub("900000000603425"));

    let basis = json!({"seller_ref":"seller-q","environment":"test","billing_account_ref":"acct-prof-1","source_revision":"plan-rev-1","currency":"RUB","period_start":"2026-12-01T00:00:00Z","period_end":"2027-01-01T00:00:00Z","expires_at":draft["expires_at"],"lines":draft["lines"],"total_amount":rub("900000000603425")});
    let calc =
        scan_json_strict(basis.to_string().as_bytes())?.envelope_digest("revision_digest")?;
    assert_eq!(d, calc);

    // Positive tie-to-even (1005/2 = 502.5 -> 502, distinct from HalfUp 503) + second quote for B2.
    let tie: Value = serde_json::from_str(TIE_EVEN_JSON)?;
    let d2 = api.ok("/quotes/draft", "d2", tie).await?;
    let q2 = d2["quote_id"].as_str().ok_or("q2")?.to_owned();
    let dig2 = d2["revision_digest"].as_str().ok_or("d2")?.to_owned();
    assert_eq!(d2["lines"][0]["amount"], rub("502"));
    assert_eq!(d2["total_amount"], rub("502"));

    let inv = "billium.validation.invalid";
    for mode in ["FLOOR", "CEIL", "HALF_UP", "WHOLE_UNIT_HALF_UP"] {
        let mut bad_mode = draft_body.clone();
        bad_mode["lines"][2]["rounding_mode"] = json!(mode);
        api.bad("/quotes/draft", &format!("rm-{mode}"), bad_mode, 400, inv)
            .await?;
    }

    let (ua, ub) = (format!("/quotes/{q}/accept"), format!("/quotes/{q}/book"));
    let (ua2, ub2) = (format!("/quotes/{q2}/accept"), format!("/quotes/{q2}/book"));
    let sb = format!("/billium/v1/sellers/seller-q/quotes/{q}/book");
    let so = format!("/billium/v1/sellers/other-seller/quotes/{q}/book");
    let sd = "/billium/v1/sellers/seller-q/quotes/draft";
    let bk = json!({"quote_id":q,"revision_digest":d});
    let mut bad_ccy = draft_body.clone();
    bad_ccy["lines"][0]["base_amount"]["currency"] = json!("USD");
    let (z, dn) = (format!("sha256:{}", "0".repeat(64)), "billium.auth.denied");
    let (tr, cm) = (
        "billium.invoice.transition_invalid",
        "billium.money.currency_mismatch",
    );
    let bad_rev = json!({"quote_id":q,"revision_digest":z});
    let sr_bad = json!({"quote_id":q,"revision_digest":d,"source_revision":"plan-rev-2"});
    let mis_acc = json!({"quote_id":q2,"revision_digest":d});
    let omit_acc = json!({"revision_digest":d});
    api.bad(&ub, "b0", json!({"quote_id":q}), 409, tr).await?;
    api.bad(&ua, "ad", bad_rev, 409, "QUOTE_STALE").await?;
    api.bad(&ua, "ar", sr_bad, 409, "QUOTE_STALE").await?;
    api.bad(&ua, "am", mis_acc, 403, dn).await?;
    api.bad(&ua, "ao", omit_acc, 403, dn).await?;
    api.bad(&so, "b1", bk.clone(), 403, dn).await?;
    api.bad(sd, "bc", bad_ccy, 400, cm).await?;

    let sr_ok = json!({"quote_id":q,"revision_digest":d,"source_revision":"plan-rev-1"});
    let acc = api.ok(&ua, "acc-ok", sr_ok).await?;
    assert_eq!(acc["state"].as_str(), Some("ACCEPTED"));
    assert_eq!(acc["revision_digest"].as_str(), Some(d.as_str()));
    let a2_body = json!({"quote_id":q2,"revision_digest":dig2});
    assert_eq!(
        api.ok(&ua2, "acc-2", a2_body).await?["state"].as_str(),
        Some("ACCEPTED")
    );

    // Signed booking request must bind quote_id to URL path even when revision_digest is omitted.
    let bm_nodig = json!({"quote_id":q});
    let bm_dig = json!({"quote_id":q,"revision_digest":dig2});
    api.bad(&ub2, "bm-nodig", bm_nodig, 403, dn).await?;
    api.bad(&ub2, "bm-dig", bm_dig, 403, dn).await?;
    api.bad(&ub2, "bm-omit", json!({}), 403, dn).await?;
    let mut pre = store.begin_read(&scope).await?;
    let pre_cnt: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM billium_rating_booked_charge),(SELECT count(*) FROM billium_outbox_event WHERE type='rating.quote.booked.v1')").fetch_one(pre.conn()).await?;
    assert_eq!(pre_cnt, (0, 0));
    pre.commit().await?;

    let booked = api.ok(&ub, "book-1", bk.clone()).await?;
    let chg = booked["charge_id"].as_str().ok_or("chg")?.to_owned();
    assert_eq!(booked["state"].as_str(), Some("BOOKED"));
    assert_eq!(booked["replayed"].as_bool(), Some(false));
    assert!(chg.starts_with("chg_"));

    let r1 = api.ok(&sb, "book-1", bk.clone()).await?;
    let r2 = api.ok(&ub, "book-2", bk).await?;
    assert_eq!(r1["replayed"].as_bool(), Some(true));
    assert_eq!(r1["charge_id"].as_str(), Some(chg.as_str()));
    assert_eq!(r2["state"].as_str(), Some("BOOKED"));
    assert_eq!(r2["charge_id"].as_str(), Some(chg.as_str()));

    let mut read = store.begin_read(&scope).await?;
    let counts: (i64, i64, i64, i64, String) = sqlx::query_as("SELECT (SELECT count(*) FROM billium_rating_quote),(SELECT count(*) FROM billium_rating_booked_charge),(SELECT total_minor FROM billium_rating_booked_charge WHERE id=$1),(SELECT count(*) FROM billium_outbox_event WHERE type='rating.quote.booked.v1'),(SELECT state FROM billium_rating_quote WHERE id=$2)").bind(&chg).bind(&q2).fetch_one(read.conn()).await?;
    assert_eq!(counts, (2, 1, 900_000_000_603_425, 1, "ACCEPTED".into()));
    read.commit().await?;
    let tbls = isolation::tables!("billium_rating_quote", "billium_rating_booked_charge");
    isolation::assert_isolated(&store, &scope, tbls).await?;

    let pricing = PgPricing::new(store);
    let mut ttl_in: DraftQuoteInput = serde_json::from_value(draft_body)?;
    ttl_in.ttl_seconds = Some(DecimalId::new(60)?);
    let id1 = PrefixedUlid::from_parts("cmd", 1_700_000_000_000, 0, 90)?;
    let id2 = PrefixedUlid::from_parts("cmd", 1_700_000_000_000, 0, 91)?;
    let t1 = "2026-12-01T00:00:00Z".parse()?;
    let t2 = "2026-12-01T00:01:01Z".parse()?;
    let c1 = QuoteCommand {
        id: id1,
        received_at: t1,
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
    let rq = ReadQuote(snap.quote_id.clone());
    assert_eq!(
        pricing.execute(&scope, rq).await.map_err(|p| p.title)?,
        Some(snap.clone())
    );
    let op2 = QuoteOp::Accept(snap.quote_id, snap.revision_digest, None);
    let c2 = QuoteCommand {
        id: id2,
        received_at: t2,
        op: op2,
    };
    let err = pricing.dispatch(&scope, "ttl-a", c2).await.err();
    assert_eq!(err, Some(ProblemCode::QuoteStale.into()));
    Ok(())
}
