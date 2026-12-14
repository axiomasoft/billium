//! The envelope header contains the original JSON signing input. Keep it intact
//! for verification so absent and explicitly null optional fields stay distinct.
use super::{
    Arc, BODY_LIMIT, BTreeMap, LedgerHost, Path, Request, Response, Router, State, Value,
    admin_sellers, depth, get, json, post, sign_outcome, signature, to_bytes, verify_json,
};
use billium_store_pg::{
    CapabilityFlags, MultiSellerScope,
    multiseller::{Error, Registry, Store},
};
use billium_wire::{Ed25519Signer, Ed25519Verifier};
use serde::Deserialize;
use std::sync::Mutex;

pub(super) struct Failure(pub u16, pub &'static str);
impl From<(u16, &'static str)> for Failure {
    fn from((status, code): (u16, &'static str)) -> Self {
        Self(status, code)
    }
}
pub(super) type Result<T> = std::result::Result<T, Failure>;

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        match error {
            Error::Replay => (409, "nonce_replayed"),
            Error::Inactive => (409, "seller_not_active"),
            Error::Stale => (409, "stale_authority_epoch"),
            Error::Conflict => (409, "command_conflict"),
            Error::Invalid => (400, "invalid_command"),
            Error::Unavailable => (503, "store_unavailable"),
        }
        .into()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Envelope {
    schema: String,
    pub kid: String,
    ts: i64,
    nonce: String,
    method: String,
    pub path: String,
    tenant: String,
    installation: String,
    environment: String,
    pub seller_ref: String,
    pub authority_epoch: i64,
    pub command_key: Option<String>,
    pub causation_ref: Option<String>,
    pub body_sha256: String,
}

impl Envelope {
    pub(super) fn is_query(&self) -> bool {
        self.method == "GET"
            || self.path.ends_with("/receipts/find-command")
            || self.path.ends_with("/events/pull")
            || self.path.ends_with("-queries")
    }
}

struct Auth {
    tenant: String,
    installation: String,
    environment: String,
    trusted_host_keys: Ed25519Verifier,
    admin_keys: Ed25519Verifier,
}

struct Installation {
    auth: Auth,
    registry: Registry,
    store: Store,
    flags: CapabilityFlags,
    signer: Ed25519Signer,
    max_rps: u32,
    counts: Mutex<BTreeMap<String, (i64, u32)>>,
}

impl LedgerHost {
    /// Mount the installation-only surface with disjoint admin and host credentials.
    pub fn dynamic_router(
        coordinates: (String, String, String),
        keys: (Ed25519Verifier, Ed25519Verifier),
        signer: Ed25519Signer,
        registry: Registry,
        store: Store,
        flags: CapabilityFlags,
        max_rps: u32,
    ) -> Router {
        let (tenant, installation, environment) = coordinates;
        let (trusted_host_keys, admin_keys) = keys;
        let state = Arc::new(Installation {
            auth: Auth {
                tenant,
                installation,
                environment,
                trusted_host_keys,
                admin_keys,
            },
            registry,
            store,
            flags,
            signer,
            max_rps,
            counts: Mutex::default(),
        });
        let mut router = Router::new()
            .route("/billium/v1/capabilities.v2", get(handle))
            .route("/billium/v1/capabilities", get(handle));
        for path in [
            "/billium/v1/admin/sellers/register",
            "/billium/v1/admin/sellers/suspend",
            "/billium/v1/admin/sellers/bump-epoch",
            "/billium/v1/sellers/{sellerRef}/receivable-commands",
            "/billium/v1/sellers/{sellerRef}/execution-commands",
            "/billium/v1/sellers/{sellerRef}/observations",
            "/billium/v1/sellers/{sellerRef}/receipts/find-command",
            "/billium/v1/sellers/{sellerRef}/usage-commands",
            "/billium/v1/sellers/{sellerRef}/usage-queries",
            "/billium/v1/sellers/{sellerRef}/events/pull",
            "/billium/v1/sellers/{sellerRef}/legal-document-queries",
        ] {
            router = router.route(path, post(handle));
        }
        router.with_state(state)
    }
}

fn bounded(value: &str) -> bool {
    (1..=128).contains(&value.chars().count()) && !value.contains('\0')
}

impl Auth {
    fn verify(&self, req: &Request, seller: Option<&String>, now: i64) -> Result<Envelope> {
        let path = req.uri().path();
        let admin = path.starts_with("/billium/v1/admin/");
        let mut headers = req.headers().get_all("x-billium-envelope").iter();
        let raw = headers.next().ok_or((401, "missing_envelope"))?.as_bytes();
        if headers.next().is_some() {
            return Err(Failure(400, "duplicate_envelope"));
        }
        let verifier = if admin {
            &self.admin_keys
        } else {
            &self.trusted_host_keys
        };
        let sig = signature(req).map_err(|_| (401, "missing_signature"))?;
        let (kid, doc) = verify_json(verifier, sig, raw).map_err(|_| {
            if admin {
                (403, "admin_key_required")
            } else {
                (401, "invalid_signature")
            }
        })?;
        let e: Envelope = doc.decode().map_err(|_| (400, "invalid_envelope"))?;
        if kid != e.kid
            || e.tenant != self.tenant
            || e.installation != self.installation
            || e.environment != self.environment
        {
            return Err(Failure(403, "key_scope_mismatch"));
        }
        if now.abs_diff(e.ts) > 60 {
            return Err(Failure(401, "timestamp_expired"));
        }
        // A forwarding header must never override the signed seller identity.
        let mut refs = req.headers().get_all("x-billium-seller-ref").iter();
        if refs
            .next()
            .is_some_and(|v| v.as_bytes() != e.seller_ref.as_bytes())
            || refs.next().is_some()
        {
            return Err(Failure(403, "seller_scope_mismatch"));
        }
        // Reject splicing before even the nonce checkout. Axum has decoded the path segment.
        if (path.starts_with("/billium/v1/sellers/") && seller.is_none())
            || seller.is_some_and(|s| s != &e.seller_ref)
        {
            return Err(Failure(400, "seller_scope_mismatch"));
        }
        if e.schema != "billium.request.envelope.v2"
            || e.method != req.method().as_str()
            || e.path != path
            || req.uri().query().is_some()
            || !matches!(e.method.as_str(), "GET" | "POST")
            || !(1_700_000_000..=4_102_444_800).contains(&e.ts)
            || !(1..=9_007_199_254_740_991).contains(&e.authority_epoch)
            || !matches!(
                e.environment.as_str(),
                "dev" | "test" | "staging" | "production"
            )
            || ![&e.tenant, &e.installation, &e.seller_ref, &e.kid]
                .into_iter()
                .all(|s| bounded(s))
            || !e
                .kid
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
            || !e
                .path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/:%._-".contains(&b))
            || !(16..=64).contains(&e.nonce.len())
            || !e
                .nonce
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || !e
                .command_key
                .iter()
                .chain(&e.causation_ref)
                .all(|s| bounded(s))
        {
            return Err(Failure(400, "invalid_envelope"));
        }
        Ok(e)
    }
}

async fn handle(
    State(state): State<Arc<Installation>>,
    Path(params): Path<BTreeMap<String, String>>,
    req: Request,
) -> Response {
    let outcome = match state.authenticate(params.get("sellerRef"), req).await {
        Ok(value) => (200, value),
        Err(Failure(status, code)) => (status, json!({"status":status,"code":code,"title":code})),
    };
    let problem = outcome.0 >= 400;
    let mut response = sign_outcome(&state.signer, Ok(outcome));
    use axum::http::{HeaderValue, header};
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if problem {
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
    }
    response
}

impl Installation {
    async fn authenticate(&self, seller: Option<&String>, req: Request) -> Result<Value> {
        let now = jiff::Timestamp::now().as_second();
        let e = self.auth.verify(&req, seller, now)?;
        let bytes = to_bytes(req.into_body(), BODY_LIMIT)
            .await
            .map_err(|_| (413, "body_too_large"))?;
        if e.body_sha256 != body_digest(&bytes) {
            return Err(Failure(400, "body_digest_mismatch"));
        }
        let body: Value = if e.method == "GET" && bytes.is_empty() {
            json!({})
        } else {
            billium_core::scan_json_strict(&bytes)
                .map_err(|_| (400, "invalid_json"))?
                .decode()
                .map_err(|_| (400, "invalid_json"))?
        };
        if e.method == "GET" && !bytes.is_empty() {
            return Err(Failure(400, "invalid_body"));
        }
        if !body.is_object() || depth(&body) > crate::application::DEPTH_LIMIT {
            return Err(Failure(400, "invalid_body"));
        }
        for (name, expected) in [
            ("sellerRef", &e.seller_ref),
            ("seller_ref", &e.seller_ref),
            ("installationRef", &e.installation),
            ("environment", &e.environment),
            ("tenant", &e.tenant),
        ] {
            if body.get(name).is_some_and(|v| v != expected) {
                return Err(Failure(400, "seller_scope_mismatch"));
            }
        }
        // Reject verify-only writes after authentication and body binding, before
        // consuming a nonce or reserving a seller journal sequence.
        if !e.is_query()
            && let Some(code) = crate::application::legacy_hash_profile::write_error(&body)
        {
            return Err(Failure(409, code));
        }
        let reserved = self.registry.reserve_nonce(&e.kid, &e.nonce, e.ts).await?;
        let scope = MultiSellerScope {
            tenant_id: e.tenant.clone(),
            installation_ref: e.installation.clone(),
            environment: e.environment.clone(),
            seller_ref: e.seller_ref.clone(),
        };
        if e.path.starts_with("/billium/v1/admin/") {
            return admin_sellers::administer(reserved, scope, &e, body).await;
        }
        let session = reserved.admit(scope, e.authority_epoch, self.flags).await?;
        {
            let mut counts = self
                .counts
                .lock()
                .map_err(|_| (503, "rate_limit_unavailable"))?;
            counts.retain(|_, (ts, _)| *ts == now);
            let (_, n) = counts.entry(e.seller_ref.clone()).or_insert((now, 0));
            if *n >= self.max_rps {
                return Err(Failure(429, "seller_rate_limited"));
            }
            *n += 1;
        }
        super::dynamic_request(&self.store, &session, &e, body).await
    }
}

pub(super) fn body_digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("sha256:{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use axum::body::Body;
    use billium_wire::{WIRE_SIGNATURE_HEADER, sign_json};
    use ed25519_dalek::SigningKey;
    use std::collections::HashMap;

    const NOW: i64 = 1_800_000_000;
    const ADMIN: &str = "/billium/v1/admin/sellers/register";
    const SELLER: &str = "/billium/v1/sellers/seller%3Aone/receivable-commands";

    fn fixture(path: &str, admin: bool) -> (Auth, Request) {
        signed_request(path, admin, NOW, "{}".into())
    }

    fn signed_request(path: &str, admin: bool, ts: i64, body: String) -> (Auth, Request) {
        let host = SigningKey::from_bytes(&[11; 32]);
        let root = SigningKey::from_bytes(&[22; 32]);
        let auth = Auth {
            tenant: "tenant".into(),
            installation: "inst".into(),
            environment: "test".into(),
            trusted_host_keys: Ed25519Verifier::new(HashMap::from([(
                "host".into(),
                host.verifying_key(),
            )])),
            admin_keys: Ed25519Verifier::new(HashMap::from([(
                "admin".into(),
                root.verifying_key(),
            )])),
        };
        let (kid, key) = if admin {
            ("admin", root)
        } else {
            ("host", host)
        };
        let raw=json!({"schema":"billium.request.envelope.v2","kid":kid,"ts":ts,"nonce":"0123456789abcdef",
            "method":"POST","path":path,"tenant":"tenant","installation":"inst","environment":"test",
            "seller_ref":"seller:one","authority_epoch":1,"body_sha256":body_digest(body.as_bytes())}).to_string();
        let sig = sign_json(&Ed25519Signer::new(kid.into(), key), raw.as_bytes()).unwrap();
        let req = Request::post(path)
            .header(WIRE_SIGNATURE_HEADER, sig)
            .header("x-billium-envelope", raw)
            .body(Body::from(body))
            .unwrap();
        (auth, req)
    }

    pub(in crate::adapters) fn signed_write(body: Value) -> Request {
        signed_request(
            SELLER,
            false,
            jiff::Timestamp::now().as_second(),
            body.to_string(),
        )
        .1
    }

    #[test]
    fn rejects_spliced_seller_before_any_database_access() {
        let (auth, req) = fixture(
            "/billium/v1/sellers/seller%3Atwo/receivable-commands",
            false,
        );
        assert!(matches!(
            auth.verify(&req, Some(&"seller:two".into()), NOW),
            Err(Failure(400, "seller_scope_mismatch"))
        ));
        let (auth, mut req) = fixture(SELLER, false);
        req.headers_mut()
            .insert("x-billium-seller-ref", "seller:two".parse().unwrap());
        assert!(matches!(
            auth.verify(&req, Some(&"seller:one".into()), NOW),
            Err(Failure(403, "seller_scope_mismatch"))
        ));
    }

    #[test]
    fn host_key_cannot_register_a_seller() {
        let (auth, req) = fixture(ADMIN, false);
        assert!(matches!(
            auth.verify(&req, None, NOW),
            Err(Failure(403, "admin_key_required"))
        ));
        let (auth, req) = fixture(ADMIN, true);
        assert!(auth.verify(&req, None, NOW).is_ok());
    }

    #[test]
    fn signed_scope_and_timestamp_are_bound_to_the_request() {
        let (auth, mut req) = fixture(SELLER, false);
        let seller = "seller:one".to_owned();
        for offset in [-60, 60] {
            assert!(auth.verify(&req, Some(&seller), NOW + offset).is_ok());
        }
        for offset in [-61, 61] {
            assert!(matches!(
                auth.verify(&req, Some(&seller), NOW + offset),
                Err(Failure(401, "timestamp_expired"))
            ));
        }
        let tampered = req.headers()["x-billium-envelope"]
            .to_str()
            .unwrap()
            .replace("seller:one", "seller:two");
        req.headers_mut()
            .insert("x-billium-envelope", tampered.parse().unwrap());
        assert!(matches!(
            auth.verify(&req, Some(&"seller:two".into()), NOW),
            Err(Failure(401, "invalid_signature"))
        ));
    }
}
