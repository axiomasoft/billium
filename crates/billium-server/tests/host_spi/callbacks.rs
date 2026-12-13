use super::{Client, DIGEST, Value, json};

pub(super) fn verified(frame: &Value) -> Value {
    let evidence = &frame["input"]["evidence"];
    let reference = evidence["securePayloadRef"].as_str().unwrap();
    let unknown = reference == "callback-v1-unknown";
    let exceptional = reference == "callback-v2-exceptional";
    let revision = if exceptional { "v2" } else { "v1" };
    let amount = if unknown {
        "0"
    } else if exceptional {
        "120"
    } else {
        "100"
    };
    let money = |minor: &str| json!({"minor":minor,"currency":"RUB"});
    json!({"providerEventId":evidence["providerEventId"],"stableEffectId":format!("cash-{revision}"),
        "operationRef":format!("root-{revision}"),"merchantAccountRef":format!("account-{revision}"),
        "money":money(amount),"observedAt":"2026-12-01T00:00:00Z",
        "material":{"action":"execute","providerRevision":if unknown || exceptional {"1"} else {"2"},
        "state":if unknown {"unknown"} else {"succeeded"},"authorizedTotal":money(if unknown {"0"} else {"100"}),
        "capturedTotal":money(amount),"refundedTotal":money("0"),"voidedTotal":money("0")}})
}

async fn reduce(client: &Client, reference: &str, merchant: &str) -> (Value, Value) {
    let archived=client.accept("execution",reference,"archiveCallback",json!({
        "merchantRevisionRef":merchant,"securePayloadRef":reference,"payloadDigest":DIGEST,"providerEventId":reference,
    })).await;
    let reduced = client
        .accept(
            "execution",
            &format!("reduce-{reference}"),
            "reduceCallback",
            archived.clone(),
        )
        .await;
    (archived["evidenceRef"].clone(), reduced)
}

pub(super) async fn complete(client: &Client) {
    let (second, exceptional) = reduce(client, "callback-v2-exceptional", "v2").await;
    assert_eq!(exceptional["discrepancy"]["kind"], "over_capture");
    let proof = json!({"resolutionRef":"host-investigation","evidenceRef":"host-resolution-proof",
        "materialRefs":[second],"acknowledgeExceptional":true});
    let resolved = client
        .accept("execution", "resolve-hold", "resolveHold", proof.clone())
        .await;
    assert_eq!(resolved["exceptionalAcknowledged"], true);
    let replayed = client
        .accept("execution", "resolve-hold-new-key", "resolveHold", proof)
        .await;
    assert_eq!(resolved, replayed);
}

pub(super) async fn permission(
    pg: &billium_testkit::TestPg19,
    config: &Value,
    signer: &ed25519_dalek::SigningKey,
    client: &mut Client,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut config = config.clone();
    config["host_spi"]["payment"]["manage"] = json!(false);
    let (_server, origin) = super::http_server::start(pg, &config, signer)?;
    let previous = std::mem::replace(&mut client.origin, origin);
    let (status,problem)=client.command("execution","forbidden-resolution","resolveHold",json!({
        "resolutionRef":"host-investigation","evidenceRef":"host-resolution-proof","materialRefs":[],"acknowledgeExceptional":true,
    })).await;
    assert_eq!(status, 403);
    assert_eq!(problem["code"], "billium.auth.denied");
    client.origin = previous;
    Ok(())
}
