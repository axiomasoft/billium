use super::{Client, DIGEST, Provider, StatusCode, Value, json};
use std::error::Error;

pub(super) async fn ready(client: &Client) -> Result<(), Box<dyn Error>> {
    assert_eq!(
        client
            .http
            .get(format!("{}/health/ready", client.origin))
            .send()
            .await?
            .status(),
        StatusCode::OK
    );
    if cfg!(feature = "remote") {
        assert_eq!(
            client
                .http
                .post(format!(
                    "{}/billium/v1/sellers/seller-a/observations",
                    client.origin
                ))
                .send()
                .await?
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    Ok(())
}

pub(super) async fn exercise(client: &Client, provider: &Provider) -> Result<(), Box<dyn Error>> {
    let due = format!(
        "{:.6}",
        jiff::Timestamp::now().checked_sub(std::time::Duration::from_secs(60))?
    );
    let money = json!({"minor":"100","currency":"RUB"});
    let obligation = "obl_01J00000000000000000000009";
    client.accept("receivable", "collection-debt", "recordObligation", json!({
        "billingAccountRef":"account-1","obligationRef":obligation,"basisRef":"collection-basis","customerRef":"buyer-1",
        "componentRef":"item","termsDigest":DIGEST,"money":money,
        "duePolicy":{"duePolicyVersion":"v1","sourcePolicyRef":"invoice-terms","sourcePolicySnapshotDigest":DIGEST,
            "dueAt":due,"collectionEligibleAt":due}
    })).await;
    let policy = client.accept("collection", "reminder-policy", "dunning", json!({
        "action":"register_policy","input":{
            "policyRef":"host-reminders","version":"1","minimumOutstanding":{"minor":"1","currency":"RUB"},
            "recoveryHorizonSeconds":3600,"steps":[{"delaySeconds":0,"templateRef":"reminder",
                "templateRevision":"1","channel":"email"}]
        }
    })).await;
    let opened = client.accept("collection", "reminder-case", "dunning", json!({
        "action":"open_case","input":{"obligationRef":obligation,"policyVersionRef":policy["policyVersionRef"]}
    })).await;
    let run = json!({"caseRef":opened["case"]["caseRef"]});
    let delivered = client
        .accept("collection", "reminder-run", "runReminder", run.clone())
        .await;
    assert_eq!(
        client
            .accept("collection", "reminder-run", "runReminder", run)
            .await,
        delivered
    );
    let key =
        json!({"consentRef":"consent-host","billingAccountRef":"account-1","consentVersion":"1"});
    client
        .accept(
            "collection",
            "bind-consent",
            "consent",
            json!({
                "action":"bind","input":{
                    "key":key,"customerRef":"buyer-1","paymentMethodRef":"saved-method",
                    "merchantAccountRef":"account-v2","merchantRevisionRef":"v2",
                    "evidenceRef":"host-consent","evidenceDigest":DIGEST,
                    "fence":{"sourceRevision":"1","cancellationGeneration":"0"},
                    "allowedPurposes":["dunning_retry"],"allowedCurrencies":["RUB"],
                    "perChargeCap":money,"perPeriodCap":money,"validFrom":due
                }
            }),
        )
        .await;
    let authorization = client.accept("collection", "authorize-debit", "consent", json!({
        "action":"authorize","input":{
            "key":key,"obligationRef":obligation,"intentRef":"collection-debit","operationRef":"collection-debit",
            "requested":money,"purpose":"dunning_retry"
        }
    })).await;
    assert_eq!(authorization["intent"]["money"], money);
    let reservation = client
        .accept(
            "execution",
            "collection-reserve",
            "reserve",
            authorization["intent"].clone(),
        )
        .await;
    let dispatched = client.accept("execution", "collection-dispatch", "dispatch", json!({
        "reservationRef":reservation["reservationRef"],"operationRef":"collection-debit","action":"execute","money":money
    })).await;
    assert_eq!(dispatched["outcome"], "confirmed");
    let calls = provider.calls.lock().unwrap();
    let notifications: Vec<&Value> = calls
        .iter()
        .filter(|call| call["operation"] == "collection.notify")
        .collect();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0]["input"]["outstanding"], money);
    assert_eq!(
        notifications[0]["idempotencyKey"],
        notifications[0]["input"]["messageId"]
    );
    let authority_calls = calls
        .iter()
        .filter(|call| call["operation"] == "collection.authority")
        .count();
    assert!(authority_calls >= 2);
    Ok(())
}
