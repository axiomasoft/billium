use super::accounting::AccountingExport;
use super::metrics::{StoreMetrics, StoreMetricsSnapshot};
use super::{BillingSchema, StoreError};
use crate::TenantScope;
pub use axioma_tenant_pg::{GucBinder, TaintTracker};
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Postgres, Row, SqlSafeStr, Transaction};
use std::{sync::Arc, time::Instant};

/// Shared [`GucBinder`] profile for Billium's 6 transaction-local `billium.*` GUCs.
#[derive(Debug, Clone)]
pub struct BilliumGucBinder<'a> {
    scope: &'a TenantScope,
    observation_scope: &'a str,
    intent_owner_namespace: &'a str,
}

impl<'a> BilliumGucBinder<'a> {
    /// Creates a new binder for the given tenant scope and optional observation/routing parameters.
    pub fn new(
        scope: &'a TenantScope,
        observation_scope: &'a str,
        intent_owner_namespace: &'a str,
    ) -> Self {
        Self {
            scope,
            observation_scope,
            intent_owner_namespace,
        }
    }
}

impl GucBinder for BilliumGucBinder<'_> {
    fn guc_pairs(&self) -> Vec<(&'static str, String)> {
        vec![
            ("billium.tenant_id", self.scope.tenant.as_str().to_owned()),
            ("billium.installation_ref", self.scope.installation.clone()),
            ("billium.seller_ref", self.scope.seller.clone()),
            ("billium.environment", self.scope.environment.clone()),
            (
                "billium.observation_scope",
                self.observation_scope.to_owned(),
            ),
            (
                "billium.intent_owner_namespace",
                self.intent_owner_namespace.to_owned(),
            ),
        ]
    }
}

/// Runtime entry point, configured with the billium_app pool and its installation schema.
#[derive(Clone)]
pub struct PgStore {
    pool: PgPool,
    accounting: Option<Arc<AccountingExport>>,
    write_off_reversals: bool,
    observed_payment_cash: bool,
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
            write_off_reversals: false,
            observed_payment_cash: false,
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

    /// Publish `write_off.reversed` facts. Enable only after every accounting consumer
    /// accepts them. Until then, settling a written-off debt is refused.
    #[must_use]
    pub fn with_write_off_reversals(mut self) -> Self {
        self.write_off_reversals = true;
        self
    }

    /// Publish `payment.captured` and `refund.succeeded` facts for payments observed from an
    /// external executor. Enable only if that executor does not report the same cash to
    /// accounting itself: the two reports have different identities and would count twice.
    #[must_use]
    pub fn with_observed_payment_cash(mut self) -> Self {
        self.observed_payment_cash = true;
        self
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
        self.bind_scope(tx, scope, observation, namespace, profile)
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
        profile: TxProfile<'_>,
    ) -> Result<TenantTx, StoreError> {
        let role = profile.role();
        let expected_read_only = profile.expected_read_only();
        let attach_accounting = matches!(
            profile,
            TxProfile::SellerWrite | TxProfile::Observation { write: true, .. }
        );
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
            write_off_reversals: self.write_off_reversals,
            observed_payment_cash: self.observed_payment_cash,
            accounting: if attach_accounting {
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
    /// Accounting consumers can read `write_off.reversed`.
    pub(super) write_off_reversals: bool,
    pub(super) observed_payment_cash: bool,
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
        let metrics = self.metrics;
        self.tx
            .rollback()
            .await
            .inspect_err(|error| metrics.observe_error(error))
            .map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_separates_read_write_observation_and_intent_modes() {
        let cases = [
            (TxProfile::SellerRead, ("", ""), "on", "billium_app", true),
            (
                TxProfile::SellerWrite,
                ("", ""),
                "off",
                "billium_app",
                false,
            ),
            (
                TxProfile::CutoverWrite,
                ("", ""),
                "off",
                "billium_cutover",
                false,
            ),
            (
                TxProfile::FeedSnapshot,
                ("", ""),
                "off",
                "billium_app",
                false,
            ),
            (
                TxProfile::Observation {
                    scope: "payment.observation|src|L1|p1",
                    write: false,
                },
                ("payment.observation|src|L1|p1", ""),
                "on",
                "billium_app",
                true,
            ),
            (
                TxProfile::Observation {
                    scope: "payment.observation|src|L1|p1",
                    write: true,
                },
                ("payment.observation|src|L1|p1", ""),
                "off",
                "billium_app",
                false,
            ),
            (
                TxProfile::IntentRouting {
                    namespace: "intent-service",
                    write: false,
                },
                ("", "intent-service"),
                "on",
                "billium_app",
                true,
            ),
            (
                TxProfile::IntentRouting {
                    namespace: "intent-service",
                    write: true,
                },
                ("", "intent-service"),
                "off",
                "billium_app",
                false,
            ),
        ];
        for (profile, params, ro, role, sql_ro) in cases {
            assert_eq!(profile.scoped_parameters().ok(), Some(params));
            assert_eq!(profile.expected_read_only(), ro);
            assert_eq!(profile.role(), role);
            assert_eq!(profile.begin_sql().ends_with("READ ONLY"), sql_ro);
        }

        for invalid in ["", "   ", "\t\n", "bad\0scope"] {
            for write in [false, true] {
                assert!(matches!(
                    TxProfile::Observation {
                        scope: invalid,
                        write
                    }
                    .scoped_parameters(),
                    Err(StoreError::RuntimeRole)
                ));
                assert!(matches!(
                    TxProfile::IntentRouting {
                        namespace: invalid,
                        write
                    }
                    .scoped_parameters(),
                    Err(StoreError::RuntimeRole)
                ));
            }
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

    #[test]
    fn billium_guc_binder_emits_all_six_gucs() {
        let Ok(scope) = TenantScope::new(
            "ten_01J00000000000000000000000",
            "inst-s",
            "seller-s",
            "test",
        ) else {
            panic!("valid scope must parse");
        };
        let binder = BilliumGucBinder::new(&scope, "obs-1", "ns-1");
        let pairs = binder.guc_pairs();
        assert_eq!(
            pairs,
            vec![
                (
                    "billium.tenant_id",
                    "ten_01J00000000000000000000000".to_owned()
                ),
                ("billium.installation_ref", "inst-s".to_owned()),
                ("billium.seller_ref", "seller-s".to_owned()),
                ("billium.environment", "test".to_owned()),
                ("billium.observation_scope", "obs-1".to_owned()),
                ("billium.intent_owner_namespace", "ns-1".to_owned()),
            ]
        );
    }
}
