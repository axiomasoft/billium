use super::{Client, DOCUMENT, Provider, version};
use axum::http::StatusCode;
use serde_json::{Value, json};

pub(super) fn reply(provider: &Provider, frame: &Value) -> Option<Result<Value, StatusCode>> {
    match frame["operation"].as_str()? {
        "document.render" if frame["input"]["request"]["template"]["name"] == "cleanup-fixture" => {
            Some(Ok(
                json!({"contentType":"text/plain","bytes":"b3JwaGFu","assetRefs":["asset://logo"],"diagnostics":{"authorization":"Bearer hidden"}}),
            ))
        }
        "document.store" if frame["input"]["bytes"] == "b3JwaGFu" => {
            let calls = provider.calls.lock().unwrap();
            let blob = &frame["input"]["blob"]["blobRef"];
            if calls.iter().any(|call| {
                call["operation"] == "document.deleteOrphan"
                    && &call["input"]["blob"]["blobRef"] == blob
            }) {
                return Some(Err(StatusCode::CONFLICT));
            }
            let count = calls
                .iter()
                .filter(|call| {
                    call["operation"] == "document.store" && call["input"]["bytes"] == "b3JwaGFu"
                })
                .count();
            Some(if count == 1 {
                Err(StatusCode::SERVICE_UNAVAILABLE)
            } else {
                Ok(Value::Null)
            })
        }
        "document.deleteOrphan" => Some(Ok(json!({"deleted":true}))),
        _ => None,
    }
}

pub(super) async fn verify(client: &Client, provider: &Provider) {
    let mut input = json!({"legalDocumentRef":DOCUMENT,"template":version("cleanup-fixture","old"),"locale":"en-US","assetRefs":["asset://logo"]});
    let (status, _) = client
        .command(
            "render",
            "storage-lost-response",
            "requestRender",
            input.clone(),
        )
        .await;
    assert_eq!(status, 503);
    let orphan = provider
        .calls
        .lock()
        .unwrap()
        .iter()
        .find(|call| call["operation"] == "document.store" && call["input"]["bytes"] == "b3JwaGFu")
        .unwrap()["input"]["blob"]["blobRef"]
        .clone();
    input["template"]["version"] = json!("new");
    let attached = client
        .accept(
            "render",
            "storage-replacement",
            "requestRender",
            input.clone(),
        )
        .await;
    let cleanup = json!({"blobRef":orphan,"asOf":"2026-01-01T00:00:00Z"});
    for key in ["storage-delete", "storage-delete", "storage-delete-new-key"] {
        let result = client
            .accept("render", key, "cleanupDocumentBlob", cleanup.clone())
            .await;
        assert_eq!(result, json!({"blobRef":orphan,"deleted":true}));
    }
    let stored_count = {
        let calls = provider.calls.lock().unwrap();
        let deletes: Vec<_> = calls
            .iter()
            .filter(|call| call["operation"] == "document.deleteOrphan")
            .collect();
        assert_eq!(deletes.len(), 2);
        assert!(deletes.iter().all(|call| call["idempotencyKey"] == orphan));
        calls
            .iter()
            .filter(|call| call["operation"] == "document.store")
            .count()
    };
    input["template"]["version"] = json!("old");
    let (status, _) = client
        .command("render", "storage-lost-response", "requestRender", input)
        .await;
    assert_eq!(status, 423);
    {
        let calls = provider.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|call| call["operation"] == "document.store")
                .count(),
            stored_count
        );
    }
    let retained = client
        .accept(
            "render",
            "storage-attached",
            "cleanupDocumentBlob",
            json!({"blobRef":attached["blob"]["blobRef"],"asOf":"2026-01-01T00:00:00Z"}),
        )
        .await;
    assert_eq!(retained["deleted"], false);
}
