use super::{ProblemCode, Value, decode};
use billium_store_pg::MultiSellerScope;
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Page {
    #[serde(with = "billium_core::decimal_i64")]
    pub after_seq: i64,
    pub limit: usize,
}

pub(in crate::adapters) fn page(input: &Value) -> Result<(i64, usize), ProblemCode> {
    let Page { after_seq, limit } = decode(input.clone())?;
    if after_seq < 0 || !(1..=1000).contains(&limit) {
        return Err(ProblemCode::ValidationInvalid);
    }
    Ok((after_seq, limit))
}

pub(in crate::adapters) fn check_scope(
    scope: &MultiSellerScope,
    row: &Value,
) -> Result<(), ProblemCode> {
    if row["tenant_id"] != scope.tenant_id
        || row["installation_ref"] != scope.installation_ref
        || row["environment"] != scope.environment
        || row["seller_ref"] != scope.seller_ref
    {
        return Err(ProblemCode::AuthDenied);
    }
    Ok(())
}

/// Reject gaps rather than advancing the consumer beyond a missing event.
pub(super) fn validate(
    scope: &MultiSellerScope,
    after: i64,
    limit: usize,
    result: &Value,
) -> Result<(), ProblemCode> {
    let events = result["events"]
        .as_array()
        .filter(|events| events.len() <= limit)
        .ok_or(ProblemCode::LookupUnavailable)?;
    let mut previous = after;
    for event in events {
        check_scope(scope, event)?;
        previous = previous
            .checked_add(1)
            .ok_or(ProblemCode::LookupUnavailable)?;
        let seq: billium_core::DecimalId = decode(event["journal_seq"].clone())?;
        if seq.get() != previous
            || !matches!(
                event["type"].as_str(),
                Some(
                    "invoice.issued"
                        | "credit_note.issued"
                        | "payment.outcome"
                        | "allocation.applied"
                        | "discrepancy.recorded"
                )
            )
        {
            return Err(ProblemCode::LookupUnavailable);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_gaps_foreign_scopes_and_unrelated_events() {
        let scope = MultiSellerScope {
            tenant_id: "t".into(),
            installation_ref: "i".into(),
            environment: "test".into(),
            seller_ref: "s".into(),
        };
        let mut result = json!({"events":[{"tenant_id":"t","installation_ref":"i","environment":"test","seller_ref":"s",
            "journal_seq":"9007199254740993","type":"invoice.issued"}]});
        let after = 9_007_199_254_740_992;
        assert!(validate(&scope, after, 1, &result).is_ok());
        assert!(validate(&scope, after - 1, 1, &result).is_err());
        result["events"][0]["type"] = json!("foreign");
        assert!(validate(&scope, after, 1, &result).is_err());
        result["events"][0]["type"] = json!("payment.outcome");
        result["events"][0]["seller_ref"] = json!("other");
        assert_eq!(
            validate(&scope, after, 1, &result),
            Err(ProblemCode::AuthDenied)
        );
        assert!(page(&json!({"after_seq":0,"limit":1})).is_err());
        assert!(page(&json!({"after_seq":"0","limit":0})).is_err());
    }
}

#[cfg(test)]
mod projection_http {
    use super::super::{Arc, CapabilityFlags, JsonObject, Projections, Session, profile};
    use super::*;
    use crate::{adapters, application::CURRENT_HASH};
    use axum::{Extension, Router, body::Body, extract::Request, http::header};
    use billium_ports::{CommandBus, PortFuture, SemanticQuery};
    use billium_wire::{
        Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, sign_json, verify_json,
    };
    use ed25519_dalek::SigningKey;
    use serde_json::json;
    use std::{
        collections::HashMap,
        error::Error,
        sync::atomic::{AtomicUsize, Ordering},
    };
    use tower::ServiceExt;

    type TestResult<T = ()> = Result<T, Box<dyn Error>>;
    const HASH: &str = "sha256:1795bcd7665d30de73b9591f42dd016f163f29e57a017072ad3829e4516fb8de";
    const DIGEST: &str = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[derive(Clone)]
    struct Grant(MultiSellerScope);
    impl Session for Grant {
        fn scope(&self) -> &MultiSellerScope {
            &self.0
        }
        fn caps(&self) -> CapabilityFlags {
            CapabilityFlags {
                usage: true,
                documents: true,
                receivables: true,
                ..Default::default()
            }
        }
        fn credentials(&self) -> (i64, &str, &str) {
            (7, "host", "0123456789abcdef")
        }
    }

    #[derive(Default)]
    struct Records {
        writes: AtomicUsize,
    }

    impl SemanticQuery<JsonObject> for Records {
        type Context = Grant;
        type Output = JsonObject;
        fn execute<'a>(
            &'a self,
            session: &'a Grant,
            request: JsonObject,
        ) -> PortFuture<'a, JsonObject> {
            Box::pin(async move {
                assert_eq!(session.scope().seller_ref, "school:A");
                let request: Value = request.decode()?;
                let mut row = json!({"tenant_id":"t","installation_ref":"i","environment":"test","seller_ref":"school:A","journal_seq":"4"});
                let query = &request["query"];
                let result = match query.as_str().or_else(|| query["operation"].as_str()) {
                    Some("readHashProfile") => {
                        json!({"profile_id":"2027-01","schema_hash":CURRENT_HASH,"mode":"active"})
                    }
                    Some("verifyLegacyReceipt") => {
                        assert_eq!(request["hash_profile"], profile::LEGACY);
                        assert_eq!(request["schema_hash"], HASH);
                        assert_eq!(request["opaque_digest"], DIGEST);
                        row["hash_profile"] = json!(profile::LEGACY);
                        row["schema_hash"] = json!(HASH);
                        row["opaque_digest"] = json!(DIGEST);
                        row["command_class"] = json!("allocate");
                        row["target_pk"] = json!("entry");
                        json!({"receipt":row})
                    }
                    Some("readWindowSummary") => {
                        if query["input"]["windowRef"] == "foreign" {
                            row["tenant_id"] = json!("other");
                        }
                        row["windowRef"] = json!("window");
                        row["status"] = json!("closed");
                        row["digest"] = json!(DIGEST);
                        row["metricRef"] = json!("ai_credits_overage");
                        row["credits_minor"] = json!("12345");
                        row["tariff"] = json!({"credit_scale":"10000","price_block_size_credits":"10000","price_per_block_minor_rub":"1000000","rounding_mode":"half_up"});
                        row
                    }
                    Some("pullDomainEvents") => {
                        row["type"] = json!("invoice.issued");
                        json!({"events":[row]})
                    }
                    Some("listLegalDocuments") => {
                        assert_eq!(query["input"]["filters"], json!({"documentType":"invoice"}));
                        row["accountRef"] = json!("account");
                        row["documentType"] = json!("invoice");
                        json!({"documents":[row]})
                    }
                    _ => return Err(ProblemCode::ValidationInvalid.into()),
                };
                Ok(JsonObject::encode(&result)?)
            })
        }
    }

    impl CommandBus<JsonObject> for Records {
        type Context = Grant;
        type Receipt = JsonObject;
        fn dispatch<'a>(
            &'a self,
            _: &'a Grant,
            key: &'a str,
            command: JsonObject,
        ) -> PortFuture<'a, JsonObject> {
            Box::pin(async move {
                let body: Value = command.decode()?;
                assert_eq!(key, "key");
                assert_eq!(body["specHash"], CURRENT_HASH);
                self.writes.fetch_add(1, Ordering::Relaxed);
                Ok(JsonObject::encode(
                    &json!({"receipt":{"references":body["references"],
                    "specHash":body["specHash"],"aggregate":body["expectedAggregate"]},"journal_seq":"5"}),
                )?)
            })
        }
    }

    fn router(records: &Arc<Records>) -> Router {
        Projections {
            commands: records.clone(),
            reads: records.clone(),
            signer: Ed25519Signer::new("server".into(), SigningKey::from_bytes(&[8; 32])),
        }
        .router()
    }

    async fn post(app: &Router, action: &str, body: Value, status: u16) -> TestResult<Value> {
        let path = format!("/billium/v1/sellers/school%3AA/{action}");
        let bytes = serde_json::to_vec(&body)?;
        let grant = Grant(MultiSellerScope {
            tenant_id: "t".into(),
            installation_ref: "i".into(),
            environment: "test".into(),
            seller_ref: "school:A".into(),
        });
        let envelope = JsonObject::encode(
            &json!({"schema":"billium.request.envelope.v2","method":"POST","path":path,
            "tenant":"t","installation":"i","environment":"test","seller_ref":"school:A","kid":"host",
            "nonce":"0123456789abcdef","ts":1800000000,"authority_epoch":7,"command_key":body["commandKey"],
            "body_sha256":adapters::envelope_v2_auth::body_digest(&bytes)}),
        )?;
        let req = Request::post(path).body(Body::from(bytes))?;
        let response = app
            .clone()
            .layer(Extension((grant, envelope)))
            .oneshot(req)
            .await?;
        assert_eq!(response.status().as_u16(), status);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            if status >= 400 {
                "application/problem+json"
            } else {
                "application/json"
            }
        );
        let (parts, body) = response.into_parts();
        let bytes = adapters::to_bytes(body, 65536).await?;
        let verifier = Ed25519Verifier::new(HashMap::from([(
            "server".into(),
            SigningKey::from_bytes(&[8; 32]).verifying_key(),
        )]));
        verify_json(
            &verifier,
            parts.headers[WIRE_SIGNATURE_HEADER].to_str()?,
            &bytes,
        )?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    #[tokio::test]
    async fn conflict_and_verification_never_dispatch_a_write() -> TestResult {
        let records = Arc::new(Records::default());
        let app = router(&records);
        let problem = post(&app, "receivable-commands", json!({"specHash":HASH}), 409).await?;
        assert_eq!(problem["code"], "legacy_profile_verify_only");
        let row = post(
            &app,
            "receipts/find-command",
            json!({"query":"verifyLegacyReceipt","opaqueDigest":DIGEST}),
            200,
        )
        .await?;
        assert_eq!(row["receipt"]["schema_hash"], HASH);
        assert_eq!(row["receipt"]["opaque_digest"], DIGEST);
        let mut command = json!({"commandKey":"key","command":{"operation":"reverseAllocation",
            "input":{"legacy_digest":DIGEST,"originalEntryRef":"other"}}});
        post(&app, "receivable-commands", command.clone(), 403).await?;
        assert_eq!(records.writes.load(Ordering::Relaxed), 0);
        command["command"]["input"]["originalEntryRef"] = json!("entry");
        let result = post(&app, "receivable-commands", command, 200).await?;
        assert_eq!(result["receipt"]["specHash"], CURRENT_HASH);
        assert_eq!(
            result["receipt"]["references"],
            json!({"legacy_digest":DIGEST,"profile":"2027-01-legacy-39cf0ef4"})
        );
        assert_eq!(records.writes.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[tokio::test]
    async fn freeze_and_pages_use_the_admitted_seller() -> TestResult {
        let records = Arc::new(Records::default());
        let app = router(&records);
        let freeze = json!({
            "commandKey":"key",
            "command":{"operation":"freezeWindowAggregate","input":{"windowRef":"window"}},
        });
        let result = post(&app, "usage-commands", freeze, 200).await?;
        assert_eq!(
            result["receipt"]["aggregate"],
            json!({"digest":DIGEST,"money":{"minor":"123","currency":"RUB"}})
        );
        let summary = post(
            &app,
            "usage-queries",
            json!({"query":{"operation":"readWindowSummary","input":{"windowRef":"window"}}}),
            200,
        )
        .await?;
        assert_eq!(summary["credits_minor"], "12345");
        post(
            &app,
            "usage-queries",
            json!({"query":{"operation":"readWindowSummary","input":{"windowRef":"foreign"}}}),
            403,
        )
        .await?;
        let events = post(
            &app,
            "events/pull",
            json!({"query":"pullDomainEvents","after_seq":"3","limit":1}),
            200,
        )
        .await?;
        assert_eq!(events["events"][0]["journal_seq"], "4");
        let list = json!({"query":{"operation":"listLegalDocuments","input":{
            "after_seq":"3","limit":1,"accountRef":"account","filters":{"documentType":"invoice"}
        }}});
        let docs = post(&app, "legal-document-queries", list, 200).await?;
        assert_eq!(docs["documents"][0]["accountRef"], "account");
        assert_eq!(records.writes.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[tokio::test]
    async fn signed_single_seller_conflict_uses_problem_media_type() -> TestResult {
        let (host, signer) = adapters::ledger_tests::test_host()?;
        let operations = adapters::HostOperations {
            receivables: true,
            ..Default::default()
        };
        let app = operations.mount(Router::new()).with_state(Arc::new(host));
        let body = json!({
            "schema":"ledger.receivable.command.v1","sellerRef":"seller-a",
            "installationRef":"inst-test","environment":"test","commandKey":"key",
            "command":{"operation":"reverseAllocation","input":{"specHash":HASH}}
        })
        .to_string();
        let request = Request::post("/billium/v1/sellers/seller-a/receivable-commands")
            .header(header::CONTENT_TYPE, "application/json")
            .header(WIRE_SIGNATURE_HEADER, sign_json(&signer, body.as_bytes())?)
            .body(Body::from(body))?;
        let response = app.oneshot(request).await?;
        assert_eq!(response.status(), 409);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/problem+json"
        );
        let bytes = adapters::to_bytes(response.into_body(), 65536).await?;
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes)?["code"],
            "legacy_profile_verify_only"
        );
        Ok(())
    }
}
