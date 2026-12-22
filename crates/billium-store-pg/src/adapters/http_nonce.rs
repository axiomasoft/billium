use super::{PgStore, query::problem};
use crate::TenantScope;
use billium_core::{ProblemCode, UtcTimestamp};
use billium_ports::{CommandBus, PortFuture};

/// Consume the signed nonce (dispatch key) before executing the HTTP operation.
pub struct ReserveHttpNonce(pub UtcTimestamp);

impl CommandBus<ReserveHttpNonce> for PgStore {
    type Context = TenantScope;
    type Receipt = ();

    fn dispatch<'a>(
        &'a self,
        scope: &'a TenantScope,
        nonce: &'a str,
        command: ReserveHttpNonce,
    ) -> PortFuture<'a, ()> {
        Box::pin(async move {
            if nonce.len() != 32
                || !nonce
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err(ProblemCode::AuthUnauthenticated.into());
            }
            let mut tx = self.begin_write(scope).await.map_err(problem)?;
            // Use one database clock across replicas. RETURNING runs after any unique
            // index wait. Cleanup is scoped, bounded and cannot evict live entries.
            let accepted: Option<bool> = sqlx::query_scalar(
                "WITH cleanup AS (
                    DELETE FROM billium_http_nonce WHERE ctid = ANY(ARRAY(
                        SELECT ctid FROM billium_http_nonce WHERE expires_at <= statement_timestamp()
                        ORDER BY expires_at LIMIT 16))
                 )
                 INSERT INTO billium_http_nonce(nonce,expires_at) VALUES ($1,$2::text::timestamptz)
                 ON CONFLICT DO NOTHING
                 RETURNING expires_at > clock_timestamp()
                       AND expires_at <= statement_timestamp() + interval '60 seconds'",
            )
            .bind(nonce)
            .bind(command.0.to_string())
            .fetch_optional(tx.conn())
            .await
            .map_err(|e| tx.unavailable(e))?;
            if accepted != Some(true) {
                return Err(ProblemCode::AuthUnauthenticated.into());
            }
            tx.commit().await.map_err(problem)
        })
    }
}
