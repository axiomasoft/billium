use super::{
    Input, accounting::AccountingSubscriber, accounting::check_seller, authenticate, sign_outcome,
};
use axum::{
    extract::{Path, Query, Request, State},
    http::header,
    response::Response,
};
use billium_core::{ProblemCode, ProblemDetails};
use billium_platform::valid_reference;
use billium_ports::SemanticQuery;
use billium_store_pg::{AckAdmissionState, ReadAckOutcome};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OutcomeQuery {
    attempt_ref: String,
}

/// Authenticated read-only lookup of a committed ACK attempt's outcome alongside
/// the current durable watermark (`A`), without advancing `A`.
pub(super) async fn read_outcome(
    State(service): State<Arc<AccountingSubscriber>>,
    Path(seller): Path<String>,
    req: Request,
) -> Response {
    let outcome = fetch_outcome(&service, &seller, req).await;
    let mut response = sign_outcome(&service.signer, outcome);
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

async fn fetch_outcome(
    service: &AccountingSubscriber,
    seller: &str,
    req: Request,
) -> Result<(u16, serde_json::Value), ProblemDetails> {
    let uri = req.uri().clone();
    let mut context = service.envelope("billium.accounting.request.v1");
    context["method"] = json!("GET");
    context["target"] = json!(uri.path_and_query().map(|pq| pq.as_str()));
    authenticate(
        req,
        &service.verifier,
        &service.scope,
        &service.store,
        Input::Get(context.to_string()),
    )
    .await?;
    check_seller(service, seller)?;
    let Query(query) =
        Query::<OutcomeQuery>::try_from_uri(&uri).map_err(|_| ProblemCode::ValidationInvalid)?;
    if !valid_reference(&query.attempt_ref) {
        return Err(ProblemCode::ValidationInvalid.into());
    }
    let snapshot = service
        .store
        .execute(
            &service.scope,
            ReadAckOutcome {
                subscriber: service.subscriber.clone(),
                attempt_ref: query.attempt_ref.clone(),
            },
        )
        .await?;
    let mut body = service.envelope("billium.accounting.ack_outcome.v1");
    body["attemptRef"] = json!(query.attempt_ref);
    body["found"] = json!(snapshot.receipt.is_some());
    body["outcome"] = match snapshot.receipt {
        Some(r) => json!({
            "attemptRef": r.attempt_ref,
            "ownerRef": r.owner_ref,
            "generation": r.generation.to_string(),
            "requestedSeq": r.requested_seq.to_string(),
            "acceptedSeq": r.accepted_seq.to_string(),
        }),
        None => serde_json::Value::Null,
    };
    body["currentThroughSeq"] = json!(snapshot.current_through_seq.map(|seq| seq.to_string()));
    body["admission"] = match snapshot.admission {
        Some(a) => json!({
            "state": match a.state {
                AckAdmissionState::Frozen => "frozen",
                AckAdmissionState::Active => "active",
            },
            "generation": a.generation.to_string(),
            "ownerRef": a.owner_ref,
            "previousOwnerRef": a.previous_owner_ref,
            "lastOperationRef": a.last_operation_ref,
        }),
        None => serde_json::Value::Null,
    };
    Ok((200, body))
}
