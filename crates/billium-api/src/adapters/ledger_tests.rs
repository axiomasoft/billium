use super::*;
use axum::body::Body;
use billium_platform::ObservationGrant;
use billium_store_pg::{FinancialContext, ObservationContext, TenantScope};
use billium_wire::{Ed25519Signer, Ed25519Verifier};
use ed25519_dalek::SigningKey;
use std::{collections::HashMap, error::Error};
use tower::ServiceExt;

#[path = "../../tests/support/signed_request.rs"]
mod signed_request;
#[path = "../../../billium-store-pg/tests/support/mod.rs"]
mod support;

const SCOPE: (&str, &str, &str, &str) = (support::TENANT, "inst-test", "seller-a", "test");

pub(super) fn signed_post(
    signer: &Ed25519Signer,
    path: &str,
    input: &str,
    key: Option<&str>,
) -> Result<Request, Box<dyn Error>> {
    let mut request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(input.to_owned()))?;
    request.headers_mut().extend(signed_request::headers(
        signer,
        SCOPE,
        "POST",
        path,
        input.as_bytes(),
        key,
    )?);
    Ok(request)
}

pub(super) async fn test_host() -> Result<(LedgerHost, Ed25519Signer), Box<dyn Error>> {
    static FIXTURE: tokio::sync::OnceCell<support::Fixture> = tokio::sync::OnceCell::const_new();
    let fixture = FIXTURE
        .get_or_try_init(|| async {
            support::Fixture::install(billium_testkit::TestPg19::shared()?).await
        })
        .await?;
    let (_, store) = fixture.connect().await?;
    let key = SigningKey::from_bytes(&[7; 32]);
    let verifier = Ed25519Verifier::new(HashMap::from([("client".into(), key.verifying_key())]));
    let signer = Ed25519Signer::new("client".into(), key);
    let host = LedgerHost {
        store,
        context: ObservationContext {
            financial: FinancialContext {
                scope: TenantScope::new(SCOPE.0, SCOPE.1, SCOPE.2, SCOPE.3)?,
                session: None,
            },
            grant: ObservationGrant {
                channel: "payment.observation".into(),
                source: billium_platform::EMBEDDED_PROFILE.into(),
                lineage: "L1".into(),
                partition: "part-1".into(),
                origin: None,
            },
        },
        signer: Ed25519Signer::new("server".into(), SigningKey::from_bytes(&[8; 32])),
        verifier,
    };
    Ok((host, signer))
}

