//! PostgreSQL 19 storage for billing installations and seller-scoped operations.
#![forbid(unsafe_code)]

mod adapters;
mod application;
mod domain;
mod ports;

pub use adapters::{
    AckAdmission, AckAdmissionAction, AckAdmissionState, AckOutcome, AckReceipt, AckState,
    AckTransitionCommand, AckTransitionRecord, AdmittedAckFacts, ReadAckAttempt, ReadAckOutcome,
    ReadAckState, ReadAckTransition,
};
pub use adapters::{
    BackfillReceiptLookup, BillingSchema, BilliumGucBinder, GucBinder, InboxQuery,
    ObservationContext, ObservationProof, OutboxWatermark, ParitoneMigrationReport,
    PaymentObservationContext, PgFeed, PgFinancialRunner, PgInbox, PgPaymentObservations, PgRelay,
    PgStore, PruneEvents, ReadOutboxWatermark, ReceivableHandler, RefundReconciler, RelayReport,
    ReserveHttpNonce, StoreError, TaintTracker, TenantTx, migrate_platform,
    migrate_platform_paritone,
};
pub use adapters::{
    BalanceDelta, CheckServerAdmission, ConfirmedRefundReallocationOutcome,
    ConfirmedRefundReallocationRequest, OperationalMetrics, PaymentReallocation,
    PgRefundReallocator, ReadOperationalMetrics, ReadReallocationReceipt, StoreMetricsSnapshot,
};
pub use application::CommandLeaseEpoch;
pub use domain::{AdoptedSession, FinancialContext, TenantScope};
pub use ports::SemanticQuery;

pub use adapters::{
    CurrentRoute, LookupIntent, ModuleOperator, ModuleTransition, PgAuthorityRouter,
    PgModuleLifecycle, PreviewModule, ReadModule, RoutingChange, RoutingCommand, RoutingContext,
    SeedIntent, TransitionModule,
};

pub use adapters::{PgUsage, UsageContext};

/// Check the host's adopted session and both module barriers for observation intake.
pub struct CheckLedgerAdmission;

/// Payment status, including authenticated source evidence, at one PG snapshot.
pub struct ReadLedgerPayment(pub String);

pub use adapters::{
    ConfiguredRender, PgDocumentRendering, PgDocuments, PgPricing, PgSchedule, RenderCoordinates,
};

pub use adapters::{ExecutionContext, PgExecution, PgFiscal, PgRefundHold, ReadReservation};

pub use adapters::{PgCollection, PgDunning};

pub use adapters::PgHistory;

pub use domain::{CapabilityFlags, MultiSellerScope};
#[path = "adapters/host_tasks.rs"]
mod host_tasks;
#[path = "adapters/journal_seq.rs"]
mod journal_seq;
#[path = "adapters/seller_registry.rs"]
pub mod multiseller;

pub use host_tasks::LeasedTask;
pub use journal_seq::{Admission, CommandIdentity};

#[cfg(test)]
mod seller_policy_tests {
    #[test]
    fn every_seller_table_is_in_the_forced_policy_loop() {
        let migration = include_str!("../migrations/20261214_multiseller_rls_host_tasks.sql");
        let (tables, policies) = migration.split_once("-- Enable + FORCE RLS").unwrap();
        let (targets, statements) = policies.split_once("LOOP").unwrap();
        let policy = statements.split_once("END LOOP").unwrap().0;
        let mut count = 0;
        for ddl in tables.split("CREATE TABLE IF NOT EXISTS ").skip(1) {
            let (columns, _) = ddl.split_once(");").unwrap();
            if columns.contains("seller_ref") {
                count += 1;
                let table = columns.split_whitespace().next().unwrap();
                assert!(targets.contains(&format!("'{table}'")), "{table}");
                for required in [
                    "ENABLE ROW LEVEL SECURITY",
                    "FORCE ROW LEVEL SECURITY",
                    "FOR ALL TO billium_app",
                    "USING (",
                    "WITH CHECK (",
                ] {
                    assert!(policy.contains(required), "{table}: {required}");
                }
                let isolation = policy
                    .split_once("CREATE POLICY p_seller_isolation")
                    .unwrap()
                    .1;
                for column in ["tenant_id", "installation_ref", "environment", "seller_ref"] {
                    let check = format!("{column} = (SELECT billium_guc('app.{column}'))");
                    assert_eq!(
                        isolation
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .matches(&check)
                            .count(),
                        2,
                        "{table}: {column}"
                    );
                }
            }
        }
        assert_eq!(count, 8);
        assert!(tables.contains("val IS NULL OR val = ''"));
        assert!(!policies.contains("current_setting("));
    }
}
