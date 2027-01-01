use crate::adapters::{query::problem, receipt::unavailable};
use crate::{PgStore, TenantScope, TenantTx};
use billium_core::{PrefixedUlid, ProblemCode};
use billium_finbridge::{BackfillAccountingEvent, ReadExportableEvents};
use billium_platform::{JsonObject, OutboxEvent};
use billium_ports::{CommandBus, PortFuture, SemanticQuery};

/// Hold the latest session against activation until this event commits. A sealed source has
/// no writer either, so an operator can backfill between the two steps of a handoff.
async fn require_no_writer(tx: &mut TenantTx) -> Result<(), ProblemCode> {
    let state: Option<String> = sqlx::query_scalar(
        "SELECT state FROM billium_financial_session ORDER BY epoch DESC LIMIT 1 FOR SHARE",
    )
    .fetch_optional(tx.conn())
    .await
    .map_err(unavailable)?;
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM billium_financial_session WHERE state IN ('active','sealing'))",
    )
    .fetch_one(tx.conn())
    .await
    .map_err(unavailable)?;
    if active || !matches!(state.as_deref(), Some("recovery" | "sealed")) {
        return Err(ProblemCode::RecoveryRequired);
    }
    Ok(())
}

impl SemanticQuery<ReadExportableEvents> for PgStore {
    type Context = TenantScope;
    type Output = Vec<PrefixedUlid>;

    fn execute<'a>(
        &'a self,
        scope: &'a TenantScope,
        _: ReadExportableEvents,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            let mut tx = self.begin_read(scope).await.map_err(problem)?;
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM billium_outbox_event WHERE type=ANY($1) ORDER BY tx_id,ordinal",
            )
            .bind(super::TOPICS.as_slice())
            .fetch_all(tx.conn())
            .await
            .map_err(unavailable)?;
            tx.commit().await.map_err(problem)?;
            Ok(ids
                .iter()
                .map(|id| PrefixedUlid::parse_with_prefix("evt", id))
                .collect::<Result<_, _>>()
                .map_err(|_| ProblemCode::LookupUnavailable)?)
        })
    }
}

impl CommandBus<BackfillAccountingEvent> for PgStore {
    type Context = TenantScope;
    type Receipt = ();

    fn dispatch<'a>(
        &'a self,
        scope: &'a TenantScope,
        key: &'a str,
        BackfillAccountingEvent(id): BackfillAccountingEvent,
    ) -> PortFuture<'a, ()> {
        Box::pin(async move {
            if id.prefix() != "evt" || id.as_str() != key {
                return Err(ProblemCode::ValidationInvalid.into());
            }
            let mut tx = self.begin_write(scope).await.map_err(problem)?;
            let export = tx.accounting.clone().ok_or(ProblemCode::AuthDenied)?;
            require_no_writer(&mut tx).await?;
            let (receipt, topic, occurred, payload): (String,String,String,String) = sqlx::query_as(
                r#"SELECT receipt_id,type,to_char(occurred_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),payload
                   FROM billium_outbox_event WHERE id=$1"#,
            ).bind(key).fetch_optional(tx.conn()).await.map_err(unavailable)?
             .ok_or(ProblemCode::ReferenceUnknown)?;
            let event = OutboxEvent {
                id,
                topic,
                occurred_at: occurred
                    .parse()
                    .map_err(|_| ProblemCode::RecoveryRequired)?,
                payload: JsonObject::parse(payload.as_bytes())?,
            };
            let receipt = PrefixedUlid::parse_with_prefix("cmd", &receipt)
                .map_err(|_| ProblemCode::RecoveryRequired)?;
            export.publish(&mut tx, &receipt, &event).await?;
            tx.commit().await.map_err(problem)?;
            Ok(())
        })
    }
}
