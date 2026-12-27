//! PG19 integration test for allocation recovery after interruption between A and B:
//! - Applies E48a distribution v1 to confirmed E47 payment observations over E43 charge-line bases.
//! - Binds one deterministic `allocation_ref` per confirmed payment part and E43 obligation.
//! - Keeps unassigned cash unallocated (Z54) and enforces split vs full-payment issuance policy.
//! - Interrupts between A and B, verifies A by reference, recovers only B (Z55), handles replay/conflict,
//!   survives PG19 restart, enforces cross-seller RLS, and verifies linked reversal rollback.

use std::error::Error;

use billium_core::{CurrencyCode, Money, ProblemCode, UtcTimestamp};
use billium_ledger::*;
use billium_store_pg::{PgPricing, TenantScope};
use billium_testkit::TestPg19;

#[path = "support/active_session.rs"]
mod active_session;
#[path = "support/allocation_fixture.rs"]
mod allocation_fixture;
#[path = "support/ledger.rs"]
mod ledger;
#[path = "support/receivables.rs"]
mod ledger_fixture;
#[path = "support/quotes.rs"]
mod quotes;
mod support;

use allocation_fixture::{
    ACCOUNT, AUTHORITY, InvoiceBindingSpec, make_execution_binder, observe_payment, read_alloc,
    read_dist, seed_and_bind_invoice, seed_two_line_invoice,
};
use ledger::Ledger;
use ledger_fixture::{accepted, context};

