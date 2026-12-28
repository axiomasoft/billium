use super::*;
use reqwest::header::HeaderMap;
use sqlx::{Connection, PgConnection};

const NONCE: &str = "x-billium-nonce";
const EXPIRY: &str = "x-billium-expires-at";

fn headers(
    signer: &Ed25519Signer,
    method: &str,
    target: &str,
    input: &Value,
    nonce: u32,
    expires_at: &str,
) -> Result<HeaderMap, Box<dyn Error>> {
    let nonce = format!("{nonce:032x}");
    signed_request::signed(
        signer,
        SCOPE,
        (method, target),
        input.to_string().as_bytes(),
        None,
        &nonce,
        expires_at,
    )
}

pub(super) async fn verify(
    pg: &TestPg19,
    http: &reqwest::Client,
    config: &Value,
    signer: &Ed25519Signer,
    server_key: &SigningKey,
) -> Result<(), Box<dyn Error>> {
    let mut config = config.clone();
    config["max_connections"] = json!(1);
    config["accounting_subscriber"] = json!({
        "subscriber":"books", "kid":"client", "public_key":config["client_key"],
    });
    let (a, first) = http_server::start(pg, &config, server_key)?;
    let (b, second) = http_server::start(pg, &config, server_key)?;
    let path = "/billium/live";
    let context = json!({"method":"GET","path":path});
    let expires = format!("{:.0}", jiff::Timestamp::now() + Duration::from_secs(30));
    let good = headers(signer, "GET", path, &context, 1, &expires)?;
    let get = |base: &str, path: &str, headers| http.get(format!("{base}{path}")).headers(headers);
    let mut legacy = HeaderMap::new();
    legacy.insert(
        WIRE_SIGNATURE_HEADER,
        sign_json(signer, context.to_string().as_bytes())?.parse()?,
    );
    assert_eq!(get(&first, path, legacy).send().await?.status(), 401);
    for expiry in [
        "2020-01-01T00:00:00Z",
        "2099-01-01T00:00:00Z",
        "2026-01-01T00:00:00+00:00",
    ] {
        let invalid = headers(signer, "GET", path, &context, 1, expiry)?;
        assert_eq!(get(&first, path, invalid).send().await?.status(), 401);
    }
    for name in [NONCE, EXPIRY, WIRE_SIGNATURE_HEADER] {
        let mut duplicate = good.clone();
        duplicate.append(name, good[name].clone());
        assert_eq!(get(&first, path, duplicate).send().await?.status(), 401);
    }
    assert_eq!(
        get(&first, path, good.clone())
            .body("x")
            .send()
            .await?
            .status(),
        401
    );
    assert_eq!(
        get(&first, "/billium/live?a=1", good.clone())
            .send()
            .await?
            .status(),
        401
    );
    assert_eq!(
        get(&first, path, good.clone())
            .header("Idempotency-Key", "other")
            .send()
            .await?
            .status(),
        401
    );
    let (left, right) = tokio::try_join!(
        get(&first, path, good.clone()).send(),
        get(&second, path, good.clone()).send()
    )?;
    let mut statuses = [left.status().as_u16(), right.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 401]);
    drop((a, b));
    let (_server, base) = http_server::start(pg, &config, server_key)?;
    assert_eq!(get(&base, path, good).send().await?.status(), 401);

    let capabilities = "/billium/v1/capabilities/v2";
    let context = json!({"method":"GET","path":capabilities});
    let once = headers(signer, "GET", capabilities, &context, 4, &expires)?;
    for expected in [200, 401] {
        let response = get(&base, capabilities, once.clone()).send().await?;
        assert_eq!(response.status(), expected);
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    let query = "/billium/v1/sellers/seller-a/queries";
    let body = json!({"schema":"billium.query.v1","query":"unsupported","sellerRef":"seller-a",
                      "installationRef":"inst-test","environment":"test"});
    let signed = headers(signer, "POST", query, &body, 2, &expires)?;
    let post = || {
        http.post(format!("{base}{query}"))
            .headers(signed.clone())
            .header("Content-Type", "application/json")
    };
    assert_eq!(post().body("{}").send().await?.status(), 401);
    // A verified operation consumes the nonce even if dispatch fails.
    assert_eq!(post().body(body.to_string()).send().await?.status(), 400);
    assert_eq!(post().body(body.to_string()).send().await?.status(), 401);

    let target = "/billium/v1/sellers/seller-a/accounting/facts?afterCursor=0&limit=1";
    let context = json!({"schema":"billium.accounting.request.v1", "tenantRef":support::TENANT,
        "installationRef":"inst-test","sellerRef":"seller-a","environment":"test",
        "subscriberRef":"books","method":"GET","target":target});
    let signed = headers(signer, "GET", target, &context, 3, &expires)?;
    assert_eq!(
        get(&base, &target.replace("limit=1", "limit=2"), signed.clone())
            .send()
            .await?
            .status(),
        401
    );
    assert_eq!(
        get(&base, target, signed.clone()).send().await?.status(),
        200
    );
    assert_eq!(get(&base, target, signed).send().await?.status(), 401);
    let mut owner = PgConnection::connect(&pg.admin_url()).await?;
    let ready = || http.get(format!("{base}/health/ready")).send();
    sqlx::query("REVOKE DELETE ON billing_test.billium_http_nonce FROM billium_app")
        .execute(&mut owner)
        .await?;
    assert_eq!(ready().await?.status(), 503);
    sqlx::query("GRANT DELETE ON billing_test.billium_http_nonce TO billium_app")
        .execute(&mut owner)
        .await?;
    assert_eq!(ready().await?.status(), 200);
    Ok(())
}
