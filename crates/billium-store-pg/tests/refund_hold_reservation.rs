//! PG19 integration test for E51b durable refund holds:
//! - Enforces E51d refund policy gate (`refund/1` default; fails closed on unapproved/unknown/targeted).
//! - Proves `ReadRefundAuthorization` is strictly advisory and never reserves funds.
//! - Serializes concurrent refunds and allocations under canonical payment locks without deadlocks.
//! - Covers timeout retention, definitive decline release, Z58/Z59/Z60, old `paid` delivery,
//!   `pg.restart()` durability/replay, and cross-seller RLS isolation.

use std::error::Error;

use billium_core::{
    CurrencyCode, Money, PrefixedUlid, ProblemCode, UtcTimestamp, scan_json_strict,
};
use billium_execution::{
    AttemptState, ExecutionCommand, ReadRefundCapacity, RefundCapacitySnapshot, RefundHoldRecord,
    RefundTarget, ReserveRefundHold, SettleRefundHold,
};
use billium_ledger::*;
use billium_platform::{CommandReceipt, JsonObject, ObservationGrant};
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{
    ObservationContext, PaymentObservationContext, PgPaymentObservations, PgRefundHold, TenantScope,
};
use billium_testkit::TestPg19;
use serde_json::{Value, json};

#[path = "support/active_session.rs"]
mod active_session;
#[expect(dead_code, reason = "Reuses shared allocation fixture helpers")]
#[path = "support/allocation_fixture.rs"]
mod allocation_fixture;
#[path = "support/ledger.rs"]
mod ledger;
#[path = "support/receivables.rs"]
mod ledger_fixture;
#[path = "refund_hold_reservation/scenarios.rs"]
mod scenarios;
mod support;
#[path = "refund_hold_reservation/z60.rs"]
mod z60;

use allocation_fixture::{ACCOUNT, AUTHORITY, seed_two_line_invoice};
use ledger::Ledger;
use ledger_fixture::{context, id};

pub(crate) fn cur() -> CurrencyCode {
    CurrencyCode::parse("RUB").unwrap_or_else(|_| unreachable!())
}

pub(crate) fn rub(minor: i64) -> Money {
    Money::new(minor, cur())
}

pub(crate) fn exec_cmd<T>(
    n: u64,
    at: UtcTimestamp,
    input: T,
) -> Result<ExecutionCommand<T>, ProblemCode> {
    Ok(ExecutionCommand {
        id: id(n).map_err(|_| ProblemCode::ValidationInvalid)?,
        input,
        at,
    })
}

pub(crate) async fn seed_ab(
    ledger: &Ledger,
    seq: u64,
    tag: &str,
    obl_a: &str,
    obl_b: &str,
    intent_ref: &str,
) -> Result<(), Box<dyn Error>> {
    let digest = format!("sha256:{:064x}", seq);
    seed_two_line_invoice(
        ledger,
        cur(),
        seq,
        &format!("inv-{tag}"),
        intent_ref,
        &digest,
        [
            (obl_a, &format!("basis-{tag}-a"), "site-a", 12000),
            (obl_b, &format!("basis-{tag}-b"), "site-b", 19500),
        ],
    )
    .await
}

pub(crate) async fn observe_paid(
    ledger: &Ledger,
    seq: i64,
    intent: &str,
    op: &str,
    rev: i64,
    captured: &str,
) -> Result<PaymentObservationResult, Box<dyn Error>> {
    observe_payment(ledger, seq, intent, op, rev, captured, "0.00").await
}

