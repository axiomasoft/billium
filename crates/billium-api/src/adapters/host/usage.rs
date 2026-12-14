use super::{ProblemCode, Value, json};
use billium_core::{RoundingMode, div_rounded, scan_json_strict};
use billium_platform::valid_reference;
use serde::Deserialize;

const INVALID: ProblemCode = ProblemCode::ValidationInvalid;

#[derive(Deserialize)]
struct Tariff {
    #[serde(with = "billium_core::decimal_i64")]
    credit_scale: i64,
    #[serde(with = "billium_core::decimal_i64")]
    price_block_size_credits: i64,
    #[serde(with = "billium_core::decimal_i64")]
    price_per_block_minor_rub: i64,
    rounding_mode: String,
}

impl Tariff {
    fn freeze(&self, credits_minor: i64) -> Result<i64, ProblemCode> {
        if self.rounding_mode != "half_up"
            || credits_minor < 0
            || self.price_per_block_minor_rub < 0
            || self.credit_scale <= 0
            || self.price_block_size_credits <= 0
        {
            return Err(INVALID);
        }
        let num = i128::from(credits_minor) * i128::from(self.price_per_block_minor_rub);
        let den = i128::from(self.credit_scale) * i128::from(self.price_block_size_credits);
        let rounded = div_rounded(num, den, RoundingMode::HalfUp).map_err(|_| INVALID)?;
        i64::try_from(rounded).map_err(|_| INVALID)
    }
}

fn reference(input: &Value, key: &str) -> Result<(), ProblemCode> {
    input[key]
        .as_str()
        .filter(|s| valid_reference(s))
        .map(|_| ())
        .ok_or(INVALID)
}

fn valid_value(value: &Value) -> bool {
    match value["kind"].as_str() {
        Some("count") => value["quantity"] == "1",
        Some("decimal") => value["quantity"].as_str().is_some_and(|s| {
            let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
            !whole.is_empty()
                && whole.bytes().all(|b| b.is_ascii_digit())
                && !s.ends_with('.')
                && fraction.len() <= 9
                && fraction.bytes().all(|b| b.is_ascii_digit())
        }),
        Some("members") => value["members"].as_array().is_some_and(|m| {
            !m.is_empty() && m.iter().all(|r| r.as_str().is_some_and(valid_reference))
        }),
        _ => false,
    }
}

fn fact(seller: &str, input: &Value, correction: bool) -> Result<(), ProblemCode> {
    if input["sellerRef"] != seller {
        return Err(ProblemCode::AuthDenied);
    }
    for key in ["metricRef", "metricVersion", "factId", "source", "unit"] {
        reference(input, key)?;
    }
    let revision = input["revision"]
        .as_i64()
        .filter(|&v| v > 0)
        .ok_or(INVALID)?;
    if input["schema"] != "usage.fact.v2"
        || (revision > 1) != correction
        || input["correction"].is_null() == correction
        || (correction && input["correction"]["supersedesRevision"] != revision - 1)
        || !valid_value(&input["value"])
    {
        return Err(INVALID);
    }
    if correction {
        reference(&input["correction"], "correctionRef")?;
        reference(&input["correction"], "originalFactDigest")?;
    }
    let digest = scan_json_strict(input.to_string().as_bytes())
        .and_then(|d| d.envelope_digest("digest"))
        .map_err(|_| INVALID)?;
    if input["digest"] != digest {
        return Err(INVALID);
    }
    Ok(())
}

pub(super) fn validate(seller: &str, operation: &str, input: &Value) -> Result<(), ProblemCode> {
    match operation {
        "registerMetric" => {
            reference(input, "metricRef")?;
            reference(input, "metricVersion")?;
            reference(input, "unit")
        }
        "ingestUsageFacts" => {
            let facts = input
                .as_array()
                .filter(|facts| !facts.is_empty())
                .ok_or(INVALID)?;
            facts.iter().try_for_each(|f| fact(seller, f, false))
        }
        "correctUsageFact" => fact(seller, input, true),
        "closeUsageWindow" | "freezeWindowAggregate" | "readWindowSummary" => {
            reference(input, "windowRef")
        }
        _ => Err(ProblemCode::SchemaUnsupported),
    }
}

pub(super) fn freeze_basis(
    scope: &billium_store_pg::MultiSellerScope,
    input: &Value,
    mut summary: Value,
) -> Result<Value, ProblemCode> {
    super::events_pull::check_scope(scope, &summary)?;
    if summary["windowRef"] != input["windowRef"]
        || !matches!(summary["status"].as_str(), Some("closed" | "frozen"))
    {
        return Err(ProblemCode::UsageConflict);
    }
    reference(&summary, "metricRef")?;
    reference(&summary, "digest")?;
    freeze(&mut summary)?;
    Ok(json!({"digest":summary["digest"],"money":summary["money"]}))
}

/// Price the authoritative aggregate only. Never round individual contributions.
fn freeze(receipt: &mut Value) -> Result<(), ProblemCode> {
    #[derive(Deserialize)]
    struct Aggregate {
        #[serde(with = "billium_core::decimal_i64")]
        credits_minor: i64,
        tariff: Tariff,
    }
    if receipt["metricRef"] == "ai_credits_overage" {
        let aggregate: Aggregate = super::decode(receipt.clone())?;
        let amount = aggregate.tariff.freeze(aggregate.credits_minor)?;
        receipt["money"] = json!({"minor":amount.to_string(),"currency":"RUB"});
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn revision_is_bound_to_seller_and_predecessor() -> Result<(), ProblemCode> {
        let mut correction = json!({
            "schema":"usage.fact.v2","sellerRef":"s","source":"meter","factId":"fact",
            "metricRef":"ai_credits_overage","metricVersion":"v1","unit":"credit","revision":2,
            "value":{"kind":"decimal","quantity":"1.0000"},
            "correction":{"supersedesRevision":1,"correctionRef":"replace","originalFactDigest":format!("sha256:{}","a".repeat(64))}
        });
        correction = crate::application::digest(correction)?;
        validate("s", "correctUsageFact", &correction)?;
        assert_eq!(
            validate("other", "correctUsageFact", &correction),
            Err(ProblemCode::AuthDenied)
        );
        assert!(validate("s", "ingestUsageFacts", &json!([correction])).is_err());
        correction["value"]["quantity"] = json!("2.0000");
        assert!(validate("s", "correctUsageFact", &correction).is_err());
        correction["correction"]["supersedesRevision"] = json!(0);
        assert!(
            validate(
                "s",
                "correctUsageFact",
                &crate::application::digest(correction)?
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn rounds_only_at_freeze_including_replacement_and_tie() {
        for (credits, expected) in [
            ("12345", "123"),
            ("10000", "100"),
            ("12350", "124"),
            ("0", "0"),
        ] {
            let mut receipt = json!({"metricRef":"ai_credits_overage","credits_minor":credits,
                "tariff":{"credit_scale":"10000","price_block_size_credits":"10000",
                "price_per_block_minor_rub":"1000000","rounding_mode":"half_up"}});
            assert!(freeze(&mut receipt).is_ok());
            assert_eq!(receipt["money"], json!({"currency":"RUB","minor":expected}));
            receipt["tariff"]["credit_scale"] = json!("0");
            assert!(freeze(&mut receipt).is_err());
        }
    }
}
