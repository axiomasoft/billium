use super::{DynamicResult, ProblemCode, ScopedTx, Value, decode, json, stream_key};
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

pub(in crate::adapters) fn event(
    scope: &MultiSellerScope,
    op: &str,
    result: &Value,
) -> Option<Value> {
    let kind = match op {
        "issueInvoiceForObligation" => "invoice.issued",
        "issueCreditNote" => "credit_note.issued",
        "allocate" => "allocation.applied",
        "recordDiscrepancy" => "discrepancy.recorded",
        "receiveObservation" | "completeHostTask" if result["corroborated"] == false => {
            "payment.outcome"
        }
        _ => return None,
    };
    let mut row = super::scoped(scope);
    row["type"] = kind.into();
    row["payload"] = result.clone();
    Some(row)
}

fn stored(raw: &str) -> Result<Value, ProblemCode> {
    serde_json::from_str(raw).map_err(|_| ProblemCode::LookupUnavailable)
}

pub(super) async fn watermark(
    tx: &mut ScopedTx<'_>,
    scope: &MultiSellerScope,
    cause: &str,
) -> DynamicResult<i64> {
    let Some(raw) = tx.event_rows(cause, 0, 1, true).await?.pop() else {
        return Ok(0);
    };
    let tail = stored(&raw)?;
    check_scope(scope, &tail)?;
    let seq: billium_core::DecimalId =
        decode(tail["journal_seq"].clone()).map_err(|_| ProblemCode::LookupUnavailable)?;
    Ok(seq.get())
}

pub(in crate::adapters) async fn read(
    tx: &mut ScopedTx<'_>,
    scope: &MultiSellerScope,
    (after, limit): (i64, usize),
) -> DynamicResult<Value> {
    let cause = stream_key(scope, "events")?;
    let head = watermark(tx, scope, &cause).await?;
    let count = (head - after).clamp(
        0,
        i64::try_from(limit).map_err(|_| ProblemCode::ValidationInvalid)?,
    );
    let mut events = Vec::new();
    if count > 0 {
        let trailing = head - after - count;
        for raw in tx
            .event_rows(&cause, after.min(trailing), count, trailing < after)
            .await?
        {
            events.push(stored(&raw)?);
        }
    }
    Ok(pull(scope, events, (after, limit), head)?)
}

