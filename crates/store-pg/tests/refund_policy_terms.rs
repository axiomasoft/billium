//! PG19 integration test for E51d refund policy terms & compatibility guards:
//! - Compares active `refund/1` (LIFO `posted_seq DESC`) on PG19 against E51a L09 pure domain.
//! - Rejects unsupported policies (`l09_proportional_remaining/1`) and targeted split fields
//!   before mutating any ledger rows or sending money (zero silent fallback).
//! - Covers Z73, Z58, Z59, and Z60, legacy `refund/1` read compatibility, replay idempotency
//!   across `pg.restart()`, and cross-seller RLS isolation.

use std::error::Error;

use billium_core::{
    CurrencyCode, Money, PrefixedUlid, ProblemCode, UtcTimestamp, scan_json_strict,
};
use billium_ledger::*;
use billium_platform::{CommandReceipt, JsonObject, ObservationGrant};
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{
    ObservationContext, PaymentObservationContext, PaymentReallocation, PgFinancialRunner,
    PgPaymentObservations, TenantScope,
};
use billium_testkit::TestPg19;
use serde_json::{Value, json};

#[path = "support/active_session.rs"]
mod active_session;
#[expect(dead_code, reason = "Reuses shared allocation fixture helpers")]
#[path = "support/allocation_fixture.rs"]
mod allocation_fixture;
#[path = "refund_policy_terms/l09.rs"]
mod l09;
#[path = "support/ledger.rs"]
mod ledger;
#[path = "support/receivables.rs"]
mod ledger_fixture;
mod support;

use allocation_fixture::{ACCOUNT, AUTHORITY, read_dist, seed_two_line_invoice};
use ledger::Ledger;
use ledger_fixture::{accepted, context, id};

fn pay_status(op: &str) -> ReadPaymentStatus {
    ReadPaymentStatus {
        source_authority: AUTHORITY.into(),
        operation_ref: op.into(),
    }
}

