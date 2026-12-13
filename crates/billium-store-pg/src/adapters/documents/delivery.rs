use billium_core::{DecimalId, ProblemCode, UtcTimestamp};
use billium_documents::{
    DocumentDeliveryEntry, DocumentDeliveryStatus, DocumentDeliveryTransition,
    ReadDocumentDeliveryHistory,
};
use billium_platform::{AppliedCommand, FinancialCommand, OperationClass, OutboxEvent};
use billium_ports::{PortFuture, SemanticQuery};

use super::{DocumentMutation, PgDocuments, accepted, decode};
use crate::{
    TenantScope, TenantTx,
    adapters::{control_receipt::with_prefix, query::problem, receipt::unavailable},
};

impl DocumentMutation for DocumentDeliveryTransition {
    const KIND: &'static str = "documents.delivery.transition.v1";
    const CLASS: OperationClass = OperationClass::FrozenIntentCompletion;

    async fn apply(
        self,
        tx: &mut TenantTx,
        command: &FinancialCommand,
        at: UtcTimestamp,
    ) -> Result<AppliedCommand, ProblemCode> {
        self.validate()?;
        let query = ReadDocumentDeliveryHistory {
            attempt_ref: self.attempt_ref.clone(),
        };
        let locked: Option<String> =
            sqlx::query_scalar("SELECT id FROM billium_document_delivery WHERE id=$1 FOR UPDATE")
                .bind(self.attempt_ref.as_str())
                .fetch_optional(tx.conn())
                .await
                .map_err(unavailable)?;
        if locked.is_none() {
            return Err(ProblemCode::ReferenceUnknown);
        }
        let history = load_history(tx, &query).await?;
        let current = history.last().ok_or(ProblemCode::ReferenceUnknown)?;
        let next = current.advance(self, at)?;
        let mut applied = accepted("documents.delivery.recorded", &next)?;
        if next == *current {
            return Ok(applied);
        }
        sqlx::query(
            "INSERT INTO billium_document_delivery_history (id,attempt_id,version,body)
             VALUES ($1,$2,$3,$4)",
        )
        .bind(with_prefix(command.id(), "dst")?.as_str())
        .bind(query.attempt_ref.as_str())
        .bind(next.version.get())
        .bind(applied.body.canonical()?)
        .execute(tx.conn())
        .await
        .map_err(unavailable)?;
        applied.events.push(OutboxEvent {
            id: with_prefix(command.id(), "evt")?,
            topic: "documents.delivery.recorded.v1".into(),
            occurred_at: at,
            payload: applied.body.clone(),
        });
        Ok(applied)
    }
}

async fn load_history(
    tx: &mut TenantTx,
    query: &ReadDocumentDeliveryHistory,
) -> Result<Vec<DocumentDeliveryEntry>, ProblemCode> {
    let queued_at: Option<String> = sqlx::query_scalar(
        "SELECT to_char(queued_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM billium_document_delivery WHERE id=$1",
    )
    .bind(query.attempt_ref.as_str())
    .fetch_optional(tx.conn())
    .await
    .map_err(unavailable)?;
    let Some(queued_at) = queued_at else {
        return Ok(Vec::new());
    };
    let mut history = vec![DocumentDeliveryEntry {
        transition: DocumentDeliveryTransition {
            attempt_ref: query.attempt_ref.clone(),
            status: DocumentDeliveryStatus::Queued,
            external_envelope_id: None,
            signed_at: None,
            rejection_reason: None,
        },
        version: DecimalId::new(1).map_err(|_| ProblemCode::LookupUnavailable)?,
        recorded_at: queued_at
            .parse()
            .map_err(|_| ProblemCode::LookupUnavailable)?,
    }];
    let bodies: Vec<String> = sqlx::query_scalar(
        "SELECT body FROM billium_document_delivery_history WHERE attempt_id=$1 ORDER BY version",
    )
    .bind(query.attempt_ref.as_str())
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)?;
    for body in bodies {
        history.push(decode(&body)?);
    }
    Ok(history)
}

impl SemanticQuery<ReadDocumentDeliveryHistory> for PgDocuments {
    type Context = TenantScope;
    type Output = Vec<DocumentDeliveryEntry>;

    fn execute<'a>(
        &'a self,
        scope: &'a TenantScope,
        query: ReadDocumentDeliveryHistory,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            if query.attempt_ref.prefix() != "dly" {
                return Err(ProblemCode::ValidationInvalid.into());
            }
            let mut tx = self.store.begin_read(scope).await.map_err(problem)?;
            let history = load_history(&mut tx, &query).await?;
            tx.commit().await.map_err(problem)?;
            Ok(history)
        })
    }
}