fn pull(
    scope: &MultiSellerScope,
    events: Vec<Value>,
    (after, limit): (i64, usize),
    head: i64,
) -> Result<Value, ProblemCode> {
    if events.len()
        != usize::try_from((head - after).max(0))
            .unwrap_or(usize::MAX)
            .min(limit)
    {
        return Err(ProblemCode::LookupUnavailable);
    }
    let result = json!({"events":events,"journal_seq":head.to_string()});
    validate(scope, after, limit, &result)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn event_page_retains_its_persisted_cursor_and_skips_corroboration() -> Result<(), ProblemCode>
    {
        let scope = MultiSellerScope {
            tenant_id: "t".into(),
            installation_ref: "i".into(),
            environment: "test".into(),
            seller_ref: "s".into(),
        };
        let mut rows = Vec::new();
        for op in [
            "issueInvoiceForObligation",
            "issueCreditNote",
            "receiveObservation",
            "allocate",
            "recordDiscrepancy",
        ] {
            let mut item = event(&scope, op, &json!({"corroborated":false}))
                .ok_or(ProblemCode::ValidationInvalid)?;
            item["journal_seq"] = (rows.len() + 1).to_string().into();
            rows.push(item);
        }
        let page = pull(&scope, rows[1..3].to_vec(), (1, 2), 5)?;
        assert_eq!(page["journal_seq"], "5");
        assert_eq!(page["events"][0]["type"], "credit_note.issued");
        assert_eq!(page["events"][1]["type"], "payment.outcome");
        assert_eq!(page["events"][1]["journal_seq"], "3");
        assert!(pull(&scope, Vec::new(), (1, 2), 5).is_err());
        rows.remove(2);
        assert!(pull(&scope, rows[1..3].to_vec(), (1, 2), 5).is_err());
        assert!(event(&scope, "receiveObservation", &json!({"corroborated":true})).is_none());
        Ok(())
    }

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
    use crate::{LedgerHost, adapters};
    use adapters::{BODY_LIMIT, to_bytes};
    use axum::{Router, body::Body, extract::Request, http::header};
    use billium_import::legacy_39cf0ef4::SCHEMA_HASH as HASH;
    use billium_store_pg::{
        CapabilityFlags,
        multiseller::{Registry, Store},
    };
    use billium_wire::{Ed25519Signer, Ed25519Verifier, verify_json};
    use billium_wire::{WIRE_SIGNATURE_HEADER, sign_json};
    use ed25519_dalek::SigningKey;
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::{error::Error, sync::Arc};
    use tower::ServiceExt;
    type TestResult = Result<(), Box<dyn Error>>;

    #[tokio::test]
    async fn signed_single_seller_conflict_uses_problem_media_type() -> TestResult {
        let (host, signer) = adapters::ledger_tests::test_host()?;
        let operations = adapters::HostOperations {
            receivables: true,
            ..Default::default()
        };
        let app = operations.mount(Router::new()).with_state(Arc::new(host));
        for root in [false, true] {
            let mut body = json!({
                "schema":"ledger.receivable.command.v1","sellerRef":"seller-a",
                "installationRef":"inst-test","environment":"test","commandKey":"key",
                "command":{"operation":"reverseAllocation","input":{"specHash":HASH}}
            });
            if root {
                body["specHash"] = body["command"]["input"]["specHash"].take();
                body["command"]["input"] = json!({});
            }
            let body = body.to_string();
            let request = Request::post("/billium/v1/sellers/seller-a/receivable-commands")
                .header(header::CONTENT_TYPE, "application/json")
                .header(WIRE_SIGNATURE_HEADER, sign_json(&signer, body.as_bytes())?)
                .body(Body::from(body))?;
            let response = app.clone().oneshot(request).await?;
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
        }
        Ok(())
    }
    #[tokio::test]
    async fn dynamic_routes_authenticate_and_reject_legacy_writes_before_checkout()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let host = SigningKey::from_bytes(&[11; 32]);
        let keys = Ed25519Verifier::new(HashMap::from([("host".into(), host.verifying_key())]));
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/billium")?;
        let key = SigningKey::from_bytes(&[8; 32]);
        let verifier =
            Ed25519Verifier::new(HashMap::from([("server".into(), key.verifying_key())]));
        let app = LedgerHost::dynamic_router(
            ("tenant".into(), "inst".into(), "test".into()),
            (keys, Ed25519Verifier::new(HashMap::new())),
            Ed25519Signer::new("server".into(), key),
            Registry::new(pool.clone()),
            Store::new(pool.clone()),
            CapabilityFlags::default(),
            10,
        );
        for action in [
            "usage-queries",
            "legal-document-queries",
            "events/pull",
            "receipts/find-command",
            "usage-commands",
        ] {
            let path = format!("/billium/v1/sellers/seller%3Aone/{action}");
            let req = Request::post(&path).body(Body::empty())?;
            let response = app.clone().oneshot(req).await?;
            assert_eq!(response.status(), 401, "{action}");
        }
        for body in [
            json!({"specHash":HASH}),
            json!({"command":{"specHash":HASH}}),
            json!({"commandKey":"issue","command":{"operation":"issueInvoiceForObligation","input":{"specHash":HASH}}}),
        ] {
            let req = adapters::envelope_v2_auth::tests::signed_write(body);
            let response = app.clone().oneshot(req).await?;
            assert_eq!(response.status(), 409);
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "application/problem+json"
            );
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let (parts, body) = response.into_parts();
            let bytes = to_bytes(body, BODY_LIMIT).await?;
            let (_, doc) = verify_json(
                &verifier,
                parts.headers[WIRE_SIGNATURE_HEADER].to_str()?,
                &bytes,
            )?;
            assert_eq!(doc.decode::<Value>()?["code"], "legacy_profile_verify_only");
        }
        assert_eq!(pool.size(), 0);
        Ok(())
    }
}