#[tokio::test]
async fn recovers_allocation_after_interruption_between_a_and_b_and_enforces_z54_z55()
-> Result<(), Box<dyn Error>> {
    let currency = CurrencyCode::parse("RUB")?;
    let rub = |minor| Money::new(minor, currency);
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect_with_limit(4).await?;
    let scope_p = TenantScope::new(support::TENANT, "inst-test", "seller-p", "test")?;
    let scope_f = TenantScope::new(support::TENANT, "inst-test", "seller-f", "test")?;
    active_session::install_active_session(pg, &store, &scope_p).await?;
    let mut setup = store.begin_write(&scope_p).await?;
    sqlx::query(
        "INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
         VALUES ('mod_01J00000000000000000000003',$1,'inst-test','rating','accepting',1,2,1),
                ('mod_01J00000000000000000000004',$1,'inst-test','execution','accepting',1,1,1)",
    )
    .bind(support::TENANT)
    .execute(setup.conn())
    .await?;
    setup.commit().await?;

    let at: UtcTimestamp = "2026-12-27T12:00:00Z".parse()?;
    let ledger = Ledger {
        store: store.clone(),
        ctx: context(&scope_p)?,
        at,
    };
    let (exec, exec_writer) = make_execution_binder(&store, &ledger.ctx, at, currency).await?;

    // Book E43 q8 charge (12000 for site-a-point-2, 19500 for site-b-point-5).
    let booked_q8 = quotes::book_q8(
        &PgPricing::new(store.clone()),
        &scope_p,
        ACCOUNT,
        "e48d-q8",
        1000,
        at,
    )
    .await?;
    let chg_id = booked_q8.charge_id.ok_or("missing booked charge_id")?;
    let basis_a = format_charge_line_basis(&chg_id, "site-a-point-2")?;
    let basis_b = format_charge_line_basis(&chg_id, "site-b-point-5")?;

    seed_two_line_invoice(
        &ledger,
        currency,
        10,
        "inv-q8",
        "intent-q8",
        &booked_q8.revision_digest,
        [
            ("obl-a", &basis_a, "site-a-point-2", 12_000),
            ("obl-b", &basis_b, "site-b-point-5", 19_500),
        ],
    )
    .await?;
    seed_and_bind_invoice(
        &ledger,
        &exec,
        &exec_writer,
        currency,
        InvoiceBindingSpec {
            seq: 30,
            inv_ref: "inv-z54",
            intent_ref: "intent-z54",
            op_ref: "op-z54",
            money: rub(31_500),
            allow_partial_settlement: false,
        },
        &format!("sha256:{}", "b".repeat(64)),
        [
            ("obl-z54-a", "basis-z54-a", "site", 12_000),
            ("obl-z54-b", "basis-z54-b", "site", 19_500),
        ],
    )
    .await?;
    seed_and_bind_invoice(
        &ledger,
        &exec,
        &exec_writer,
        currency,
        InvoiceBindingSpec {
            seq: 70,
            inv_ref: "inv-z54-split",
            intent_ref: "intent-z54-split",
            op_ref: "op-z54-split",
            money: rub(31_500),
            allow_partial_settlement: true,
        },
        &format!("sha256:{}", "c".repeat(64)),
        [
            ("obl-z54s-a", "basis-z54s-a", "site", 12_000),
            ("obl-z54s-b", "basis-z54s-b", "site", 19_500),
        ],
    )
    .await?;

    // Z54 (allow_partial_settlement = true): 12000 unassigned -> no issuance; assigned to A -> only A eligible, B remains 19500.
    observe_payment(&ledger, 1, "intent-z54-split", "op-z54-split", "120.00").await?;
    let d_z54s_un = read_dist(&store, &scope_p, "inv-z54-split", None).await?;
    assert!(
        d_z54s_un.conservation_ok
            && !d_z54s_un.issuance_allowed
            && d_z54s_un.eligible_lines.is_empty()
    );
    assert_eq!(
        d_z54s_un.payment.as_ref().ok_or("no pay")?.unallocated,
        rub(12_000)
    );
    assert_eq!(
        plan_confirmed_allocation_recovery(&d_z54s_un, &[], "confirmed_payment"),
        Err(ProblemCode::ValidationInvalid)
    );
    let plan_z54s = plan_confirmed_allocation_recovery(
        &d_z54s_un,
        &[AllocationAssignment {
            obligation_ref: "obl-z54s-a".into(),
            money: rub(12_000),
        }],
        "confirmed_payment",
    )?;
    accepted(
        &ledger
            .dispatch(75, "z54s-alc-a", &plan_z54s.pending_commands[0])
            .await?,
    )?;
    let d_z54s_ok = read_dist(&store, &scope_p, "inv-z54-split", None).await?;
    assert!(d_z54s_ok.conservation_ok && d_z54s_ok.issuance_allowed);
    assert_eq!(
        (
            d_z54s_ok.eligible_lines,
            d_z54s_ok.waiting_lines,
            d_z54s_ok.lines[1].remaining
        ),
        (
            vec!["obl-z54s-a".to_owned()],
            vec!["obl-z54s-b".to_owned()],
            rub(19_500)
        )
    );

    // Full reversal (remainder: None) prevents silent no-op recovery on the same confirmed_part_ref.
    accepted(
        &ledger
            .dispatch(
                76,
                "z54s-undo-a",
                &ReverseAllocation {
                    billing_account_ref: ACCOUNT.into(),
                    reversal_ref: "z54s-undo-1".into(),
                    original_entry_ref: format!(
                        "allocation:{}",
                        plan_z54s.pending_commands[0].allocation_ref
                    ),
                    remainder: None,
                    cause: "correction".into(),
                },
            )
            .await?,
    )?;
    let d_z54s_rev = read_dist(&store, &scope_p, "inv-z54-split", None).await?;
    let pay_z54s_rev = d_z54s_rev.payment.as_ref().ok_or("no z54s pay")?;
    assert!(d_z54s_rev.conservation_ok);
    assert_eq!(
        (
            pay_z54s_rev.allocated,
            pay_z54s_rev.unallocated,
            d_z54s_rev.lines[0].last_allocation_ref.as_deref()
        ),
        (rub(0), rub(12_000), Some("reversal:z54s-undo-1"))
    );
    assert_eq!(
        plan_confirmed_allocation_recovery(
            &d_z54s_rev,
            &[AllocationAssignment {
                obligation_ref: "obl-z54s-a".into(),
                money: rub(12_000),
            }],
            "confirmed_payment",
        ),
        Err(ProblemCode::IdempotencyConflict)
    );

    // Z54 (allow_partial_settlement = false): 12000 unassigned -> no allocation; assigned to A -> both wait until 31500.
    observe_payment(&ledger, 2, "intent-z54", "op-z54", "120.00").await?;
    let d_z54 = read_dist(&store, &scope_p, "inv-z54", None).await?;
    assert!(d_z54.conservation_ok && !d_z54.issuance_allowed && d_z54.eligible_lines.is_empty());
    assert_eq!(
        d_z54.payment.as_ref().ok_or("no pay")?.unallocated,
        rub(12_000)
    );
    let plan_z54 = plan_confirmed_allocation_recovery(
        &d_z54,
        &[AllocationAssignment {
            obligation_ref: "obl-z54-a".into(),
            money: rub(12_000),
        }],
        "confirmed_payment",
    )?;
    accepted(
        &ledger
            .dispatch(40, "z54-alc-a", &plan_z54.pending_commands[0])
            .await?,
    )?;
    let d_z54_full = read_dist(
        &store,
        &scope_p,
        "inv-z54",
        Some(DistributionSplitPolicy::AllowPerLine),
    )
    .await?;
    assert!(d_z54_full.conservation_ok && !d_z54_full.issuance_allowed);
    assert_eq!(d_z54_full.reason.as_deref(), Some("full_payment_required"));
    assert_eq!(
        (d_z54_full.lines[0].allocated, d_z54_full.lines[1].remaining),
        (rub(12_000), rub(19_500))
    );

    // Z55: Accept 31500, post A, interrupt before B, verify by ref, recover only B.
    observe_payment(&ledger, 3, "intent-q8", "op-q8", "315.00").await?;
    let assignments_q8 = vec![
        AllocationAssignment {
            obligation_ref: "obl-a".into(),
            money: rub(12_000),
        },
        AllocationAssignment {
            obligation_ref: "obl-b".into(),
            money: rub(19_500),
        },
    ];
    let init_plan = plan_confirmed_allocation_recovery(
        &read_dist(&store, &scope_p, "inv-q8", None).await?,
        &assignments_q8,
        "confirmed_payment",
    )?;
    assert!(init_plan.already_posted.is_empty() && init_plan.pending_commands.len() == 2);
    let (cmd_a, cmd_b) = (
        &init_plan.pending_commands[0],
        &init_plan.pending_commands[1],
    );
    assert!(cmd_a.allocation_ref != cmd_b.allocation_ref && cmd_a.source == cmd_b.source);

    // Step 1: Post A, simulate crash before B; verify A exists and B is absent.
    let res_a = ledger.dispatch(50, "q8-alc-a", cmd_a).await?;
    let receipt_a = accepted(&res_a)?;
    let rec_a = read_alloc(&store, &scope_p, &cmd_a.allocation_ref)
        .await?
        .ok_or("missing A")?;
    assert_eq!(
        (
            rec_a.obligation_ref.as_str(),
            rec_a.basis_ref.as_str(),
            rec_a.placed,
            rec_a.operation_ref.as_deref()
        ),
        ("obl-a", basis_a.as_str(), rub(12_000), Some("op-q8"))
    );
    assert!(
        read_alloc(&store, &scope_p, &cmd_b.allocation_ref)
            .await?
            .is_none()
    );

    let mid_dist = read_dist(&store, &scope_p, "inv-q8", None).await?;
    assert!(mid_dist.conservation_ok && !mid_dist.issuance_allowed);
    assert_eq!(
        mid_dist.reconciliation_status,
        AllocationReconciliationStatus::PendingAllocation
    );
    assert_eq!(mid_dist.reason.as_deref(), Some("full_payment_required"));
    let pay_mid = mid_dist.payment.as_ref().ok_or("no pay")?;
    assert_eq!(
        (pay_mid.captured, pay_mid.allocated, pay_mid.unallocated),
        (rub(31_500), rub(12_000), rub(19_500))
    );

    // Step 2: Recovery verifies A by ref and plans ONLY B.
    let rec_plan =
        plan_confirmed_allocation_recovery(&mid_dist, &assignments_q8, "confirmed_payment")?;
    assert_eq!(rec_plan.already_posted.len(), 1);
    assert_eq!(rec_plan.already_posted[0].entry_ref, rec_a.entry_ref);
    assert_eq!(
        (
            &rec_plan.pending_commands,
            rec_plan.expected_unallocated_after
        ),
        (&vec![cmd_b.clone()], rub(0))
    );

    // Replay A (new key -> identical receipt), conflict on A (wrong amount -> rejected).
    let res_a_replay = ledger.dispatch(51, "q8-alc-a-replay", cmd_a).await?;
    assert_eq!(receipt_a, accepted(&res_a_replay)?);
    let mut bad_a = cmd_a.clone();
    bad_a.money = rub(11_999);
    let conflict = ledger
        .dispatch(52, "q8-alc-a-conflict", &bad_a)
        .await
        .err()
        .ok_or("conflicting allocation_ref must be rejected")?;
    assert!(
        conflict
            .to_string()
            .contains("billium.idempotency.conflict")
    );

    // Concurrent race (button + sweep via tokio::join!) on recovered B + same-key replay -> single effect.
    let (res_b, res_b_sweep) = tokio::join!(
        ledger.dispatch(53, "q8-alc-b", &rec_plan.pending_commands[0]),
        ledger.dispatch(54, "q8-alc-b-sweep", &rec_plan.pending_commands[0]),
    );
    let (res_b, res_b_sweep) = (res_b?, res_b_sweep?);
    assert_eq!(accepted(&res_b)?, accepted(&res_b_sweep)?);
    let res_b_same_key = ledger
        .dispatch(53, "q8-alc-b", &rec_plan.pending_commands[0])
        .await?;
    assert!(res_b_same_key.replayed);
    assert_eq!(accepted(&res_b_same_key)?, accepted(&res_b)?);

    // PG19 restart durability, exact DB counts (1 payment, 2 allocations), cross-seller RLS.
    pg.restart()?;
    let (_, store_r) = fixture.connect().await?;
    let done = read_dist(&store_r, &scope_p, "inv-q8", None).await?;
    assert!(done.conservation_ok && done.issuance_allowed && done.waiting_lines.is_empty());
    assert_eq!(
        done.reconciliation_status,
        AllocationReconciliationStatus::Clear
    );
    assert_eq!(
        done.eligible_lines,
        vec!["obl-a".to_owned(), "obl-b".to_owned()]
    );
    let pay_done = done.payment.as_ref().ok_or("no pay")?;
    assert_eq!(
        (pay_done.captured, pay_done.allocated, pay_done.unallocated),
        (rub(31_500), rub(31_500), rub(0))
    );

    let rec_b = read_alloc(&store_r, &scope_p, &cmd_b.allocation_ref)
        .await?
        .ok_or("missing B")?;
    assert_eq!(
        (rec_b.source_authority, rec_b.operation_ref, rec_b.basis_ref),
        (Some(AUTHORITY.into()), Some("op-q8".into()), basis_b)
    );
    assert!(
        read_alloc(&store_r, &scope_f, &cmd_a.allocation_ref)
            .await?
            .is_none()
    );

    let mut tx = store_r.begin_read(&scope_p).await?;
    let pay_cnt: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM billium_observed_payment WHERE operation_ref='op-q8' AND parent_id IS NULL",
    )
    .fetch_one(tx.conn())
    .await?;
    let alc_cnt: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM billium_allocation a JOIN billium_observed_payment p ON p.id=a.payment_id WHERE p.operation_ref='op-q8'",
    )
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!((pay_cnt, alc_cnt), (1, 2));

    // Rollback check: correct an allocation via a separate linked ReverseAllocation.
    let ledger_r = Ledger {
        store: store_r.clone(),
        ctx: context(&scope_p)?,
        at,
    };
    let z54_entry = format!("allocation:{}", plan_z54.pending_commands[0].allocation_ref);
    accepted(
        &ledger_r
            .dispatch(
                60,
                "z54-correct",
                &ReverseAllocation {
                    billing_account_ref: ACCOUNT.into(),
                    reversal_ref: "z54-fix-1".into(),
                    original_entry_ref: z54_entry.clone(),
                    remainder: Some(rub(10_000)),
                    cause: "correction".into(),
                },
            )
            .await?,
    )?;
    let orig = read_alloc(&store_r, &scope_p, &z54_entry)
        .await?
        .ok_or("orig z54")?;
    let rev = read_alloc(&store_r, &scope_p, "reversal:z54-fix-1")
        .await?
        .ok_or("rev z54")?;
    assert_eq!(
        rev.reverses_id.as_deref(),
        Some(orig.allocation_id.as_str())
    );
    let fixed = read_dist(&store_r, &scope_p, "inv-z54", None).await?;
    let pay_fix = fixed.payment.as_ref().ok_or("no z54 pay")?;
    assert!(fixed.conservation_ok);
    assert_eq!(
        (pay_fix.captured, pay_fix.allocated, pay_fix.unallocated),
        (rub(12_000), rub(10_000), rub(2_000))
    );
    Ok(())
}
