use billium_wire::{WIRE_SIGNATURE_HEADER, verify_json};
use serde_json::{Value, json};

use super::Client;

pub(super) async fn verify(client: &Client, render: &Value) {
    for terminal in ["signed", "rejected"] {
        let attempt = client
            .accept(
                "render",
                &format!("queue-{terminal}"),
                "recordDeliveryAttempt",
                json!({
                    "renderRequestRef":render["renderRequestRef"],
                }),
            )
            .await;
        for status in ["sent", "delivered", terminal] {
            let input = json!({
                "attemptRef":attempt["attemptRef"], "status":status,
                "externalEnvelopeId":format!("envelope-{terminal}"),
                "signedAt":if status == "signed" { json!("2026-12-01T10:00:00Z") } else { Value::Null },
                "rejectionReason":if status == "rejected" { json!("Recipient declined") } else { Value::Null },
            });
            let key = format!("transition-{terminal}-{status}");
            let first = client
                .accept(
                    "legal-document",
                    &key,
                    "recordDeliveryTransition",
                    input.clone(),
                )
                .await;
            let replay = client
                .accept("legal-document", &key, "recordDeliveryTransition", input)
                .await;
            assert_eq!(first, replay);
            assert_eq!(first["status"], status);
        }
        let request = json!({
            "schema":"documents.legal.query.v1", "installationRef":"inst-test", "environment":"test", "sellerRef":"seller-a",
            "query":{"operation":"readDeliveryHistory", "input":{"attemptRef":attempt["attemptRef"]}},
        }).to_string();
        let path = "/billium/v1/sellers/seller-a/legal-document-queries";
        let url = format!("{}{path}", client.origin);
        let headers = || {
            super::signed_request::headers(
                &client.signer,
                super::SCOPE,
                "POST",
                path,
                request.as_bytes(),
                None,
            )
            .unwrap()
        };
        let response = client
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .headers(headers())
            .body(request.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let reply_signature = response.headers()[WIRE_SIGNATURE_HEADER]
            .to_str()
            .unwrap()
            .to_owned();
        let bytes = response.bytes().await.unwrap();
        let (_, document) = verify_json(&client.verifier, &reply_signature, &bytes).unwrap();
        let body: Value = document.decode().unwrap();
        let history = body["result"].as_array().unwrap();
        assert_eq!(history.len(), 4);
        assert_eq!(history[0]["status"], "queued");
        assert_eq!(history[3]["status"], terminal);
        assert_eq!(history[3]["version"], "4");
        let tampered = request.replace("seller-a", "seller-b");
        let refused = client
            .http
            .post(url)
            .header("Content-Type", "application/json")
            .headers(headers())
            .body(tampered)
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status().as_u16(), 401);
    }
}
