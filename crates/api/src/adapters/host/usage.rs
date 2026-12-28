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
    fn validate(&self) -> Result<(), ProblemCode> {
        if self.rounding_mode != "half_up"
            || self.price_per_block_minor_rub < 0
            || self.credit_scale <= 0
            || self.price_block_size_credits <= 0
        {
            return Err(INVALID);
        }
        Ok(())
    }

    fn freeze(&self, credits_minor: i64) -> Result<i64, ProblemCode> {
        self.validate()?;
        if credits_minor < 0 {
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

pub(in crate::adapters) fn validate(
    seller: &str,
    operation: &str,
    input: &Value,
) -> Result<(), ProblemCode> {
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

use billium_store_pg::MultiSellerScope;

fn minor(quantity: &Value, scale: i64) -> Result<i64, ProblemCode> {
    let text = quantity.as_str().ok_or(INVALID)?;
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    let denominator = 10_i128
        .checked_pow(u32::try_from(frac.len()).map_err(|_| INVALID)?)
        .ok_or(INVALID)?;
    let digits = format!("{whole}{frac}")
        .parse::<i128>()
        .map_err(|_| INVALID)?;
    let value = digits.checked_mul(i128::from(scale)).ok_or(INVALID)?;
    if scale <= 0 || value < 0 || value % denominator != 0 {
        return Err(INVALID);
    }
    i64::try_from(value / denominator).map_err(|_| INVALID)
}

fn metric_matches(a: &Value, b: &Value) -> bool {
    a["metricRef"] == b["metricRef"] && a["metricVersion"] == b["metricVersion"]
}

fn registration<'a>(rows: &'a [Value], input: &Value) -> Option<&'a Value> {
    rows.iter()
        .find(|r| r["operation"] == "registerMetric" && metric_matches(&r["input"], input))
        .map(|r| &r["input"])
}

fn facts(rows: &[Value]) -> impl Iterator<Item = &Value> {
    rows.iter().flat_map(|r| match r["operation"].as_str() {
        Some("ingestUsageFacts") => r["input"].as_array().map_or(&[][..], Vec::as_slice),
        Some("correctUsageFact") => std::slice::from_ref(&r["input"]),
        _ => &[],
    })
}

pub(in crate::adapters) fn summary<'a>(rows: &'a [Value], input: &Value) -> Option<&'a Value> {
    rows.iter()
        .rev()
        .map(|r| &r["summary"])
        .find(|s| s["windowRef"] == input["windowRef"])
}

fn check_fact(rows: &[Value], fact: &Value) -> Result<(), ProblemCode> {
    let metric = registration(rows, fact).ok_or(ProblemCode::ReferenceUnknown)?;
    if metric["unit"] != fact["unit"] {
        return Err(INVALID);
    }
    let prior = facts(rows)
        .filter(|f| f["source"] == fact["source"] && f["factId"] == fact["factId"])
        .last();
    match prior {
        None if fact["revision"] == 1 => Ok(()),
        Some(p)
            if p["digest"] == fact["correction"]["originalFactDigest"]
                && p["revision"] == fact["correction"]["supersedesRevision"]
                && metric_matches(p, fact)
                && p["windowRef"] == fact["windowRef"]
                && p["interval"] == fact["interval"] =>
        {
            Ok(())
        }
        _ => Err(ProblemCode::UsageConflict),
    }
}

fn close(scope: &MultiSellerScope, rows: &[Value], input: &Value) -> Result<Value, ProblemCode> {
    let metric = registration(rows, input).ok_or(ProblemCode::ReferenceUnknown)?;
    let mut latest = std::collections::BTreeMap::new();
    for f in facts(rows).filter(|f| metric_matches(f, input)) {
        if f["windowRef"] == input["windowRef"]
            || (f["windowRef"].is_null()
                && input["interval"].is_object()
                && f["interval"] == input["interval"])
        {
            latest.insert((f["source"].as_str(), f["factId"].as_str()), f);
        }
    }
    let mut result = super::scoped(scope);
    result["metricRef"] = metric["metricRef"].clone();
    result["metricVersion"] = metric["metricVersion"].clone();
    result["windowRef"] = input["windowRef"].clone();
    result["status"] = json!("closed");
    result["interval"] = input["interval"].clone();
    result["factDigests"] = json!(latest.values().map(|f| &f["digest"]).collect::<Vec<_>>());
    if metric["metricRef"] == "ai_credits_overage" {
        let tariff: Tariff = super::decode(metric["tariff"].clone())?;
        let credits = latest.values().try_fold(0_i64, |sum, f| {
            let value = minor(&f["value"]["quantity"], tariff.credit_scale)?;
            sum.checked_add(value).ok_or(INVALID)
        })?;
        result["credits_minor"] = credits.to_string().into();
        result["tariff"] = metric["tariff"].clone();
    } else {
        result["values"] = json!(latest.values().map(|f| &f["value"]).collect::<Vec<_>>());
    }
    crate::application::digest(result)
}

