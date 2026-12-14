use std::sync::Arc;

use axum::Router;
use billium_core::{PrefixedUlid, ProblemCode};
use billium_platform::ReceiptResult;
use billium_ports::CommandBus;
use billium_rating::{DraftQuoteInput, QuoteCommand, QuoteOp};
use billium_store_pg::PgPricing;
use serde_json::{Map, Value, json};

use super::{LedgerHost, Outcome, identity, mount};

#[derive(Clone, Copy)]
enum Action {
    Draft,
    Accept,
    Book,
}

pub(super) fn routes(mut router: Router<Arc<LedgerHost>>) -> Router<Arc<LedgerHost>> {
    for prefix in ["", "/billium/v1/sellers/{sellerRef}"] {
        for (suffix, schema, action) in [
            ("/quotes/draft", "rating.quote.draft.v1", Action::Draft),
            (
                "/quotes/{id}/accept",
                "rating.quote.accept.v1",
                Action::Accept,
            ),
            ("/quotes/{id}/book", "rating.quote.book.v1", Action::Book),
        ] {
            let path = format!("{prefix}{suffix}");
            router = mount(router, &path, schema, true, move |host, body| {
                Box::pin(async move { run(host, action, body).await })
            });
        }
    }
    router
}

fn opt_str(fields: &mut Map<String, Value>, key: &str) -> Result<Option<String>, ProblemCode> {
    match fields.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(ProblemCode::ValidationInvalid),
    }
}

async fn run(host: &LedgerHost, action: Action, mut body: Value) -> Outcome {
    let inv = ProblemCode::ValidationInvalid;
    let fields = body.as_object_mut().ok_or(inv)?;
    let key = opt_str(fields, "commandKey")?.ok_or(inv)?;
    let path_id = opt_str(fields, "_pathQuoteId")?;
    for k in "schema installationRef environment sellerRef digest".split_whitespace() {
        fields.remove(k);
    }
    let (op, resp_schema) = match action {
        Action::Draft => {
            let input: DraftQuoteInput = serde_json::from_value(body).map_err(|_| inv)?;
            (QuoteOp::Draft(input), "rating.quote.snapshot.v1")
        }
        Action::Accept | Action::Book => {
            let raw_id = path_id.as_deref().ok_or(inv)?;
            let quote_id = PrefixedUlid::parse_with_prefix("qte", raw_id).map_err(|_| inv)?;
            let rev = opt_str(fields, "revision_digest")?;
            let src = opt_str(fields, "source_revision")?;
            if !fields.is_empty() {
                return Err(inv.into());
            }
            match action {
                Action::Accept => (
                    QuoteOp::Accept(quote_id, rev.ok_or(inv)?, src),
                    "rating.quote.snapshot.v1",
                ),
                _ if src.is_some() => return Err(inv.into()),
                _ => (QuoteOp::Book(quote_id, rev), "rating.quote.booked.v1"),
            }
        }
    };
    let (id, received_at) = identity()?;
    let cmd = QuoteCommand {
        id,
        received_at,
        op,
    };
    let pricing = PgPricing::new(host.store.clone());
    let receipt = pricing
        .dispatch(&host.context.financial.scope, &key, cmd)
        .await?;
    match receipt.result {
        ReceiptResult::Accepted { body, .. } => {
            let mut out = serde_json::to_value(body).map_err(|_| ProblemCode::LookupUnavailable)?;
            out["replayed"] = json!(receipt.replayed);
            Ok((200, host.envelope(resp_schema, out)?))
        }
        ReceiptResult::Refused(refused) => Err(refused.into()),
    }
}