async fn observe_rev(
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
    obs["eventId"] = json!(format!("01JBX5Q0Z8M3N4P7R9S5{seq:06}"));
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

async fn allocate_line(
    ledger: &Ledger,
    cmd_n: u64,
    key: &str,
    op: &str,
    obl: &str,
    money: Money,
) -> Result<(), Box<dyn Error>> {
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

async fn reallocate(
    ledger: &Ledger,
    cmd_n: u64,
    key: &str,
    payload: Value,
) -> Result<CommandReceipt, String> {
    let runner = PgFinancialRunner::new(
        ledger.store.clone(),
        PaymentReallocation::new(AUTHORITY.into(), ledger.at),
    );
    let cmd = prepare_command(id(cmd_n).map_err(|e| format!("{key}: {e}"))?, &payload)
        .map_err(|e| format!("{key}: {e:?}"))?;
    runner
        .dispatch(&ledger.ctx, key, cmd)
        .await
        .map_err(|p| format!("{key}: {:?}", p.code()))
}

async fn line_pair(
    ledger: &Ledger,
    inv: &str,
    a: &str,
    b: &str,
) -> Result<(i64, i64), Box<dyn Error>> {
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

async fn alloc_count(ledger: &Ledger, op: &str) -> Result<i64, Box<dyn Error>> {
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

#[tokio::test]
async fn refund_policy_terms_enforce_fail_closed_guard_and_reconcile_z58_z59_z60_z73()
-> Result<(), Box<dyn Error>> {
    let cur = CurrencyCode::parse("RUB")?;
    let rub = |m| Money::new(m, cur);
    assert!(RefundPolicyTerms::legacy_refund_v1().allows_legacy_read());
    assert!(!RefundPolicyTerms::l09_proportional_remaining_v1().allows_legacy_read());
    assert_eq!(
        verify_refund_policy_compatibility(
            REFUND_POLICY_L09_PROPORTIONAL_V1,
            REFUND_POLICY_LEGACY_V1,
            None
        ),
        Err(ProblemCode::PolicyUnknown)
    );
    l09::verify_l09_scenarios(cur)?;

    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let scope_p = TenantScope::new(support::TENANT, "inst-test", "seller-p", "test")?;
    let scope_f = TenantScope::new(support::TENANT, "inst-test", "seller-f", "test")?;
    active_session::install_active_session(pg, &store, &scope_p).await?;
    let at: UtcTimestamp = "2026-12-27T12:00:00Z".parse()?;
    let ledger = Ledger {
        store: store.clone(),
        ctx: context(&scope_p)?,
        at,
    };
    let digest = format!("sha256:{:064x}", 51);

    // Z73 copy 1 (A then B) and copy 2 (B then A) on independent invoices/payments.
    for (tag, seq, obs, first, second, exp) in [
        (
            "ab",
            10_u64,
            1_i64,
            ("obl-z73-ab-a", 12_000),
            ("obl-z73-ab-b", 19_500),
            (12_000, 9_000),
        ),
        (
            "ba",
            20_u64,
            3_i64,
            ("obl-z73-ba-b", 19_500),
            ("obl-z73-ba-a", 12_000),
            (1_500, 19_500),
        ),
    ] {
        let (inv, intent, op) = (
            format!("inv-z73-{tag}"),
            format!("int-z73-{tag}"),
            format!("pay-z73-{tag}"),
        );
        let (obl_a, obl_b) = (format!("obl-z73-{tag}-a"), format!("obl-z73-{tag}-b"));
        let lines = [
            (obl_a.as_str(), "basis-a", "site-a", 12_000),
            (obl_b.as_str(), "basis-b", "site-b", 19_500),
        ];
        let b_a = format!("basis-{tag}-a");
        let b_b = format!("basis-{tag}-b");
        let lines = [
            (lines[0].0, b_a.as_str(), lines[0].2, lines[0].3),
            (lines[1].0, b_b.as_str(), lines[1].2, lines[1].3),
        ];
        seed_two_line_invoice(&ledger, cur, seq, &inv, &intent, &digest, lines).await?;
        assert!(matches!(
            observe_rev(&ledger, obs, &intent, &op, 1, "315.00", "0.00").await?,
            PaymentObservationResult::Applied(_)
        ));
        allocate_line(
            &ledger,
            seq + 5,
            &format!("z73-{tag}-1"),
            &op,
            first.0,
            rub(first.1),
        )
        .await?;
        allocate_line(
            &ledger,
            seq + 6,
            &format!("z73-{tag}-2"),
            &op,
            second.0,
            rub(second.1),
        )
        .await?;
        assert!(matches!(
            observe_rev(&ledger, obs + 1, &intent, &op, 2, "315.00", "105.00").await?,
            PaymentObservationResult::Applied(_)
        ));
        let before = alloc_count(&ledger, &op).await?;
        let denied = reallocate(&ledger, seq + 7, &format!("z73-{tag}-l09"), json!({
            "paymentRef": op, "policyVersion": REFUND_POLICY_L09_PROPORTIONAL_V1, "mode": "reversal"
        })).await?;
        assert_eq!(accepted(&denied), Err(ProblemCode::PolicyUnknown));
        assert_eq!(alloc_count(&ledger, &op).await?, before);
        let ok = reallocate(
            &ledger,
            seq + 8,
            &format!("z73-{tag}-refund"),
            json!({
                "paymentRef": op, "policyVersion": REFUND_POLICY_LEGACY_V1, "mode": "reversal"
            }),
        )
        .await?;
        assert_eq!(accepted(&ok)?.decode::<Value>()?["excess_minor"], "10500");
        let (a, b) = line_pair(&ledger, &inv, &obl_a, &obl_b).await?;
        assert_eq!((a, b, a + b), (exp.0, exp.1, 21_000));
    }

    // Z58 PG19: +7000 releases excess=7000; 31501 holds payment.
    assert!(matches!(
        observe_rev(
            &ledger,
            5,
            "int-z73-ab",
            "pay-z73-ab",
            3,
            "315.00",
            "175.00"
        )
        .await?,
        PaymentObservationResult::Applied(_)
    ));
    let z58_pg = reallocate(
        &ledger,
        40,
        "z58-pg-175",
        json!({
            "paymentRef": "pay-z73-ab", "policyVersion": REFUND_POLICY_LEGACY_V1, "mode": "reversal"
        }),
    )
    .await?;
    assert_eq!(
        accepted(&z58_pg)?.decode::<Value>()?["excess_minor"],
        "7000"
    );
    assert_eq!(
        line_pair(&ledger, "inv-z73-ab", "obl-z73-ab-a", "obl-z73-ab-b").await?,
        (12_000, 2_000)
    );
    let _ = observe_rev(
        &ledger,
        6,
        "int-z73-ab",
        "pay-z73-ab",
        4,
        "315.00",
        "315.01",
    )
    .await?;
    let held = store
        .execute(&scope_p, pay_status("pay-z73-ab"))
        .await
        .map_err(|p| p.title)?;
    assert!(held.held && held.refunded == rub(17_500));
    assert!(!held.refund_authorization(Some(rub(1)))?.allowed);

    // Z60 PG19: targeted refund on refund/1 is rejected BEFORE mutating rows or storing a receipt.
    let z60_before = alloc_count(&ledger, "pay-z73-ba").await?;
    let denied_target = reallocate(
        &ledger,
        50,
        "z60-target",
        json!({
            "paymentRef": "pay-z73-ba", "policyVersion": REFUND_POLICY_LEGACY_V1,
            "mode": "reversal", "targetObligationRefs": ["obl-z73-ba-b"]
        }),
    )
    .await;
    assert_eq!(denied_target, Err("z60-target: ValidationInvalid".into()));
    assert_eq!(alloc_count(&ledger, "pay-z73-ba").await?, z60_before);

    // Legacy read compatibility + durability across pg.restart() + replay + RLS.
    let ba_receipt = reallocate(
        &ledger,
        28,
        "z73-ba-refund",
        json!({
            "paymentRef": "pay-z73-ba", "policyVersion": REFUND_POLICY_LEGACY_V1, "mode": "reversal"
        }),
    )
    .await?;
    assert!(ba_receipt.replayed);
    let dist_before = read_dist(&store, &scope_p, "inv-z73-ba", None).await?;
    assert!(dist_before.conservation_ok);
    pg.restart()?;
    let (_, restarted) = fixture.connect().await?;
    let restarted_ledger = Ledger {
        store: restarted.clone(),
        ctx: context(&scope_p)?,
        at,
    };
    assert_eq!(
        read_dist(&restarted, &scope_p, "inv-z73-ba", None).await?,
        dist_before
    );
    let replay_after = reallocate(
        &restarted_ledger,
        60,
        "z73-ba-refund",
        json!({
            "paymentRef": "pay-z73-ba", "policyVersion": REFUND_POLICY_LEGACY_V1, "mode": "reversal"
        }),
    )
    .await?;
    assert!(replay_after.replayed && replay_after.id == ba_receipt.id);
    assert_eq!(
        restarted
            .execute(&scope_f, pay_status("pay-z73-ba"))
            .await
            .expect_err("rls")
            .title,
        ProblemCode::ReferenceUnknown.as_str()
    );
    Ok(())
}
