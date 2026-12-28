use std::error::Error;

use billium_core::{ProblemCode, UtcTimestamp};
use billium_documents::{
    DeliveryAttempt, DocumentDeliveryEntry, DocumentDeliveryStatus, DocumentDeliveryTransition,
    ReadDocumentDeliveryHistory,
};
use billium_platform::ReceiptResult;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{FinancialContext, PgDocuments, PgStore};

pub(super) async fn history(
    store: &PgStore,
    restart: &PgStore,
    ctx: &FinancialContext,
    at: UtcTimestamp,
    attempt: &DeliveryAttempt,
    offset: u64,
    terminal: DocumentDeliveryStatus,
) -> Result<(), Box<dyn Error>> {
    let docs = PgDocuments::new(store.clone());
    let recovered = PgDocuments::new(restart.clone());
    let query = ReadDocumentDeliveryHistory {
        attempt_ref: attempt.attempt_ref.clone(),
    };
    let initial = docs
        .execute(&ctx.scope, query.clone())
        .await
        .map_err(|p| p.title)?;
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].transition.status, DocumentDeliveryStatus::Queued);
    assert_eq!(initial[0].recorded_at.inner(), attempt.queued_at.inner());
    let input = |status| DocumentDeliveryTransition {
        attempt_ref: attempt.attempt_ref.clone(),
        status,
        external_envelope_id: Some(format!("envelope-{offset}")),
        signed_at: (status == DocumentDeliveryStatus::Signed).then_some(at),
        rejection_reason: (status == DocumentDeliveryStatus::Rejected)
            .then(|| "Recipient declined document".into()),
    };
    for (index, status) in [
        DocumentDeliveryStatus::Sent,
        DocumentDeliveryStatus::Delivered,
        terminal,
    ]
    .into_iter()
    .enumerate()
    {
        let index = u64::try_from(index)?;
        let key = format!("transition-{offset}-{index}");
        let other_key = format!("duplicate-{offset}-{index}");
        let (first, duplicate) = tokio::join!(
            docs.dispatch(
                ctx,
                &key,
                super::command(offset + index, at, input(status))?
            ),
            recovered.dispatch(
                ctx,
                &other_key,
                super::command(offset + index + 10, at, input(status))?
            ),
        );
        let first = first.map_err(|p| format!("transition {offset}/{index}: {}", p.title))?;
        let duplicate =
            duplicate.map_err(|p| format!("duplicate {offset}/{index}: {}", p.title))?;
        assert!(
            matches!(first.result, ReceiptResult::Accepted { .. }),
            "{first:?}"
        );
        assert!(
            matches!(duplicate.result, ReceiptResult::Accepted { .. }),
            "{duplicate:?}"
        );
        let state: DocumentDeliveryEntry = super::accepted(&first)?.decode()?;
        assert_eq!(state, super::accepted(&duplicate)?.decode()?);
        assert_eq!(state.version.get(), i64::try_from(index)? + 2);
        assert_eq!(state.transition.status, status);
        assert_eq!(
            super::accepted(
                &recovered
                    .dispatch(
                        ctx,
                        &key,
                        super::command(offset + index + 20, at, input(status))?
                    )
                    .await
                    .map_err(|p| p.title)?
            )?,
            super::accepted(&first)?
        );
    }
    billium_testkit::TestPg19::shared()?.restart()?;
    let history = recovered
        .execute(&ctx.scope, query.clone())
        .await
        .map_err(|p| p.title)?;
    assert_eq!(history.len(), 4);
    assert_eq!(history[3].transition, input(terminal));
    for scope in super::isolation::foreign_scopes(&ctx.scope)? {
        assert!(
            recovered
                .execute(&scope, query.clone())
                .await
                .map_err(|p| p.title)?
                .is_empty()
        );
        let foreign = FinancialContext {
            scope,
            ..ctx.clone()
        };
        let refused = recovered
            .dispatch(
                &foreign,
                &format!("foreign-{offset}"),
                super::command(offset + 30, at, input(terminal))?,
            )
            .await;
        assert!(
            refused.is_err()
                || matches!(
                    refused.map_err(|p| p.title)?.result,
                    ReceiptResult::Refused(_)
                )
        );
    }
    let mut conflicting = input(terminal);
    conflicting.external_envelope_id = Some("changed-envelope".into());
    let refused = recovered
        .dispatch(
            ctx,
            &format!("changed-{offset}"),
            super::command(offset + 31, at, conflicting)?,
        )
        .await;
    let problem = match refused {
        Err(problem) => problem.code(),
        Ok(receipt) => match receipt.result {
            ReceiptResult::Refused(problem) => problem.problem,
            ReceiptResult::Accepted { .. } => return Err("changed envelope was accepted".into()),
        },
    };
    assert_eq!(problem, ProblemCode::IdempotencyConflict);
    assert_eq!(
        recovered
            .execute(&ctx.scope, query)
            .await
            .map_err(|p| p.title)?,
        history
    );
    let mut tx = restart.begin_read(&ctx.scope).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM billium_outbox_event
         WHERE type='documents.delivery.recorded.v1' AND payload::jsonb->>'attemptRef'=$1",
    )
    .bind(attempt.attempt_ref.as_str())
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(count, 3);
    tx.commit().await?;
    Ok(())
}