pub(crate) async fn observe_payment(
    ledger: &Ledger,
    seq: i64,
    intent: &str,
    op: &str,
    rev: i64,
    captured: &str,
    refunded: &str,
) -> Result<PaymentObservationResult, Box<dyn Error>> {
    let tpl = include_str!("fixtures/apply-gap-parked-then-drained.jsonl")
        .lines()
        .next()
        .ok_or("missing observation fixture")?;
    let mut obs: Value = serde_json::from_str(tpl)?;
    obs["sellerRef"] = json!(ledger.ctx.scope.parts().2);
    obs["businessIntentRef"] = json!(intent);
    obs["operationRef"] = json!(op);
    obs["operationRevision"] = json!(rev);
    obs["sourceSequence"] = json!(seq);
    obs["authorizedTotal"]["amount"] = json!(captured);
    obs["capturedTotal"]["amount"] = json!(captured);
    obs["refundedTotal"]["amount"] = json!(refunded);
    obs["eventId"] = json!(format!("01JBX5Q0Z8M3N4P7R9S6{seq:06}"));
    obs["contentDigest"] =
        json!(scan_json_strict(obs.to_string().as_bytes())?.envelope_digest("contentDigest")?);
    let ctx = PaymentObservationContext {
        proof: None,
        stream: ObservationContext {
            financial: context(&ledger.ctx.scope)?,
            grant: ObservationGrant {
                channel: "payment.observation".into(),
                source: AUTHORITY.into(),
                lineage: "L1".into(),
                partition: "part-1".into(),
                origin: None,
            },
        },
    };
    let ibx = PrefixedUlid::from_parts("ibx", 1, 0, seq.try_into()?)?;
    PgPaymentObservations::new(ledger.store.clone(), ledger.at, vec![])?
        .dispatch(
            &ctx,
            ibx.as_str(),
            PaymentObservationCommand::Receive {
                bytes: JsonObject::encode(&obs)?.canonical()?,
            },
        )
        .await
        .map_err(|p| p.title.into())
}

fn extract_body(receipt: &CommandReceipt) -> Result<&JsonObject, ProblemCode> {
    match &receipt.result {
        billium_platform::ReceiptResult::Accepted { body, .. } => Ok(body),
        billium_platform::ReceiptResult::Refused(refusal) => Err(refusal.problem),
    }
}

pub(crate) async fn allocate_line(
    ledger: &Ledger,
    cmd_n: u64,
    key: &str,
    op: &str,
    obl: &str,
    money: Money,
) -> Result<(), ProblemCode> {
    let cmd = Allocate {
        billing_account_ref: ACCOUNT.into(),
        allocation_ref: key.into(),
        obligation_ref: obl.into(),
        money,
        source: AllocationSource::Payment {
            source_authority: AUTHORITY.into(),
            operation_ref: op.into(),
        },
        cause: "confirmed_payment".into(),
    };
    let receipt = billium_store_pg::PgFinancialRunner::new(
        ledger.store.clone(),
        billium_store_pg::ReceivableHandler::<Allocate>::new(ledger.at),
    )
    .dispatch(
        &ledger.ctx,
        key,
        prepare_command(id(cmd_n).map_err(|_| ProblemCode::ValidationInvalid)?, &cmd)?,
    )
    .await
    .map_err(|p| p.code())?;
    let _ = extract_body(&receipt)?;
    Ok(())
}

pub(crate) async fn reverse_allocation(
    ledger: &Ledger,
    cmd_n: u64,
    key: &str,
    original_entry_ref: &str,
    remainder: Option<Money>,
    cause: &str,
) -> Result<(), ProblemCode> {
    let cmd = ReverseAllocation {
        billing_account_ref: ACCOUNT.into(),
        reversal_ref: key.into(),
        original_entry_ref: original_entry_ref.into(),
        remainder,
        cause: cause.into(),
    };
    let receipt = billium_store_pg::PgFinancialRunner::new(
        ledger.store.clone(),
        billium_store_pg::ReceivableHandler::<ReverseAllocation>::new(ledger.at),
    )
    .dispatch(
        &ledger.ctx,
        key,
        prepare_command(id(cmd_n).map_err(|_| ProblemCode::ValidationInvalid)?, &cmd)?,
    )
    .await
    .map_err(|p| p.code())?;
    let _ = extract_body(&receipt)?;
    Ok(())
}

pub(crate) async fn reallocate_payment(
    ledger: &Ledger,
    cmd_n: u64,
    key: &str,
    payment_ref: &str,
    refunded_minor: i64,
) -> Result<(), ProblemCode> {
    let cmd = ReallocatePayment {
        source_authority: AUTHORITY.into(),
        payment_ref: payment_ref.into(),
        refunded_minor,
        policy_version: REFUND_POLICY_LEGACY_V1.into(),
        mode: ReallocationMode::Reversal,
    };
    let receipt = billium_store_pg::PgFinancialRunner::new(
        ledger.store.clone(),
        billium_store_pg::ReceivableHandler::<ReallocatePayment>::new(ledger.at),
    )
    .dispatch(
        &ledger.ctx,
        key,
        prepare_command(id(cmd_n).map_err(|_| ProblemCode::ValidationInvalid)?, &cmd)?,
    )
    .await
    .map_err(|p| p.code())?;
    let _ = extract_body(&receipt)?;
    Ok(())
}

