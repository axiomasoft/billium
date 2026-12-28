//! PG19 integration tests for E52b external refund single-outcome dispatch & recovery:
//! - E51d policy gate before dispatch (`refund/1` vs `l09_proportional_remaining/1`, `SelectedLines`).
//! - Z58 L09 proportional multi-step refunds, idempotent same/new `command_key` replay,
//!   amount/parameter conflict, excess rejection, exact zeroing, and definitive decline release.
//! - Z60 targeted B=19500 lost-reply recovery via `find`, `tokio::join!` concurrency race,
//!   stale `paid` and duplicate `refunded` callback deduplication, rollback mode, `pg.restart()`,
//!   and `seller-f` FORCE RLS isolation.
//! - Z62 unallocated payment series (100000 - 25000 = 75000) and duplicate callback idempotency.

use std::{
    collections::HashMap,
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use billium_core::{CurrencyCode, DecimalId, Money, PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_execution::{
    ArchivedCallback, ExecutionCommand, MerchantRevision, PaymentAttempt, PaymentDriver,
    PaymentIntent, ProviderOutcome, RegisterMerchant, VerifiedCharge, WriterAdmission, WriterLease,
};
use billium_ledger::REFUND_POLICY_L09_PROPORTIONAL_V1;
use billium_platform::{CommandReceipt, ExecutionRoute, JsonObject, ReceiptResult};
use billium_ports::{CommandBus, PortFuture};
use billium_store_pg::{
    ExecutionContext, FinancialContext, PgExecution, PgRefundHold, PgStore, TenantScope,
};
use billium_testkit::TestPg19;

#[path = "support/active_session.rs"]
mod active_session;
#[expect(dead_code, reason = "Reuses shared allocation fixture helpers")]
#[path = "support/allocation_fixture.rs"]
mod allocation_fixture;
#[path = "external_refund_outcome/helpers.rs"]
mod helpers;
#[path = "support/ledger.rs"]
mod ledger;
#[path = "support/receivables.rs"]
mod ledger_fixture;
mod support;
#[path = "external_refund_outcome/z58_decline.rs"]
mod z58_decline;
#[path = "external_refund_outcome/z60_z62.rs"]
mod z60_z62;
#[path = "external_refund_outcome/z62_rls.rs"]
mod z62_rls;

use ledger::Ledger;
use ledger_fixture::{context, id};

pub(crate) const INST: &str = "inst-test";
pub(crate) const NS: &str = "checkout";
pub(crate) const AUTH: &str = "remote-billium";
pub(crate) const SELLER_P: &str = "seller-p";
pub(crate) const SELLER_F: &str = "seller-f";
pub(crate) type Res<T = ()> = Result<T, Box<dyn Error>>;

pub(crate) fn cur() -> CurrencyCode {
    CurrencyCode::parse("RUB").unwrap_or_else(|_| unreachable!())
}

pub(crate) fn rub(minor: i64) -> Money {
    Money::new(minor, cur())
}

pub(crate) fn cmd_id(n: u64) -> Res<PrefixedUlid> {
    Ok(id(n)?)
}

pub(crate) fn merchant() -> Res<MerchantRevision> {
    Ok(MerchantRevision {
        account_ref: "acct-merchant-p".into(),
        revision_ref: "merchant-p-v1".into(),
        route: ExecutionRoute {
            executor_ref: AUTH.into(),
            routing_epoch: DecimalId::new(1)?,
        },
        credential_revision_ref: "cred-1".into(),
        credential_ref: "secret://vault/merchant-p".into(),
        driver_ref: "card".into(),
        qualification_evidence_ref: "qual-p".into(),
    })
}

pub(crate) fn lease() -> Res<WriterLease> {
    Ok(WriterLease {
        lease_ref: "lease-p-1".into(),
        owner_session_ref: "owner-1".into(),
        authority_epoch: DecimalId::new(1)?,
        expires_at: "2099-12-01T00:00:00Z".parse()?,
        merchant: merchant()?,
    })
}

pub(crate) struct TestWriter(pub(crate) WriterLease);
impl WriterAdmission<FinancialContext> for TestWriter {
    fn verify<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        namespace: &'a str,
        intent: &'a PaymentIntent,
    ) -> PortFuture<'a, WriterLease> {
        let lease = self.0.clone();
        Box::pin(async move {
            if ctx.scope.parts().2 == SELLER_P
                && namespace == NS
                && intent.merchant_revision_ref == lease.merchant.revision_ref
            {
                Ok(lease)
            } else {
                Err(ProblemCode::AuthDenied.into())
            }
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) enum PerformMode {
    Confirmed,
    DelayedConfirmed,
    Declined,
    LoseReplyAfter(ProviderOutcome),
}

#[derive(Default)]
pub(crate) struct ScriptedProvider {
    perform_calls: AtomicUsize,
    find_calls: AtomicUsize,
    modes: Mutex<HashMap<String, PerformMode>>,
    outcomes: Mutex<HashMap<String, ProviderOutcome>>,
    callbacks: Mutex<HashMap<String, VerifiedCharge>>,
}

impl ScriptedProvider {
    pub(crate) fn set_mode(&self, op_ref: &str, mode: PerformMode) {
        if let Ok(mut guard) = self.modes.lock() {
            guard.insert(op_ref.to_owned(), mode);
        }
    }

    pub(crate) fn set_callback(&self, archive_ref: &str, charge: VerifiedCharge) {
        if let Ok(mut guard) = self.callbacks.lock() {
            guard.insert(archive_ref.to_owned(), charge);
        }
    }

    pub(crate) fn performs(&self) -> usize {
        self.perform_calls.load(Ordering::SeqCst)
    }

    pub(crate) fn finds(&self) -> usize {
        self.find_calls.load(Ordering::SeqCst)
    }
}

impl PaymentDriver<FinancialContext> for ScriptedProvider {
    fn perform<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        attempt: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        let op = attempt.operation.operation_ref.clone();
        let key = attempt.attempt_ref.as_str().to_owned();
        Box::pin(async move {
            self.perform_calls.fetch_add(1, Ordering::SeqCst);
            let mode = self
                .modes
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?
                .get(&op)
                .copied()
                .unwrap_or(PerformMode::Confirmed);
            match mode {
                PerformMode::Confirmed => {
                    self.outcomes
                        .lock()
                        .map_err(|_| ProblemCode::LookupUnavailable)?
                        .insert(key, ProviderOutcome::Confirmed);
                    Ok(ProviderOutcome::Confirmed)
                }
                PerformMode::DelayedConfirmed => {
                    self.outcomes
                        .lock()
                        .map_err(|_| ProblemCode::LookupUnavailable)?
                        .insert(key, ProviderOutcome::Confirmed);
                    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                    Ok(ProviderOutcome::Confirmed)
                }
                PerformMode::Declined => {
                    self.outcomes
                        .lock()
                        .map_err(|_| ProblemCode::LookupUnavailable)?
                        .insert(key, ProviderOutcome::Declined);
                    Ok(ProviderOutcome::Declined)
                }
                PerformMode::LoseReplyAfter(actual) => {
                    self.outcomes
                        .lock()
                        .map_err(|_| ProblemCode::LookupUnavailable)?
                        .insert(key, actual);
                    Err(ProblemCode::LookupUnavailable.into())
                }
            }
        })
    }

    fn find<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        attempt: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        let key = attempt.attempt_ref.as_str().to_owned();
        Box::pin(async move {
            self.find_calls.fetch_add(1, Ordering::SeqCst);
            self.outcomes
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?
                .get(&key)
                .copied()
                .ok_or_else(|| ProblemCode::LookupUnavailable.into())
        })
    }
}

impl billium_execution::CallbackVerifier<FinancialContext> for ScriptedProvider {
    fn verify_charge<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a MerchantRevision,
        evidence: &'a ArchivedCallback,
    ) -> PortFuture<'a, VerifiedCharge> {
        let key = evidence.secure_payload_ref.clone();
        Box::pin(async move {
            self.callbacks
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?
                .get(&key)
                .cloned()
                .ok_or_else(|| ProblemCode::AuthDenied.into())
        })
    }
}

