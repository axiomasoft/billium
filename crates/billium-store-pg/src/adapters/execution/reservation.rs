use super::{ExecutionContext, PgExecution, ReadReservation, problem};
use crate::TenantTx;
use billium_core::ProblemCode;
use billium_execution::Reservation;
use billium_platform::JsonObject;
use billium_ports::{PortFuture, SemanticQuery};

pub(super) async fn lookup(
    tx: &mut TenantTx,
    namespace: &str,
    source: &str,
    intent: &str,
) -> Result<Option<Reservation>, ProblemCode> {
    let row: Option<String> = sqlx::query_scalar(
        "SELECT body FROM billium_execution_reservation
        WHERE namespace=$1 AND source_context=$2 AND intent_ref=$3",
    )
    .bind(namespace)
    .bind(source)
    .bind(intent)
    .fetch_optional(tx.conn())
    .await
    .map_err(|e| tx.unavailable(e))?;
    row.map(|body| JsonObject::parse(body.as_bytes())?.decode())
        .transpose()
}

impl SemanticQuery<ReadReservation> for PgExecution {
    type Context = ExecutionContext;
    type Output = Option<Reservation>;
    fn execute<'a>(
        &'a self,
        ctx: &'a ExecutionContext,
        query: ReadReservation,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            let mut tx = self
                .store
                .begin_read(&ctx.financial.scope)
                .await
                .map_err(problem)?;
            let found = lookup(
                &mut tx,
                &ctx.namespace,
                &query.source_context,
                &query.intent_ref,
            )
            .await?;
            tx.commit().await.map_err(problem)?;
            Ok(found)
        })
    }
}
