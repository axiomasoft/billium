use super::{CommandRequest, LedgerHost, Outcome, decode, identity, mount, receipt, response};
use axum::Router;
use billium_collection::{CollectionAction, DunningAction, ReadDunningCase, RunDunningStep};
use billium_core::PrefixedUlid;
use billium_execution::ExecutionCommand;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{ExecutionContext, PgCollection, PgDunning};
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;

type Services = (PgCollection, PgDunning, ExecutionContext);

#[derive(Deserialize)]
#[serde(
    tag = "operation",
    content = "input",
    rename_all = "camelCase",
    deny_unknown_fields
)]
enum Command {
    Consent(CollectionAction),
    Dunning(DunningAction),
    RunReminder {
        #[serde(rename = "caseRef")]
        case_ref: PrefixedUlid,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Query {
    case_ref: PrefixedUlid,
    step_no: Option<u32>,
}

pub(super) fn routes(
    router: Router<Arc<LedgerHost>>,
    services: Services,
) -> Router<Arc<LedgerHost>> {
    let services = Arc::new(services);
    let commands = services.clone();
    let router = mount(
        router,
        "/billium/v1/sellers/{sellerRef}/collection-commands",
        "collection.host.command.v1",
        true,
        move |host, body| {
            let services = commands.clone();
            Box::pin(async move { command(host, &services, body).await })
        },
    );
    mount(
        router,
        "/billium/v1/sellers/{sellerRef}/collection-queries",
        "collection.host.query.v1",
        false,
        move |host, body| {
            let services = services.clone();
            Box::pin(async move {
                let query: Query = decode(body["query"].clone())?;
                response(
                    host,
                    "collection.host.result.v1",
                    services
                        .1
                        .execute(
                            &services.2,
                            ReadDunningCase {
                                case_ref: query.case_ref,
                                step_no: query.step_no,
                            },
                        )
                        .await?,
                )
            })
        },
    )
}

async fn command(
    host: &LedgerHost,
    (consents, dunning, context): &Services,
    body: Value,
) -> Outcome {
    let CommandRequest {
        command_key,
        command,
    } = decode(body)?;
    let (id, at) = identity()?;
    let result = match command {
        Command::Consent(input) => {
            consents
                .dispatch(context, &command_key, ExecutionCommand { id, at, input })
                .await?
        }
        Command::Dunning(input) => {
            dunning
                .dispatch(context, &command_key, ExecutionCommand { id, at, input })
                .await?
        }
        Command::RunReminder { case_ref } => {
            dunning
                .dispatch(
                    context,
                    &command_key,
                    RunDunningStep {
                        claim_id: id,
                        completion_id: identity()?.0,
                        case_ref,
                        at,
                    },
                )
                .await?
        }
    };
    receipt(host, result)
}
