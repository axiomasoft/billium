use std::error::Error;

use billium_core::ProblemCode;
use billium_finbridge::{BackfillAccountingEvent, FactWatermark, ReadExportableEvents};
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{PgStore, ReadOutboxWatermark, TenantScope};
use serde_json::json;

/// Publish the accounting facts of this seller's retained history. Each event commits alone
/// and repeats as a no-op, so an interrupted run simply starts again.
pub(crate) async fn run(
    store: &PgStore,
    scope: &TenantScope,
    exporting: bool,
) -> Result<(), Box<dyn Error>> {
    if !exporting {
        return Err("set accounting_tax_context before the accounting backfill".into());
    }
    let before = head(store, scope).await?;
    let floor = store
        .execute(scope, ReadOutboxWatermark)
        .await
        .map_err(|problem| problem.code())?;
    let mut pending = store
        .execute(scope, ReadExportableEvents)
        .await
        .map_err(|problem| problem.code())?;
    let examined = pending.len();
    // Concurrent writers can commit a fact's source after an event that links to it.
    // Repeat the unresolved events for as long as a pass resolves some of them.
    while !pending.is_empty() {
        let attempted = pending.len();
        let mut waiting = Vec::new();
        for event in pending {
            let key = event.to_string();
            match store
                .dispatch(scope, &key, BackfillAccountingEvent(event.clone()))
                .await
            {
                Ok(()) => {}
                Err(problem) if problem.code() == ProblemCode::RecoveryRequired => {
                    waiting.push(event);
                }
                Err(problem) => return Err(format!("{key}: {}", problem.code().as_str()).into()),
            }
        }
        if waiting.len() == attempted {
            return Err(format!(
                "{}: {} ({attempted} events unresolved). Seal the active session first. \
                 If it is sealed, the source of a linked fact is missing.",
                waiting[0],
                ProblemCode::RecoveryRequired.as_str()
            )
            .into());
        }
        pending = waiting;
    }
    let published = head(store, scope).await? - before;
    println!(
        "{}",
        json!({"examined":examined,"published":published,
            "historyPruned":floor.pruned_transaction != "0"})
    );
    Ok(())
}

async fn head(store: &PgStore, scope: &TenantScope) -> Result<i64, ProblemCode> {
    store
        .execute(scope, FactWatermark)
        .await
        .map_err(|problem| problem.code())
}