pub(crate) async fn reserve(
    svc: &PgRefundHold,
    ledger: &Ledger,
    cmd_n: u64,
    key: &str,
    req: ReserveRefundHold,
) -> Result<(CommandReceipt, RefundHoldRecord), ProblemCode> {
    let receipt = svc
        .dispatch(&ledger.ctx, key, exec_cmd(cmd_n, ledger.at, req)?)
        .await
        .map_err(|p| p.code())?;
    let rec: RefundHoldRecord = extract_body(&receipt)?.decode()?;
    Ok((receipt, rec))
}

pub(crate) async fn settle(
    svc: &PgRefundHold,
    ledger: &Ledger,
    cmd_n: u64,
    key: &str,
    req: SettleRefundHold,
) -> Result<(CommandReceipt, RefundHoldRecord), ProblemCode> {
    let receipt = svc
        .dispatch(&ledger.ctx, key, exec_cmd(cmd_n, ledger.at, req)?)
        .await
        .map_err(|p| p.code())?;
    let rec: RefundHoldRecord = extract_body(&receipt)?.decode()?;
    Ok((receipt, rec))
}

pub(crate) async fn snapshot(
    ledger: &Ledger,
    payment_ref: &str,
) -> Result<RefundCapacitySnapshot, ProblemCode> {
    ledger
        .store
        .execute(
            &ledger.ctx.scope,
            ReadRefundCapacity {
                source_authority: AUTHORITY.into(),
                payment_ref: payment_ref.into(),
            },
        )
        .await
        .map_err(|p| p.code())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refund_holds_enforce_e51d_policy_lock_capacity_and_pass_z58_z59_z60()
-> Result<(), Box<dyn Error>> {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let scope_p = TenantScope::new(support::TENANT, "inst-test", "seller-p", "test")?;
    let scope_f = TenantScope::new(support::TENANT, "inst-test", "seller-f", "test")?;
    active_session::install_active_session(pg, &store, &scope_p).await?;
    {
        let mut seed = store.begin_write(&scope_p).await?;
        let (tenant, installation, _, _) = scope_p.parts();
        sqlx::query(
            "INSERT INTO billium_module_state
             (id, tenant_id, installation_ref, module_id, state, config_revision, schema_version, generation)
             VALUES ('mod_01J00000000000000000000002', $1, $2, 'execution', 'accepting', 1, 1, 1)",
        )
        .bind(tenant)
        .bind(installation)
        .execute(seed.conn())
        .await?;
        seed.commit().await?;
    }
    let at: UtcTimestamp = "2026-12-27T12:00:00Z".parse()?;
    let ledger = Ledger {
        store: store.clone(),
        ctx: context(&scope_p)?,
        at,
    };
    let default_svc = PgRefundHold::new(store.clone());
    let l09_svc =
        PgRefundHold::with_approved_policy(store.clone(), REFUND_POLICY_L09_PROPORTIONAL_V1)?;

    // 1. E51d policy gate & advisory ReadRefundAuthorization (never reserves).
    seed_ab(&ledger, 10, "gate", "obl-gate-a", "obl-gate-b", "int-gate").await?;
    observe_paid(&ledger, 1, "int-gate", "pay-gate", 1, "315.00").await?;
    allocate_line(
        &ledger,
        30,
        "alc-gate-a",
        "pay-gate",
        "obl-gate-a",
        rub(12000),
    )
    .await?;
    allocate_line(
        &ledger,
        31,
        "alc-gate-b",
        "pay-gate",
        "obl-gate-b",
        rub(19500),
    )
    .await?;

    for _ in 0..2 {
        let auth = store
            .execute(
                &scope_p,
                ReadRefundAuthorization {
                    payment: ReadPaymentStatus {
                        source_authority: AUTHORITY.into(),
                        operation_ref: "pay-gate".into(),
                    },
                    requested: Some(rub(19500)),
                },
            )
            .await
            .map_err(|p| p.title)?;
        assert!(auth.allowed);
        assert_eq!(auth.normal_capacity, rub(31500));
        assert_eq!(auth.required_reallocation, rub(19500));
    }
    assert!(snapshot(&ledger, "pay-gate").await?.adjustments.is_empty());

    // Default executor approves only refund/1 -> rejects L09, unknown, and targeted refund/1.
    assert_eq!(
        reserve(
            &default_svc,
            &ledger,
            40,
            "k-gate-l09",
            ReserveRefundHold {
                source_authority: AUTHORITY.into(),
                payment_ref: "pay-gate".into(),
                operation_ref: "ref-gate-l09".into(),
                amount: rub(10500),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                target: RefundTarget::AllEligible,
            },
        )
        .await,
        Err(ProblemCode::PolicyUnknown)
    );
    assert_eq!(
        reserve(
            &default_svc,
            &ledger,
            41,
            "k-gate-unk",
            ReserveRefundHold {
                source_authority: AUTHORITY.into(),
                payment_ref: "pay-gate".into(),
                operation_ref: "ref-gate-unk".into(),
                amount: rub(100),
                policy_version: "refund/9".into(),
                target: RefundTarget::AllEligible,
            },
        )
        .await,
        Err(ProblemCode::PolicyUnknown)
    );
    assert_eq!(
        reserve(
            &default_svc,
            &ledger,
            42,
            "k-gate-tgt",
            ReserveRefundHold {
                source_authority: AUTHORITY.into(),
                payment_ref: "pay-gate".into(),
                operation_ref: "ref-gate-tgt".into(),
                amount: rub(100),
                policy_version: REFUND_POLICY_LEGACY_V1.into(),
                target: RefundTarget::SelectedLines {
                    obligation_refs: vec!["obl-gate-b".into()],
                },
            },
        )
        .await,
        Err(ProblemCode::ValidationInvalid)
    );
    assert!(snapshot(&ledger, "pay-gate").await?.adjustments.is_empty());

    // Approved legacy refund/1 payment-wide reserve succeeds with LIFO breakdown.
    let (_, legacy_rec) = reserve(
        &default_svc,
        &ledger,
        43,
        "k-gate-leg",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-gate".into(),
            operation_ref: "ref-gate-leg".into(),
            amount: rub(10500),
            policy_version: REFUND_POLICY_LEGACY_V1.into(),
            target: RefundTarget::AllEligible,
        },
    )
    .await?;
    assert_eq!(legacy_rec.state, AttemptState::Pending);
    assert_eq!(legacy_rec.plan.lines[0].share, rub(0));
    assert_eq!(legacy_rec.plan.lines[1].share, rub(10500));

    // 2. Z58, Z59, Z60, concurrency, allocation serialization, timeout/decline recovery.
    scenarios::run_z58(&ledger, &l09_svc).await?;
    scenarios::run_z59(&ledger, &l09_svc).await?;
    let z60_hold = z60::run_z60_and_concurrency(&ledger, &l09_svc).await?;
    scenarios::run_defect_regressions(&ledger, &default_svc, &l09_svc).await?;

    // 3. Durability across pg.restart(): replay returns exact original breakdown & state.
    pg.restart()?;
    let (_, restarted_store) = fixture.connect().await?;
    let restarted = Ledger {
        store: restarted_store.clone(),
        ctx: context(&scope_p)?,
        at,
    };
    let restarted_l09 = PgRefundHold::with_approved_policy(
        restarted_store.clone(),
        REFUND_POLICY_L09_PROPORTIONAL_V1,
    )?;
    let (replayed_rcpt, replayed_rec) = reserve(
        &restarted_l09,
        &restarted,
        690,
        "k-z60-replay-after-restart",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z60".into(),
            operation_ref: "ref-z60-b".into(),
            amount: rub(19500),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            target: RefundTarget::SelectedLines {
                obligation_refs: vec!["obl-z60-b".into()],
            },
        },
    )
    .await?;
    assert!(!replayed_rcpt.replayed); // new command key, deduplicated by operation_ref
    assert_eq!(replayed_rec.hold_id, z60_hold.hold_id);
    assert_eq!(replayed_rec.plan, z60_hold.plan);
    assert_eq!(replayed_rec.state, AttemptState::Confirmed);

    let after_restart = snapshot(&restarted, "pay-z60").await?;
    assert!(!after_restart.can_issue_line("obl-z60-b")?);
    assert!(after_restart.can_issue_line("obl-z60-a")?);
    assert_eq!(after_restart.total_refundable, rub(12000));
    assert_eq!(after_restart.total_refunded, rub(19500));

    // 4. Cross-seller RLS isolation: seller-f cannot read or reserve seller-p holds.
    let foreign = Ledger {
        store: restarted_store,
        ctx: context(&scope_f)?,
        at,
    };
    assert_eq!(
        snapshot(&foreign, "pay-z60").await,
        Err(ProblemCode::ReferenceUnknown)
    );
    Ok(())
}