#[tokio::test]
async fn read_render_uses_the_scoped_document_selector() -> Result<(), Box<dyn Error>> {
    use billium_core::{DecimalId, UtcTimestamp};
    use billium_documents::{ReadRender, ReadRenderResult, ReadyRender, StoredBlob};
    use billium_ports::{PortFuture, SemanticQuery};

    struct RecordedRender;
    impl SemanticQuery<ReadRender> for RecordedRender {
        type Context = TenantScope;
        type Output = Option<ReadRenderResult>;

        fn execute<'a>(
            &'a self,
            scope: &'a TenantScope,
            query: ReadRender,
        ) -> PortFuture<'a, Self::Output> {
            Box::pin(async move {
                assert_eq!(scope.parts().2, "seller-a");
                let selector = query.selector;
                assert_eq!(selector.template_id, "default");
                assert_eq!(selector.locale, "en-US");
                let ttl = selector.ttl_seconds.map_or(300, DecimalId::get);
                assert!(matches!(ttl, 120 | 300));
                let expires_at = query
                    .at
                    .inner()
                    .checked_add(std::time::Duration::from_secs(u64::try_from(ttl).unwrap()))
                    .unwrap();
                let expires_at: UtcTimestamp = format!("{expires_at:.6}").parse().unwrap();
                let blob_ref = PrefixedUlid::from_parts("blb", 0, 0, 1).unwrap();
                Ok(Some(ReadRenderResult {
                    temporary_url: format!("https://storage.local/read/{blob_ref}"),
                    expires_at,
                    render: ReadyRender {
                        legal_document_ref: selector.document_ref,
                        render_request_ref: PrefixedUlid::from_parts("rnd", 0, 0, 1).unwrap(),
                        render_key_digest: "render-key".into(),
                        blob: StoredBlob {
                            blob_ref,
                            output_digest: "sha256:c5c2e8be6ad0825a56ded1f1a153ceaf11dc060ab44b120a94406a08207babc2".into(),
                            content_type: "application/pdf".into(),
                            byte_size: DecimalId::new(16).unwrap(),
                        },
                    },
                }))
            })
        }
    }

    let (host, signer) = test_host().await?;
    let verifier = Ed25519Verifier::new(HashMap::from([(
        "server".into(),
        SigningKey::from_bytes(&[8; 32]).verifying_key(),
    )]));
    let reader: Arc<documents::RenderReader> = Arc::new(RecordedRender);
    let app = ledger_routes(HttpProfile::LedgerOnly)
        .layer(Extension(reader))
        .with_state(Arc::new(host));
    let input: Value = serde_json::from_str(include_str!(
        "../../../../conformance/clients/read-render.json"
    ))?;
    let mut changed = input.clone();
    changed["selector"]["locale"] = json!("ru-RU");
    let mut tampered = signed_post(
        &signer,
        "/billium/v1/sellers/seller-a/queries",
        &input.to_string(),
        None,
    )?;
    *tampered.body_mut() = Body::from(serde_json::to_vec(&changed)?);
    let denied = app.clone().oneshot(tampered).await?;
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let sig = denied.headers()[WIRE_SIGNATURE_HEADER].to_str()?.to_owned();
    let body = to_bytes(denied.into_body(), BODY_LIMIT).await?;
    let (_, document) = verify_json(&verifier, &sig, &body)?;
    let problem: Value = document.decode()?;
    assert_eq!(problem["code"], "billium.auth.unauthenticated");
    assert!(problem.get("result").is_none());
    let mut defaults = input.clone();
    defaults["selector"]
        .as_object_mut()
        .unwrap()
        .remove("ttlSeconds");
    let mut padded = input.clone();
    padded["selector"]["ttlSeconds"] = json!("0120");
    let mut alias = input.clone();
    alias["selector"] = json!({"legalDocumentRef":input["selector"]["documentRef"]});
    let mut numeric = input.clone();
    numeric["selector"]["ttlSeconds"] = json!(120);
    let path = "/billium/v1/sellers";
    for (seller, input, status) in [
        ("seller-a", input.clone(), 200),
        ("seller-a", defaults, 200),
        ("seller-a", numeric, 400),
        ("seller-a", padded, 400),
        ("seller-a", alias, 400),
        ("another-seller", input, 403),
    ] {
        let input = input.to_string();
        let req = signed_post(&signer, &format!("{path}/{seller}/queries"), &input, None)?;
        let result = app.clone().oneshot(req).await?;
        let actual_status = result.status().as_u16();
        assert_eq!(result.headers()[header::CACHE_CONTROL], "no-store");
        let sig = result.headers()[WIRE_SIGNATURE_HEADER].to_str()?.to_owned();
        let bytes = to_bytes(result.into_body(), BODY_LIMIT).await?;
        let (_, doc) = verify_json(&verifier, &sig, &bytes)?;
        let result: Value = doc.decode()?;
        assert_eq!(actual_status, status, "input: {input}; response: {result}");
        if status == 200 {
            assert_eq!(result["schema"], "documents.render.read.v1");
            assert_eq!(
                result["result"]["blobRef"],
                "blb_00000000000000000000000001"
            );
            assert_eq!(
                result["result"]["temporaryUrl"],
                "https://storage.local/read/blb_00000000000000000000000001"
            );
            assert_eq!(result["result"]["byteSize"], "16");
            let _: UtcTimestamp = serde_json::from_value(result["result"]["expiresAt"].clone())?;
        } else {
            assert_eq!(
                result["code"],
                if status == 403 {
                    "billium.auth.denied"
                } else {
                    "billium.validation.invalid"
                }
            );
            assert!(result.get("result").is_none());
        }
    }
    Ok(())
}

