//! Shared fixtures and helpers for H12 balance sign diagnostics.
use billium_core::{CurrencyCode, Money, MoneyWire, ProblemCode};
use billium_finbridge::{
    BalanceAmounts, FactProjector, FactType, ProjectedFact, ReadBalance, SubscriptionScope,
};
use serde_json::{Value, json};

const FACT_EXAMPLES: &[u8] =
    include_bytes!("../../../../contracts/finbridge/fact_v1_examples.json");
const SCOPE_EXAMPLES: &[u8] =
    include_bytes!("../../../../contracts/finbridge/subscription_scope_v1_examples.json");

pub(super) fn ccy(code: &str) -> CurrencyCode {
    code.parse().expect("valid ISO currency")
}

pub(super) fn b3_scope() -> SubscriptionScope {
    let fixture: Value = serde_json::from_slice(SCOPE_EXAMPLES).expect("scope examples");
    let raw = fixture["valid"]
        .as_array()
        .expect("valid array")
        .iter()
        .find(|e| e["id"] == "comparison_read_only_b3")
        .expect("comparison_read_only_b3")["binding"]
        .clone();
    serde_json::from_value(raw).expect("scope deserializes")
}

pub(super) fn draft_for(
    fact_type: &str,
    cursor: i64,
    minor: i64,
    currency: &str,
    agg: &str,
    orig: Option<&str>,
) -> Value {
    let fixtures: Vec<Value> = serde_json::from_slice(FACT_EXAMPLES).expect("fact fixtures");
    let mut d = fixtures
        .into_iter()
        .find(|v| v["factType"] == fact_type)
        .unwrap_or_else(|| panic!("missing template for {fact_type}"));
    for key in ["schema", "sourceFactRef", "digest"] {
        d.as_object_mut().expect("object").remove(key);
    }
    d["installationRef"] = json!("inst_cloud_ru1");
    d["environment"] = json!("test");
    d["sellerRef"] = json!("seller_example_ooo");
    d["buyerPartyRef"] = json!("org_alpha");
    d["cursorSeq"] = json!(cursor.to_string());
    d["aggregateRef"] = json!(agg);
    d["money"] = serde_json::to_value(MoneyWire(Money::new(minor, ccy(currency)))).unwrap();
    if let Some(o) = orig {
        d["originalFactRef"] = json!(o);
    }
    d
}

pub(super) fn project(p: &FactProjector, draft: &Value) -> ProjectedFact {
    p.project(draft.to_string().as_bytes())
        .expect("draft projects")
}

pub(super) fn fold(
    total: BalanceAmounts,
    raw: &[u8],
    currency: CurrencyCode,
) -> Result<(BalanceAmounts, Option<BalanceAmounts>), ProblemCode> {
    let v: Value = serde_json::from_slice(raw).map_err(|_| ProblemCode::ValidationInvalid)?;
    let kind: FactType = serde_json::from_value(v["factType"].clone())
        .map_err(|_| ProblemCode::ValidationInvalid)?;
    let money_raw = serde_json::to_vec(&v["money"]).map_err(|_| ProblemCode::ValidationInvalid)?;
    let money = MoneyWire::parse_finbridge(&money_raw)?.0;
    if money.currency != currency {
        return Ok((total, None));
    }
    let delta = BalanceAmounts::movement(kind, money.minor)?;
    Ok((total.checked_add(delta)?, Some(delta)))
}

pub(super) fn assert_snap(
    cursor: i64,
    currency: CurrencyCode,
    got: BalanceAmounts,
    exp: (i64, i64, i64),
) -> String {
    assert_eq!(got, BalanceAmounts::new(exp.0, exp.1, exp.2));
    let snap = ReadBalance {
        at_cursor_seq: cursor,
        currency,
    }
    .snapshot(got)
    .expect("snapshot");
    let v = serde_json::to_value(snap).expect("json");
    assert_eq!(v["schema"], "billium.reconciliation.subledger_balance.v1");
    assert_eq!(v["atCursorSeq"], cursor.to_string());
    assert_eq!(v["currency"], currency.as_str());
    assert_eq!(v["openReceivablesMinor"], exp.0.to_string());
    assert_eq!(v["unappliedCashMinor"], exp.1.to_string());
    assert_eq!(v["openExposuresMinor"], exp.2.to_string());
    let digest = v["digest"].as_str().expect("digest").to_owned();
    assert!(digest.starts_with("sha256:"));
    digest
}
