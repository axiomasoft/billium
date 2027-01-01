use std::{error::Error, fs, path::Path};

use billium_core::ProblemCode;
use billium_ports::CommandBus;
use billium_store_pg::{
    AckAdmissionAction, AckAdmissionState, AckTransitionCommand, PgStore, TenantScope,
};
use serde::Deserialize;
use serde_json::json;

use crate::accounting::ExportConfig;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Action {
    OpenClosed,
    Assign,
    Freeze,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Transition {
    operation_ref: String,
    action: Action,
    expected_generation: String,
    owner_ref: Option<String>,
}

/// Apply one ownership transition of the configured subscription. The operation reference
/// makes a repeated run return the recorded transition.
pub(crate) async fn run(
    store: &PgStore,
    scope: &TenantScope,
    settings: ExportConfig,
    path: &Path,
) -> Result<(), Box<dyn Error>> {
    let input: Transition = serde_json::from_slice(&fs::read(path)?)?;
    if let Some(owner) = &input.owner_ref
        && !settings.owner_keys.values().any(|known| known == owner)
    {
        return Err("bind a key to this owner in accounting_subscriber.owner_keys first".into());
    }
    let expected_generation = input
        .expected_generation
        .parse::<u32>()
        .map_err(|_| "expectedGeneration must be a non-negative decimal string")?;
    let record = store
        .dispatch(
            scope,
            &input.operation_ref,
            AckTransitionCommand {
                subscriber: settings.subscriber,
                action: match input.action {
                    Action::OpenClosed => AckAdmissionAction::OpenClosed,
                    Action::Assign => AckAdmissionAction::Assign,
                    Action::Freeze => AckAdmissionAction::Freeze,
                },
                expected_generation: i64::from(expected_generation),
                owner_ref: input.owner_ref,
            },
        )
        .await
        .map_err(|problem| match problem.code() {
            ProblemCode::IdempotencyConflict => {
                "the subscription has another state or generation, or this operationRef was reused"
            }
            ProblemCode::RecoveryRequired => "apply openClosed to this subscription first",
            code => code.as_str(),
        })?;
    println!(
        "{}",
        json!({
            "subscriberRef": record.subscriber,
            "operationRef": record.operation_ref,
            "state": match record.resulting_state {
                AckAdmissionState::Frozen => "frozen",
                AckAdmissionState::Active => "active",
            },
            "generation": record.next_generation.to_string(),
            "ownerRef": record.owner_ref,
            "previousOwnerRef": record.previous_owner_ref,
        })
    );
    Ok(())
}
