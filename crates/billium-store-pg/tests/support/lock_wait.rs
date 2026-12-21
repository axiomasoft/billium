use sqlx::PgConnection;
use std::{error::Error, time::Duration};

/// Wait for a writer in this binary's isolated database.
pub(super) async fn blocked_writer(admin: &mut PgConnection) -> Result<(), Box<dyn Error>> {
    blocked_writers(admin, 1).await
}

pub(super) async fn blocked_writers(
    admin: &mut PgConnection,
    count: i64,
) -> Result<(), Box<dyn Error>> {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT count(*) >= $1 FROM pg_stat_activity WHERE usename='billium_app'
                 AND cardinality(pg_blocking_pids(pid))>0",
            )
            .bind(count)
            .fetch_one(&mut *admin)
            .await?;
            if blocked {
                return Ok::<_, sqlx::Error>(());
            }
            tokio::task::yield_now().await;
        }
    })
    .await??;
    Ok(())
}
