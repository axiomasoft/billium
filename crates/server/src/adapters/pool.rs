use sqlx::Connection;
use std::{num::NonZeroU32, time::Duration};

pub(crate) const fn default_connections() -> NonZeroU32 {
    const { NonZeroU32::new(10).unwrap() }
}

pub(crate) fn pool_options(limit: NonZeroU32) -> sqlx::postgres::PgPoolOptions {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(limit.get())
        .test_before_acquire(true)
        .acquire_timeout(Duration::from_secs(2))
        .before_acquire(|conn, _| {
            Box::pin(async move {
                if conn.is_in_transaction() {
                    return Ok(false);
                }
                // Both the dynamic registry and TenantTx bind transaction-local settings.
                sqlx::query_scalar(
                    "SELECT NOT EXISTS (
                        SELECT FROM pg_catalog.unnest(ARRAY[
                            'app.seller_ref','app.tenant_id','app.installation_ref','app.environment',
                            'billium.seller_ref','billium.tenant_id','billium.installation_ref',
                            'billium.environment','billium.observation_scope',
                            'billium.intent_owner_namespace','billium.outbox_prune'
                        ]) AS settings(name)
                        WHERE NULLIF(pg_catalog.current_setting(name, true), '') IS NOT NULL
                    )",
                )
                .fetch_one(conn)
                .await
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_pool_sizes_keep_connection_checks_enabled() {
        for (limit, expected) in [(default_connections(), 10), (NonZeroU32::MIN, 1)] {
            let options = pool_options(limit);
            assert_eq!(options.get_max_connections(), expected);
            assert!(options.get_test_before_acquire());
        }
    }

    #[tokio::test]
    async fn pool_reuses_clean_sessions_and_discards_leaked_scope()
    -> Result<(), Box<dyn std::error::Error>> {
        let pg = billium_testkit::TestPg19::shared()?;
        let pool = pool_options(NonZeroU32::MIN)
            .connect(&pg.admin_url())
            .await?;
        let pid = || sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&pool);
        for setting in [
            "billium.tenant_id",
            "app.seller_ref",
            "billium.observation_scope",
        ] {
            let before = pid().await?;
            let mut tx = pool.begin().await?;
            sqlx::query("SELECT set_config($1, 'scoped', true)")
                .bind(setting)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            assert_eq!(before, pid().await?);
            sqlx::query("SELECT set_config($1, 'leaked', false)")
                .bind(setting)
                .execute(&pool)
                .await?;
            assert_ne!(before, pid().await?, "{setting}");
        }
        pool.close().await;
        Ok(())
    }
}