pub(crate) fn accepted_body(receipt: &CommandReceipt) -> Res<&JsonObject> {
    match &receipt.result {
        ReceiptResult::Accepted { body, .. } => Ok(body),
        ReceiptResult::Refused(r) => {
            Err(format!("unexpected refusal {:?}: {}", r.problem, r.detail).into())
        }
    }
}

async fn install_exec_module(store: &PgStore, scope: &TenantScope) -> Res {
    let mut tx = store.begin_write(scope).await?;
    sqlx::query(
        "INSERT INTO billium_module_state
         (id, tenant_id, installation_ref, module_id, state, config_revision, schema_version, generation)
         VALUES ('mod_01J00000000000000000000002', $1, $2, 'execution', 'accepting', 1, 1, 1)
         ON CONFLICT DO NOTHING",
    )
    .bind(support::TENANT)
    .bind(INST)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn register_merchant(exec: &PgExecution, op_ctx: &ExecutionContext, at: UtcTimestamp) -> Res {
    let r = exec
        .dispatch(
            op_ctx,
            "reg-merchant-p",
            ExecutionCommand {
                id: cmd_id(1)?,
                at,
                input: RegisterMerchant {
                    previous_revision_ref: None,
                    merchant: merchant()?,
                    capacity: rub(1_000_000),
                },
            },
        )
        .await
        .map_err(|p| p.title)?;
    accepted_body(&r)?;
    Ok(())
}

#[tokio::test]
async fn external_refund_z58_z60_z62_e51d_decline_race_rollback_and_rls() -> Res {
    let pg = TestPg19::shared()?;
    let fx = support::Fixture::install(pg).await?;
    let (_, store) = fx.connect().await?;
    let scope_p = TenantScope::new(support::TENANT, INST, SELLER_P, "test")?;
    let scope_f = TenantScope::new(support::TENANT, INST, SELLER_F, "test")?;
    active_session::install_active_session(pg, &store, &scope_p).await?;
    install_exec_module(&store, &scope_p).await?;

    let at: UtcTimestamp = "2026-12-27T12:00:00Z".parse()?;
    let ledger_p = Ledger {
        ctx: context(&scope_p)?,
        store: store.clone(),
        at,
    };
    let op_ctx = ExecutionContext::new(context(&scope_p)?, NS, true)?;
    let exec_ctx = ExecutionContext::new(context(&scope_p)?, NS, false)?;
    let exec_ctx_f = ExecutionContext::new(context(&scope_f)?, NS, false)?;
    let writer = Arc::new(TestWriter(lease()?));
    let provider = Arc::new(ScriptedProvider::default());
    let exec_legacy = PgExecution::new(store.clone(), Some(writer.clone()))
        .with_driver(provider.clone())
        .with_callback_verifier(provider.clone());
    register_merchant(&exec_legacy, &op_ctx, at).await?;

    let exec_l09 = PgExecution::new(store.clone(), Some(writer.clone()))
        .with_driver(provider.clone())
        .with_callback_verifier(provider.clone())
        .with_approved_refund_policy(REFUND_POLICY_L09_PROPORTIONAL_V1)?;
    let holds_l09 =
        PgRefundHold::with_approved_policy(store.clone(), REFUND_POLICY_L09_PROPORTIONAL_V1)?;
    let holds_legacy = PgRefundHold::new(store);

    z58_decline::check_e51d_z58_and_decline(
        &ledger_p,
        &exec_legacy,
        &exec_l09,
        &holds_l09,
        &holds_legacy,
        &exec_ctx,
        &provider,
        at,
    )
    .await?;
    z60_z62::check_z60_lost_reply_race_callbacks_and_rollback(
        &ledger_p, &exec_l09, &holds_l09, &exec_ctx, &writer, &provider, at,
    )
    .await?;
    z62_rls::check_z62_unallocated_and_restart_rls(
        pg,
        &fx,
        &ledger_p,
        &exec_legacy,
        &holds_legacy,
        &exec_ctx,
        &exec_ctx_f,
        &scope_p,
        &provider,
        at,
    )
    .await
}
