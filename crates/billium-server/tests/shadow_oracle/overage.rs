//! Production usage ingestion, leaf-ledger aggregation (7 + 3 - 1 = 9) and single-freeze rounding.
use super::super::live::{Host, Result};
use billium_core::scan_json_strict;
use serde_json::{Value, json};

const SCHOOL: &str = "seller:school:1";
const ROUTE: &str = "usage-commands";
const GOLDEN_VECTORS: &[u8] =
    include_bytes!("../fixtures/billium-overage-and-leaf-ledger.vectors.json");

fn command(key: &str, op: &str, input: Value) -> Value {
    json!({"commandKey": key, "command": {"operation": op, "input": input}})
}

fn usage_fact(
    window_ref: &str,
    fact_id: &str,
    revision: i64,
    quantity: &str,
    correction: Option<Value>,
) -> Result<Value> {
    let mut fact = json!({
        "schema": "usage.fact.v2", "sellerRef": SCHOOL, "source": "controllm",
        "factId": fact_id, "unit": "credit", "metricRef": "ai_credits_overage",
        "metricVersion": "v1", "windowRef": window_ref, "revision": revision,
        "value": {"kind": "decimal", "quantity": quantity}
    });
    if let Some(corr) = correction {
        fact["correction"] = corr;
    }
    fact["digest"] = scan_json_strict(&serde_json::to_vec(&fact)?)?
        .envelope_digest("digest")?
        .into();
    Ok(fact)
}

async fn read_summary(host: &Host, window_ref: &str) -> Result<Value> {
    let query = json!({
        "query": {"operation": "readWindowSummary", "input": {"windowRef": window_ref}}
    });
    host.post("usage-queries", query, 200).await
}

pub(crate) async fn rehearse(host: &Host) -> Result {
    if let Ok(root) = std::env::var("EDUFY_MASTER_PLAN") {
        let external = std::fs::read(format!(
            "{root}/examples/golden-vectors/billium-overage-and-leaf-ledger.vectors.json"
        ))?;
        assert_eq!(external.as_slice(), GOLDEN_VECTORS);
    }
    let vector: Value = scan_json_strict(GOLDEN_VECTORS)?.decode()?;
    let tariff = &vector["tariffler_overage_single_freeze_rounding"];
    let mut metric = json!({
        "metricRef": "ai_credits_overage", "metricVersion": "v1", "unit": "credit",
        "tariff": {"rounding_mode": tariff["rounding_mode"]}
    });
    for field in [
        "credit_scale",
        "price_block_size_credits",
        "price_per_block_minor_rub",
    ] {
        metric["tariff"][field] = tariff[field].to_string().into();
    }
    host.post(ROUTE, command("metric", "registerMetric", metric), 200)
        .await?;

    rehearse_leaf_ledger(host, &vector).await?;
    rehearse_single_freeze_rounding(host, tariff).await?;
    Ok(())
}

async fn rehearse_leaf_ledger(host: &Host, vector: &Value) -> Result {
    let ledger = &vector["leaf_cost_ledger_aggregation"];
    let events = ledger["events_in_arrival_order"]
        .as_array()
        .ok_or("leaf events")?;
    let window =
        json!({"metricRef": "ai_credits_overage", "metricVersion": "v1", "windowRef": "leaf-w"});
    let txt_minor = events[0]["cost_minor"].as_i64().ok_or("txt_1 minor")?;
    let voc_minor = events[2]["cost_minor"].as_i64().ok_or("voc_1 minor")?;
    let adj_minor = events[4]["cost_minor"].as_i64().ok_or("voc_1_adj minor")?;

    // Event 1: openai/txt_1 = 7 minor.
    let txt1 = usage_fact(
        "leaf-w",
        "openai:txt_1",
        1,
        &format!("0.{txt_minor:04}"),
        None,
    )?;
    host.post(
        ROUTE,
        command("leaf-txt-1", "ingestUsageFacts", json!([txt1])),
        200,
    )
    .await?;

    // Event 2: unknown placeholder rejected; authoritative window summary stays at 7.
    let unknown = json!({
        "schema": "usage.fact.v2", "sellerRef": SCHOOL, "source": "controllm",
        "factId": "loqum:voc_1_unk", "unit": "credit", "metricRef": "ai_credits_overage",
        "metricVersion": "v1", "windowRef": "leaf-w", "revision": 1,
        "value": {"kind": "decimal", "quantity": null}
    });
    host.post(
        ROUTE,
        command("leaf-unk", "ingestUsageFacts", json!([unknown])),
        400,
    )
    .await?;
    host.post(
        ROUTE,
        command("leaf-close-after-2", "closeUsageWindow", window.clone()),
        200,
    )
    .await?;
    assert_eq!(
        read_summary(host, "leaf-w").await?["credits_minor"],
        ledger["expected_after_event_2"]["known_sum_minor"].to_string()
    );

    // Event 3 & 4: loqum/voc_1 = 3 minor; duplicate replays on same key and conflicts on new key.
    let voc1 = usage_fact(
        "leaf-w",
        "loqum:voc_1",
        1,
        &format!("0.{voc_minor:04}"),
        None,
    )?;
    let ingest_voc1 = command("leaf-voc-1", "ingestUsageFacts", json!([voc1.clone()]));
    let first_voc1 = host.post(ROUTE, ingest_voc1.clone(), 200).await?;
    assert_eq!(host.post(ROUTE, ingest_voc1, 200).await?, first_voc1);
    host.post(
        ROUTE,
        command("leaf-voc-1-dup", "ingestUsageFacts", json!([voc1.clone()])),
        409,
    )
    .await?;

    // Out-of-order orphan adjustment (voc_2_adj before voc_2 exists) must fail with 409.
    let orphan = &vector["out_of_order_adjustment_hold"]["events"][0];
    let orphan_id = format!(
        "{}:{}",
        orphan["provider"].as_str().ok_or("orphan provider")?,
        orphan["adjusts"].as_str().ok_or("orphan adjusts")?
    );
    let orphan_corr = usage_fact(
        "leaf-w",
        &orphan_id,
        2,
        "0.0001",
        Some(json!({
            "correctionRef": "voc_2_adj", "supersedesRevision": 1,
            "originalFactDigest": format!("sha256:{}", "0".repeat(64))
        })),
    )?;
    host.post(
        ROUTE,
        command("leaf-orphan-adj", "correctUsageFact", orphan_corr),
        409,
    )
    .await?;

    // Event 5: adjustment (-1) supersedes voc_1 rev 1 (3 -> 2), yielding 7 + 2 = 9.
    let net_voc = voc_minor + adj_minor;
    let voc1_adj = usage_fact(
        "leaf-w",
        "loqum:voc_1",
        2,
        &format!("0.{net_voc:04}"),
        Some(json!({
            "correctionRef": "voc_1_adj", "supersedesRevision": 1,
            "originalFactDigest": voc1["digest"]
        })),
    )?;
    host.post(
        ROUTE,
        command("leaf-voc-1-adj", "correctUsageFact", voc1_adj),
        200,
    )
    .await?;
    host.post(
        ROUTE,
        command("leaf-close-final", "closeUsageWindow", window),
        200,
    )
    .await?;
    let summary = read_summary(host, "leaf-w").await?;
    assert_eq!(summary["status"], "closed");
    assert_eq!(
        summary["credits_minor"],
        ledger["expected_final"]["total_minor"].to_string()
    );
    assert_eq!(summary["factDigests"].as_array().ok_or("digests")?.len(), 2);
    Ok(())
}

