//! PG19 integration test for E52e confirmed refund reallocation:
//! - Reconciles executor cumulative refund, E51b/E52b refund holds, active allocations, and E51d policy.
//! - Z73 on independent copies (A->B vs B->A): `refund/1` LIFO vs approved L09 proportional,
//!   21000 total everywhere, and fail-closed rejection of unapproved L09.
//! - Z58 full L09 sequence (10500 -> 7000 -> 14001 rejected -> exact 14000 -> 0/0), lost-response
//!   replay before and after subsequent refunds, stale cumulative total rejection, and Reversal vs
//!   CreditNote reopened debt fate.
//! - Z60 targeted B=19500 before launch, hold/ledger mismatch stop, stale `paid` replay, and
//!   separate read of original E48 distribution vs refund adjustment.
//! - Z62 unallocated payment 100000 -> refund 25000 -> `ReallocatePayment` not called, 0 debt, 75000 free.
//! - `tokio::join!` concurrency races (same key + different keys), `pg.restart()` durability,
//!   and FORCE RLS cross-seller isolation (`seller-f`).

use std::{
    error::Error,
    sync::atomic::{AtomicI64, Ordering},
};

use billium_core::{CurrencyCode, Money, PrefixedUlid, UtcTimestamp, scan_json_strict};
use billium_execution::{
    ExecutionCommand, RefundHoldOutcome, RefundTarget, ReserveRefundHold, SettleRefundHold,
};
use billium_ledger::*;
use billium_platform::{CommandReceipt, JsonObject, ObservationGrant};
use billium_ports::CommandBus;
use billium_store_pg::{
    ConfirmedRefundReallocationOutcome, ObservationContext, PaymentObservationContext,
    PgPaymentObservations, PgRefundHold, TenantScope,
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
mod support;
#[path = "confirmed_refund_reallocation/z58_z73.rs"]
mod z58_z73;
#[path = "confirmed_refund_reallocation/z60_z62_race.rs"]
mod z60_z62_race;

use allocation_fixture::{ACCOUNT, AUTHORITY, read_dist, seed_two_line_invoice};
use ledger::Ledger;
use ledger_fixture::{accepted, context, id};

pub(crate) type Res<T> = Result<T, Box<dyn Error>>;

pub(crate) fn rub(minor: i64) -> Res<Money> {
    Ok(Money::new(minor, CurrencyCode::parse("RUB")?))
}

pub(crate) fn into_reallocated(out: ConfirmedRefundReallocationOutcome) -> Res<CommandReceipt> {
    match out {
        ConfirmedRefundReallocationOutcome::Reallocated { receipt } => Ok(receipt),
        ConfirmedRefundReallocationOutcome::NoReallocationNeeded { .. } => {
            Err("expected reallocation receipt, got NoReallocationNeeded".into())
        }
    }
}

pub(crate) async fn observe_rev(
    ledger: &Ledger,
    seq: i64,
    intent: &str,
    op: &str,
    rev: i64,
    captured: &str,
    refunded: &str,
) -> Res<PaymentObservationResult> {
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
    obs["requested"]["amount"] = json!(captured);
    obs["authorizedTotal"]["amount"] = json!(captured);
    obs["capturedTotal"]["amount"] = json!(captured);
    obs["refundedTotal"]["amount"] = json!(refunded);
    obs["eventId"] = json!(format!("01JBX5Q0Z8M3N4P7R9S7{seq:06}"));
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
    let ibx = PrefixedUlid::from_parts("ibx", 1, 0, u64::try_from(seq)?)?;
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

pub(crate) async fn allocate_line(
    ledger: &Ledger,
    cmd_n: u64,
    key: &str,
    op: &str,
    obl: &str,
    money: Money,
) -> Res<()> {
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
    accepted(&ledger.dispatch(cmd_n, key, &cmd).await?)?;
    Ok(())
}

static OBS_SEQ: AtomicI64 = AtomicI64::new(1);

pub(crate) fn next_obs_seq() -> i64 {
    OBS_SEQ.fetch_add(1, Ordering::Relaxed)
}

pub(crate) async fn seed_ordered_ab(
    ledger: &Ledger,
    seq: u64,
    tag: &str,
    b_first: bool,
) -> Res<(String, String, String, String, String, i64)> {
    let cur = CurrencyCode::parse("RUB")?;
    let (inv, intent, op) = (
        format!("inv-{tag}"),
        format!("int-{tag}"),
        format!("pay-{tag}"),
    );
    let (obl_a, obl_b) = (format!("obl-{tag}-a"), format!("obl-{tag}-b"));
    let (b_a, b_b) = (format!("basis-{tag}-a"), format!("basis-{tag}-b"));
    let digest = format!("sha256:{seq:064x}");
    seed_two_line_invoice(
        ledger,
        cur,
        seq,
        &inv,
        &intent,
        &digest,
        [
            (&obl_a, &b_a, "site-a", 12_000),
            (&obl_b, &b_b, "site-b", 19_500),
        ],
    )
    .await?;
    let obs1 = next_obs_seq();
    assert!(matches!(
        observe_rev(ledger, obs1, &intent, &op, 1, "315.00", "0.00").await?,
        PaymentObservationResult::Applied(_)
    ));
    let order = if b_first {
        [(&obl_b, 19_500), (&obl_a, 12_000)]
    } else {
        [(&obl_a, 12_000), (&obl_b, 19_500)]
    };
    for (idx, (obl, amt)) in order.into_iter().enumerate() {
        allocate_line(
            ledger,
            seq + 10 + idx as u64,
            &format!("alc-{tag}-{idx}"),
            &op,
            obl,
            rub(amt)?,
        )
        .await?;
    }
    Ok((inv, intent, op, obl_a, obl_b, obs1))
}

pub(crate) async fn reserve_and_confirm_hold(
    ledger: &Ledger,
    policy: &str,
    cmd_n: u64,
    pay_ref: &str,
    op_ref: &str,
    amount: i64,
    target: RefundTarget,
) -> Res<()> {
    let svc = PgRefundHold::with_approved_policy(ledger.store.clone(), policy)?;
    let r = svc
        .dispatch(
            &ledger.ctx,
            &format!("hold-{op_ref}"),
            ExecutionCommand {
                id: id(cmd_n)?,
                at: ledger.at,
                input: ReserveRefundHold {
                    source_authority: AUTHORITY.into(),
                    payment_ref: pay_ref.into(),
                    operation_ref: op_ref.into(),
                    amount: rub(amount)?,
                    policy_version: policy.into(),
                    target,
                },
            },
        )
        .await
        .map_err(|p| p.title)?;
    accepted(&r)?;
    let s = svc
        .dispatch(
            &ledger.ctx,
            &format!("settle-{op_ref}"),
            ExecutionCommand {
                id: id(cmd_n + 1)?,
                at: ledger.at,
                input: SettleRefundHold {
                    source_authority: AUTHORITY.into(),
                    payment_ref: pay_ref.into(),
                    operation_ref: op_ref.into(),
                    outcome: RefundHoldOutcome::Confirmed {
                        evidence_ref: format!("ev-{op_ref}"),
                    },
                },
            },
        )
        .await
        .map_err(|p| p.title)?;
    accepted(&s)?;
    Ok(())
}

pub(crate) async fn line_pair(ledger: &Ledger, inv: &str, a: &str, b: &str) -> Res<(i64, i64)> {
    let dist = read_dist(&ledger.store, &ledger.ctx.scope, inv, None).await?;
    assert!(dist.conservation_ok);
    let find = |obl| {
        dist.lines
            .iter()
            .find(|l| l.obligation_ref == obl)
            .map(|l| l.allocated.minor)
    };
    Ok((find(a).ok_or("line a")?, find(b).ok_or("line b")?))
}

pub(crate) async fn alloc_count(ledger: &Ledger, op: &str) -> Res<i64> {
    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let cnt: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM billium_allocation a
         JOIN billium_observed_payment p ON p.id = a.payment_id
         WHERE p.source_authority = $1 AND p.operation_ref = $2",
    )
    .bind(AUTHORITY)
    .bind(op)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(cnt)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn confirmed_refund_reallocation_passes_z58_z60_z62_z73_races_restart_and_rls() -> Res<()> {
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
    let at: UtcTimestamp = "2026-12-27T18:00:00Z".parse()?;
    let ledger = Ledger {
        store: store.clone(),
        ctx: context(&scope_p)?,
        at,
    };

    z58_z73::verify_z73_and_z58(&ledger).await?;
    z60_z62_race::verify_z60_z62_races_restart_rls(pg, &fixture, &ledger, &scope_p, &scope_f)
        .await?;
    Ok(())
}
