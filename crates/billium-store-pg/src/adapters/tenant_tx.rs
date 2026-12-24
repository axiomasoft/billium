use super::accounting::AccountingExport;
use super::metrics::{StoreMetrics, StoreMetricsSnapshot};
use super::{BillingSchema, StoreError};
use crate::TenantScope;
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Postgres, Row, SqlSafeStr, Transaction};
use std::{sync::Arc, time::Instant};

/// Runtime entry point, configured with the billium_app pool and its installation schema.
#[derive(Clone)]
pub struct PgStore {
    pool: PgPool,
    accounting: Option<Arc<AccountingExport>>,
    metrics: Arc<StoreMetrics>,
    pub(super) schema: BillingSchema,
}

impl PgStore {
    /// Uses an application pool separate from the migration owner.
    pub fn new(pool: PgPool, schema: BillingSchema) -> Self {
        Self {
            pool,
            schema,
            accounting: None,
            metrics: Arc::new(StoreMetrics::default()),
        }
    }

    /// Snapshot cumulative pool-checkout wait and contention error counters.
    pub fn metrics(&self) -> StoreMetricsSnapshot {
        self.metrics.snapshot()
    }

    /// Enable accounting publication for the host grant with its explicit tax hints.
    pub fn with_accounting_export(
        mut self,
        scope: TenantScope,
        tax_context: billium_platform::JsonObject,
    ) -> Result<Self, billium_core::ProblemCode> {
        self.accounting = Some(Arc::new(AccountingExport::new(scope, tax_context)?));
        Ok(self)
    }

    /// Starts a read-only repeatable snapshot under the caller's RLS scope.
    pub async fn begin_read(&self, scope: &TenantScope) -> Result<TenantTx, StoreError> {
        self.begin_profile(scope, TxProfile::SellerRead).await
    }

    /// Starts the transaction shared by all participants of a root command.
    pub async fn begin_write(&self, scope: &TenantScope) -> Result<TenantTx, StoreError> {
        self.begin_profile(scope, TxProfile::SellerWrite).await
    }

    /// Starts a financial-session control transaction on the dedicated billium_cutover pool.
    pub async fn begin_cutover(&self, scope: &TenantScope) -> Result<TenantTx, StoreError> {
        self.begin_profile(scope, TxProfile::CutoverWrite).await
    }

    pub(super) async fn begin_feed_snapshot(
        &self,
        scope: &TenantScope,
    ) -> Result<TenantTx, StoreError> {
        self.begin_profile(scope, TxProfile::FeedSnapshot).await
    }

    pub(super) async fn begin_observation(
        &self,
        scope: &TenantScope,
        observation: &str,
        write: bool,
    ) -> Result<TenantTx, StoreError> {
        self.begin_profile(
            scope,
            TxProfile::Observation {
                scope: observation,
                write,
            },
        )
        .await
    }

    pub(super) async fn begin_routing(
        &self,
        scope: &TenantScope,
        namespace: &str,
        write: bool,
    ) -> Result<TenantTx, StoreError> {
        self.begin_profile(scope, TxProfile::IntentRouting { namespace, write })
            .await
    }

    async fn begin_profile(
        &self,
        scope: &TenantScope,
        profile: TxProfile<'_>,
    ) -> Result<TenantTx, StoreError> {
        let (observation, namespace) = profile.scoped_parameters()?;
        let tx = self.acquire_tx(profile.begin_sql()).await?;
        self.bind_scope(
            tx,
            scope,
            observation,
            namespace,
            profile.role(),
            profile.expected_read_only(),
        )
        .await
    }