pub(in crate::adapters) fn apply(
    scope: &MultiSellerScope,
    rows: &[Value],
    operation: &str,
    input: &Value,
) -> Result<(Value, Value), ProblemCode> {
    validate(&scope.seller_ref, operation, input)?;
    let mut row = super::scoped(scope);
    row["operation"] = operation.into();
    row["input"] = input.clone();
    let mut receipt = json!({"operation":operation,"specHash":crate::application::CURRENT_HASH});
    match operation {
        "registerMetric" => {
            if registration(rows, input).is_some() {
                return Err(ProblemCode::UsageConflict);
            }
            if input["metricRef"] == "ai_credits_overage" {
                let tariff: Tariff = super::decode(input["tariff"].clone())?;
                tariff.validate()?;
            }
        }
        "ingestUsageFacts" => {
            let mut ids = std::collections::BTreeSet::new();
            for f in input.as_array().ok_or(INVALID)? {
                check_fact(rows, f)?;
                if !ids.insert((f["source"].as_str(), f["factId"].as_str())) {
                    return Err(ProblemCode::UsageConflict);
                }
            }
        }
        "correctUsageFact" => check_fact(rows, input)?,
        "closeUsageWindow" => {
            let closed = close(scope, rows, input)?;
            if let Some(old) = summary(rows, input)
                && (!metric_matches(old, input) || old["factDigests"] == closed["factDigests"])
            {
                return Err(ProblemCode::UsageConflict);
            }
            receipt["digest"] = closed["digest"].clone();
            row["summary"] = closed;
        }
        "freezeWindowAggregate" => {
            let mut basis = summary(rows, input)
                .ok_or(ProblemCode::ReferenceUnknown)?
                .clone();
            if basis["status"] != "closed"
                || close(scope, rows, &basis)?["digest"] != basis["digest"]
            {
                return Err(ProblemCode::UsageConflict);
            }
            let aggregate = freeze_basis(scope, input, basis.clone())?;
            basis["status"] = json!("frozen");
            basis["money"] = aggregate["money"].clone();
            row["summary"] = crate::application::digest(basis)?;
            receipt["aggregate"] = aggregate;
        }
        _ => return Err(INVALID),
    }
    Ok((row, json!({"receipt":receipt})))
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
    fn seller_window_prices_only_the_latest_revision() -> Result<(), ProblemCode> {
        let scope = MultiSellerScope {
            tenant_id: "t".into(),
            installation_ref: "i".into(),
            environment: "test".into(),
            seller_ref: "s".into(),
        };
        let metric = json!({"metricRef":"ai_credits_overage","metricVersion":"v1","unit":"credit",
            "tariff":{"credit_scale":"10000","price_block_size_credits":"10000","price_per_block_minor_rub":"1000000","rounding_mode":"half_up"}});
        let mut rows = vec![apply(&scope, &[], "registerMetric", &metric)?.0];
        let window = json!({"windowRef":"w","metricRef":"ai_credits_overage","metricVersion":"v1"});
        let mut fact = crate::application::digest(json!({
            "schema":"usage.fact.v2","sellerRef":"s","source":"meter","factId":"fact",
            "metricRef":"ai_credits_overage","metricVersion":"v1","unit":"credit","revision":1,
            "windowRef":"w","value":{"kind":"decimal","quantity":"1.2345"}
        }))?;
        for (op, expected) in [("ingestUsageFacts", "123"), ("correctUsageFact", "100")] {
            let input = if op == "ingestUsageFacts" {
                json!([fact])
            } else {
                fact.clone()
            };
            rows.push(apply(&scope, &rows, op, &input)?.0);
            assert!(apply(&scope, &rows, op, &input).is_err());
            rows.push(apply(&scope, &rows, "closeUsageWindow", &window)?.0);
            let (frozen, result) = apply(&scope, &rows, "freezeWindowAggregate", &window)?;
            assert_eq!(
                result["receipt"]["aggregate"]["money"],
                json!({"minor":expected,"currency":"RUB"})
            );
            rows.push(frozen);
            assert!(apply(&scope, &rows, "freezeWindowAggregate", &window).is_err());
            assert_eq!(summary(&rows, &window).ok_or(INVALID)?["status"], "frozen");
            fact["revision"] = json!(2);
            fact["correction"] = json!({"correctionRef":"replace","supersedesRevision":1,"originalFactDigest":fact["digest"]});
            fact["value"]["quantity"] = json!("1.0000");
            fact = crate::application::digest(fact)?;
        }
        assert!(minor(&json!("0.00001"), 10_000).is_err());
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
