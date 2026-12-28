use super::*;

pub(super) async fn reject(
    store: &billium_store_pg::PgStore,
    scope: &billium_store_pg::TenantScope,
    operator: &billium_store_pg::ExecutionContext,
    service: &PgExecution,
    request: &ReplayOriginal,
    host: &Host,
) -> Result<(), Box<dyn Error>> {
    let mut tx = store.begin_write(scope).await?;
    sqlx::query(
        "UPDATE billium_execution_capacity SET financial_hold=true WHERE namespace='checkout'",
    )
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(
        service
            .dispatch(operator, "held-replay", command(27, request.clone()))
            .await
            .unwrap_err()
            .code(),
        ProblemCode::RecoveryRequired
    );
    assert_eq!(host.replays.load(Ordering::SeqCst), 0);
    let mut tx = store.begin_write(scope).await?;
    sqlx::query(
        "UPDATE billium_execution_capacity SET financial_hold=false WHERE namespace='checkout'",
    )
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}
