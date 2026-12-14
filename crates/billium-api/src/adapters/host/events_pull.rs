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