    async fn acquire_tx(
        &self,
        begin_sql: &'static str,
    ) -> Result<Transaction<'static, Postgres>, StoreError> {
        let started = Instant::now();
        let conn = match self.pool.acquire().await {
            Ok(conn) => {
                let wait_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
                self.metrics.record_acquire(wait_us);
                conn
            }
            Err(error) => {
                self.metrics.observe_error(&error);
                return Err(error.into());
            }
        };
        Transaction::begin(conn, Some(AssertSqlSafe(begin_sql).into_sql_str()))
            .await
            .inspect_err(|error| self.metrics.observe_error(error))
            .map_err(Into::into)
    }

    async fn bind_scope(
        &self,
        mut tx: Transaction<'static, Postgres>,
        scope: &TenantScope,
        observation: &str,
        namespace: &str,
        role: &str,
        expected_read_only: &str,
    ) -> Result<TenantTx, StoreError> {
        // First statement after BEGIN. Every setting is transaction-local, including
        // the search path. Put pg_temp last so temp relations cannot shadow our schema.
        let settings = sqlx::query(concat!(
            "SELECT pg_catalog.current_setting('server_version_num')::integer / 10000,
                    rolname::text = $8 AND NOT rolsuper AND NOT rolbypassrls,
                    EXISTS (SELECT FROM pg_catalog.pg_namespace
                             WHERE nspname::text = $5 AND pg_catalog.has_schema_privilege(oid, 'USAGE')
                               AND NOT pg_catalog.has_schema_privilege(oid, 'CREATE')),
                    pg_catalog.current_setting('transaction_read_only') = $9,
                    pg_catalog.set_config('billium.tenant_id', $1, true),
                    pg_catalog.set_config('billium.installation_ref', $2, true),
                    pg_catalog.set_config('billium.seller_ref', $3, true),
                    pg_catalog.set_config('billium.environment', $4, true),
                    pg_catalog.set_config('billium.observation_scope', $6, true),
                    pg_catalog.set_config('billium.intent_owner_namespace', $7, true),
                    pg_catalog.set_config('search_path', 'pg_catalog,' || pg_catalog.quote_ident($5) || ',pg_temp', true), ",
            include_str!("transaction_limits.sql"),
            "
               FROM pg_catalog.pg_roles WHERE rolname = current_user",
        ))
        .bind(scope.tenant.as_str())
        .bind(&scope.installation)
        .bind(&scope.seller)
        .bind(&scope.environment)
        .bind(&self.schema.0)
        .bind(observation)
        .bind(namespace)
        .bind(role)
        .bind(expected_read_only)
        .fetch_one(&mut *tx)
        .await
        .inspect_err(|error| self.metrics.observe_error(error))?;
        if settings.try_get::<i32, _>(0)? != 19 {
            return Err(StoreError::UnsupportedVersion);
        }
        if !settings.try_get::<bool, _>(1)? || !settings.try_get::<bool, _>(3)? {
            return Err(StoreError::RuntimeRole);
        }
        if !settings.try_get::<bool, _>(2)? {
            return Err(StoreError::SchemaPrivileges);
        }
        Ok(TenantTx {
            tx,
            accounting: if expected_read_only == "off" {
                self.accounting
                    .as_ref()
                    .filter(|export| &export.scope == scope)
                    .cloned()
            } else {
                None
            },
            metrics: self.metrics.clone(),
            event_destinations: Vec::new(),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TxProfile<'a> {
    SellerRead,
    SellerWrite,
    CutoverWrite,
    FeedSnapshot,
    Observation { scope: &'a str, write: bool },
    IntentRouting { namespace: &'a str, write: bool },
}

impl<'a> TxProfile<'a> {
    fn begin_sql(self) -> &'static str {
        match self {
            Self::SellerRead
            | Self::Observation { write: false, .. }
            | Self::IntentRouting { write: false, .. } => {
                "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY"
            }
            Self::FeedSnapshot => "BEGIN ISOLATION LEVEL REPEATABLE READ",
            Self::SellerWrite
            | Self::CutoverWrite
            | Self::Observation { write: true, .. }
            | Self::IntentRouting { write: true, .. } => "BEGIN ISOLATION LEVEL READ COMMITTED",
        }
    }

    fn expected_read_only(self) -> &'static str {
        match self {
            Self::SellerRead
            | Self::Observation { write: false, .. }
            | Self::IntentRouting { write: false, .. } => "on",
            Self::SellerWrite
            | Self::CutoverWrite
            | Self::FeedSnapshot
            | Self::Observation { write: true, .. }
            | Self::IntentRouting { write: true, .. } => "off",
        }
    }

    fn role(self) -> &'static str {
        match self {
            Self::CutoverWrite => "billium_cutover",
            _ => "billium_app",
        }
    }

    fn scoped_parameters(self) -> Result<(&'a str, &'a str), StoreError> {
        let (observation, namespace) = match self {
            Self::SellerRead | Self::SellerWrite | Self::CutoverWrite | Self::FeedSnapshot => {
                ("", "")
            }
            Self::Observation { scope, .. } => {
                if !is_valid_scope_parameter(scope) {
                    return Err(StoreError::RuntimeRole);
                }
                (scope, "")
            }
            Self::IntentRouting { namespace, .. } => {
                if !is_valid_scope_parameter(namespace) {
                    return Err(StoreError::RuntimeRole);
                }
                ("", namespace)
            }
        };
        if !observation.is_empty() && !namespace.is_empty() {
            return Err(StoreError::RuntimeRole);
        }
        Ok((observation, namespace))
    }
}

fn is_valid_scope_parameter(value: &str) -> bool {
    !value.is_empty() && !value.trim().is_empty() && !value.contains('\0')
}

/// Active, scoped transaction. Dropping it without committing rolls it back.
pub struct TenantTx {
    pub(super) accounting: Option<Arc<AccountingExport>>,
    metrics: Arc<StoreMetrics>,
    tx: Transaction<'static, Postgres>,
    pub(super) event_destinations: Vec<String>,
}

impl TenantTx {
    /// Borrows the connection for repository operations inside the root transaction.
    pub fn conn(&mut self) -> &mut PgConnection {
        &mut self.tx
    }

    pub(super) fn observe_error(&self, error: &sqlx::Error) {
        self.metrics.observe_error(error);
    }

    pub(super) fn unavailable(&self, error: sqlx::Error) -> billium_core::ProblemCode {
        self.observe_error(&error);
        super::receipt::unavailable(error)
    }

    /// Commits every participant's writes together.
    pub async fn commit(self) -> Result<(), StoreError> {
        let metrics = self.metrics;
        self.tx
            .commit()
            .await
            .inspect_err(|error| metrics.observe_error(error))
            .map_err(Into::into)
    }

    /// Explicitly discards every participant's writes.
    pub async fn rollback(self) -> Result<(), StoreError> {
        self.tx
            .rollback()
            .await
            .inspect_err(|error| metrics_rollback_error(&self.metrics, error))
            .map_err(Into::into)
    }
}

fn metrics_rollback_error(metrics: &StoreMetrics, error: &sqlx::Error) {
    metrics.observe_error(error);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_separates_read_write_observation_and_intent_modes() {
        assert_eq!(TxProfile::SellerRead.scoped_parameters().ok(), Some(("", "")));
        assert_eq!(TxProfile::SellerRead.expected_read_only(), "on");
        assert!(TxProfile::SellerRead.begin_sql().ends_with("READ ONLY"));

        assert_eq!(
            TxProfile::SellerWrite.scoped_parameters().ok(),
            Some(("", ""))
        );
        assert_eq!(TxProfile::SellerWrite.expected_read_only(), "off");
        assert!(!TxProfile::SellerWrite.begin_sql().ends_with("READ ONLY"));

        assert_eq!(
            TxProfile::CutoverWrite.scoped_parameters().ok(),
            Some(("", ""))
        );
        assert_eq!(TxProfile::CutoverWrite.role(), "billium_cutover");
        assert_eq!(TxProfile::CutoverWrite.expected_read_only(), "off");

        assert_eq!(
            TxProfile::FeedSnapshot.scoped_parameters().ok(),
            Some(("", ""))
        );
        assert_eq!(TxProfile::FeedSnapshot.expected_read_only(), "off");

        assert_eq!(
            TxProfile::Observation {
                scope: "payment.observation|src|L1|p1",
                write: false,
            }
            .scoped_parameters()
            .ok(),
            Some(("payment.observation|src|L1|p1", ""))
        );
        assert_eq!(
            TxProfile::Observation {
                scope: "payment.observation|src|L1|p1",
                write: false,
            }
            .expected_read_only(),
            "on"
        );
        assert_eq!(
            TxProfile::Observation {
                scope: "payment.observation|src|L1|p1",
                write: true,
            }
            .expected_read_only(),
            "off"
        );

        assert_eq!(
            TxProfile::IntentRouting {
                namespace: "intent-service",
                write: true,
            }
            .scoped_parameters()
            .ok(),
            Some(("", "intent-service"))
        );
        assert_eq!(
            TxProfile::IntentRouting {
                namespace: "intent-service",
                write: false,
            }
            .expected_read_only(),
            "on"
        );

        for invalid in ["", "   ", "\t\n", "bad\0scope"] {
            assert!(matches!(
                TxProfile::Observation {
                    scope: invalid,
                    write: false,
                }
                .scoped_parameters(),
                Err(StoreError::RuntimeRole)
            ));
            assert!(matches!(
                TxProfile::Observation {
                    scope: invalid,
                    write: true,
                }
                .scoped_parameters(),
                Err(StoreError::RuntimeRole)
            ));
            assert!(matches!(
                TxProfile::IntentRouting {
                    namespace: invalid,
                    write: false,
                }
                .scoped_parameters(),
                Err(StoreError::RuntimeRole)
            ));
            assert!(matches!(
                TxProfile::IntentRouting {
                    namespace: invalid,
                    write: true,
                }
                .scoped_parameters(),
                Err(StoreError::RuntimeRole)
            ));
        }
    }

    #[tokio::test]
    async fn rejects_empty_observation_or_routing_profile_before_checkout() {
        let Ok(pool) = PgPool::connect_lazy("postgres://127.0.0.1:1/unused") else {
            panic!("lazy pool creation must succeed");
        };
        let Ok(schema) = BillingSchema::new("billing_test") else {
            panic!("valid schema must parse");
        };
        let store = PgStore::new(pool, schema);
        let Ok(scope) = TenantScope::new(
            "ten_01J00000000000000000000000",
            "inst-s",
            "seller-s",
            "test",
        ) else {
            panic!("valid scope must parse");
        };

        assert!(matches!(
            store.begin_observation(&scope, "", false).await,
            Err(StoreError::RuntimeRole)
        ));
        assert!(matches!(
            store.begin_observation(&scope, "  ", true).await,
            Err(StoreError::RuntimeRole)
        ));
        assert!(matches!(
            store.begin_routing(&scope, "", false).await,
            Err(StoreError::RuntimeRole)
        ));
        assert!(matches!(
            store.begin_routing(&scope, "bad\0ns", true).await,
            Err(StoreError::RuntimeRole)
        ));
    }
}