#[tokio::test]
async fn signed_requests_bind_route_and_idempotency_headers() -> Result<(), Box<dyn Error>> {
    let (host, signer) = test_host().await?;
    let headers = signed_request::headers(
        &signer,
        SCOPE,
        "GET",
        "/billium/live",
        br#"{"method":"GET","path":"/billium/live"}"#,
        None,
    )?;
    let bindings = ledger_bindings(host.store.clone())?;
    let app = router_with_host_spi(
        host,
        HttpProfile::LedgerOnly,
        bindings,
        HostOperations::default(),
        HostSpi::default(),
    )?;
    for (path, expected) in [
        ("/billium/ready", 401),
        ("/billium/live", 200),
        ("/billium/live", 401),
    ] {
        let mut request = Request::get(path).body(Body::empty())?;
        request.headers_mut().extend(headers.clone());
        assert_eq!(
            app.clone().oneshot(request).await?.status().as_u16(),
            expected
        );
    }
    let path = "/billium/v1/sellers/seller-a/allocations/reallocate";
    let command = json!({
        "schema":"allocation.reallocate.v1",
        "installationRef":"inst-test","environment":"test","sellerRef":"seller-a",
        "commandKey":"36a2d625-aa39-426d-92d4-0f76e6b36595",
        "paymentRef":"payment-1","policyVersion":"refund/1","mode":"reversal",
    })
    .to_string();
    for (target, key, expected) in [
        (path.to_owned(), "wrong", 400),
        (path.replace("seller-a", "other"), "wrong", 403),
        (
            path.replace("allocations/reallocate", "payments/execute"),
            "wrong",
            404,
        ),
    ] {
        let request = signed_post(&signer, &target, &command, Some(key))?;
        assert_eq!(
            app.clone().oneshot(request).await?.status().as_u16(),
            expected
        );
    }
    for header in [WIRE_SIGNATURE_HEADER, "idempotency-key"] {
        let mut request = signed_post(
            &signer,
            path,
            &command,
            Some("36a2d625-aa39-426d-92d4-0f76e6b36595"),
        )?;
        let duplicate = request.headers()[header].clone();
        request.headers_mut().append(header, duplicate);
        assert_eq!(
            app.clone().oneshot(request).await?.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let incompatible = command.replace("allocation.reallocate.v1", "allocation.reallocate.v9");
    let request = signed_post(&signer, path, &incompatible, None)?;
    let response = app.oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = to_bytes(response.into_body(), BODY_LIMIT).await?;
    let problem: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(problem["code"], "billium.schema.unsupported");
    Ok(())
}

#[tokio::test]
async fn signed_problem_responses_match_the_pinned_catalog() -> Result<(), Box<dyn Error>> {
    let (host, _) = test_host().await?;
    let verifier = Ed25519Verifier::new(HashMap::from([(
        "server".into(),
        SigningKey::from_bytes(&[8; 32]).verifying_key(),
    )]));
    let catalog: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../contracts/reference/billium/specs/versions/0.3.0/problem-codes.json"
    ))?;
    let contract: Value = serde_json::from_str(include_str!(
        "../../../../contracts/reference/billium/specs/server/openapi.v1.json"
    ))?;
    assert_eq!(catalog.len(), 31);
    for entry in &catalog {
        let code: ProblemCode = serde_json::from_value(entry["code"].clone())?;
        let expected = if code == ProblemCode::ReferenceUnknown {
            catalog
                .iter()
                .find(|row| row["code"] == "billium.auth.denied")
                .unwrap()
        } else {
            entry
        };
        let response = signed_response(&host, Err(code.into()));
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/problem+json"
        );
        let status = response.status().as_u16();
        let signature = response.headers()[WIRE_SIGNATURE_HEADER]
            .to_str()?
            .to_owned();
        let bytes = to_bytes(response.into_body(), BODY_LIMIT).await?;
        let (_, document) = verify_json(&verifier, &signature, &bytes)?;
        let body: Value = document.decode()?;
        for key in ["code", "retryable", "sameKey", "category", "receipt"] {
            assert_eq!(body[key], expected[key], "{code} {key}");
        }
        assert_eq!(body["status"], status);
        assert_eq!(
            contract["x-billium-problem-http"][body["code"].as_str().unwrap()],
            status
        );
    }
    Ok(())
}