async fn rehearse_single_freeze_rounding(host: &Host, tariff: &Value) -> Result {
    // Multi-fact single-freeze rounding proof:
    //   0.4150 + 0.4150 + 0.4045 = 1.2345 (12345 credits_minor).
    //   Per-fact half_up rounding yields 42 + 42 + 40 = 124 kopecks,
    //   whereas single-freeze rounding on aggregate 12345 yields 123 kopecks.
    let window =
        json!({"metricRef": "ai_credits_overage", "metricVersion": "v1", "windowRef": "overage-w"});
    let part_a = usage_fact("overage-w", "part-a", 1, "0.4150", None)?;
    let part_b = usage_fact("overage-w", "part-b", 1, "0.4150", None)?;
    let part_c = usage_fact("overage-w", "part-c", 1, "0.4045", None)?;
    host.post(
        ROUTE,
        command(
            "overage-ingest",
            "ingestUsageFacts",
            json!([part_a, part_b, part_c.clone()]),
        ),
        200,
    )
    .await?;
    host.post(
        ROUTE,
        command("overage-close-1", "closeUsageWindow", window.clone()),
        200,
    )
    .await?;
    assert_eq!(
        read_summary(host, "overage-w").await?["credits_minor"],
        tariff["credits_minor"].to_string()
    );
    let freeze_1 = command("overage-freeze-1", "freezeWindowAggregate", window.clone());
    let frozen_1 = host.post(ROUTE, freeze_1.clone(), 200).await?;
    assert_eq!(frozen_1, host.post(ROUTE, freeze_1, 200).await?);
    assert_eq!(
        frozen_1["receipt"]["aggregate"]["money"],
        json!({"minor": tariff["expected_money_minor_rub"].to_string(), "currency": "RUB"})
    );

    // Replacement on part-c (0.4045 -> 0.1700) gives aggregate 1.0000 (10000 credits_minor):
    // per-fact rounding gives 42 + 42 + 17 = 101 kopecks; single-freeze gives 100 kopecks.
    let part_c_rev2 = usage_fact(
        "overage-w",
        "part-c",
        2,
        "0.1700",
        Some(json!({
            "correctionRef": "replace-part-c", "supersedesRevision": 1,
            "originalFactDigest": part_c["digest"]
        })),
    )?;
    host.post(
        ROUTE,
        command("overage-correct", "correctUsageFact", part_c_rev2),
        200,
    )
    .await?;
    host.post(
        ROUTE,
        command("overage-close-2", "closeUsageWindow", window.clone()),
        200,
    )
    .await?;
    let freeze_2 = command("overage-freeze-2", "freezeWindowAggregate", window);
    let frozen_2 = host.post(ROUTE, freeze_2.clone(), 200).await?;
    assert_eq!(frozen_2, host.post(ROUTE, freeze_2, 200).await?);
    let expected_rep = json!({
        "minor": tariff["expected_replacement_money_minor_rub"].to_string(),
        "currency": "RUB"
    });
    assert_eq!(frozen_2["receipt"]["aggregate"]["money"], expected_rep);
    let final_summary = read_summary(host, "overage-w").await?;
    assert_eq!(final_summary["status"], "frozen");
    assert_eq!(
        final_summary["credits_minor"],
        tariff["replacement_revision_credits_minor"].to_string()
    );
    assert_eq!(final_summary["money"], expected_rep);
    Ok(())
}
