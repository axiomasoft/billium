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
        self.begin_observation(scope, "", false).await
    }

    /// Starts the transaction shared by all participants of a root command.
    pub async fn begin_write(&self, scope: &TenantScope) -> Result<TenantTx, StoreError> {
        self.begin_observation(scope, "", true).await
    }

    /// Starts a financial-session control transaction on the dedicated billium_cutover pool.
    pub async fn begin_cutover(&self, scope: &TenantScope) -> Result<TenantTx, StoreError> {
        self.begin_scoped(scope, "", "", true, "billium_cutover")
            .await
    }

    pub(super) async fn begin_feed_snapshot(
        &self,
        scope: &TenantScope,
    ) -> Result<TenantTx, StoreError> {
        let tx = self
            .acquire_tx("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?;
        self.bind_scope(tx, scope, "", "", "billium_app").await
    }

    pub(super) async fn begin_observation(
        &self,
        scope: &TenantScope,
        observation: &str,
        write: bool,
    ) -> Result<TenantTx, StoreError> {
        self.begin_scoped(scope, observation, "", write, "billium_app")
            .await
    }

    pub(super) async fn begin_routing(
        &self,
        scope: &TenantScope,
        namespace: &str,
        write: bool,
    ) -> Result<TenantTx, StoreError> {
        self.begin_scoped(scope, "", namespace, write, "billium_app")
            .await
    }

    async fn begin_scoped(
        &self,
        scope: &TenantScope,
        observation: &str,
        namespace: &str,
        write: bool,
        role: &str,
    ) -> Result<TenantTx, StoreError> {
        let begin_sql = if write {
            "BEGIN ISOLATION LEVEL READ COMMITTED"
        } else {
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY"
        };
        let tx = self.acquire_tx(begin_sql).await?;
        self.bind_scope(tx, scope, observation, namespace, role)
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
    ) -> Result<TenantTx, StoreError> {
        // First statement after BEGIN. Every setting is transaction-local, including
        // the search path. Put pg_temp last so temp relations cannot shadow our schema.
        let settings = sqlx::query(concat!(
            "SELECT pg_catalog.current_setting('server_version_num')::integer / 10000,
                    rolname::text = $8 AND NOT rolsuper AND NOT rolbypassrls,
                    EXISTS (SELECT FROM pg_catalog.pg_namespace
                             WHERE nspname::text = $5 AND pg_catalog.has_schema_privilege(oid, 'USAGE')
                               AND NOT pg_catalog.has_schema_privilege(oid, 'CREATE')),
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
        .fetch_one(&mut *tx)
        .await
        .inspect_err(|error| self.metrics.observe_error(error))?;
        if settings.try_get::<i32, _>(0)? != 19 {
            return Err(StoreError::UnsupportedVersion);
        }
        if !settings.try_get::<bool, _>(1)? {
            return Err(StoreError::RuntimeRole);
        }
        if !settings.try_get::<bool, _>(2)? {
            return Err(StoreError::SchemaPrivileges);
        }
        Ok(TenantTx {
            tx,
            accounting: self
                .accounting
                .as_ref()
                .filter(|export| &export.scope == scope)
                .cloned(),
            metrics: self.metrics.clone(),
            event_destinations: Vec::new(),
        })
    }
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
            .inspect_err(|error| self.metrics.observe_error(error))
            .map_err(Into::into)
    }
}
