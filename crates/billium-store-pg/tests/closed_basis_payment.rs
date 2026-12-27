//! PG19 integration checks for E50a (Z57):
//! - Active accepted quote `31500` is NOT repriced when a newer `33000` quote is drafted;
//!   booking past `expires_at` returns `QuoteStale`.
//! - Confirmed `31500` payment arriving on an already-closed (`paid`, `open = 0`) invoice triggers
//!   `closed_invoice_payment` discrepancy + `financial_hold`, stores cash effect strictly once,
//!   adds zero allocations, and reports `Refund` / `SupplementaryAgreement` (`1500`, `auto_charge=false`).
//! - Separate attempt started before deadline and confirmed after deadline without an explicit rule
//!   triggers `confirmed_after_deadline_without_rule` discrepancy + `financial_hold` while preserving
//!   both timestamps.
//! - Survives `pg.restart()` with idempotent replay and enforces FORCE RLS cross-seller isolation.

use std::{collections::BTreeSet, sync::Arc};

use billium_core::{DecimalId, ProblemCode, UtcTimestamp};
use billium_execution::{
    AttemptState, CLOSED_BASIS_REASON, ClosedBasisReason, ExecutionCommand,
    LATE_CONFIRMATION_REASON, MerchantRevision, PaymentArrivalDisposition, PaymentTimingEvidence,
    ReadInvoicePayment, Reservation, SettlementOption, TransferDecision,
    TransferToNewContractRequest, WriterLease, evaluate_closed_basis_payment,
    evaluate_transfer_to_new_contract,
};
use billium_ledger::ReadInvoice;
use billium_platform::ExecutionRoute;
use billium_ports::{CommandBus, SemanticQuery};
use billium_rating::{QuoteCommand, QuoteOp, ReadQuote};
use billium_store_pg::{ExecutionContext, PgExecution, PgPricing, TenantScope};
use billium_testkit::TestPg19;

#[path = "support/active_session.rs"]
mod active_session;
#[path = "closed_basis_payment/helpers.rs"]
mod helpers;
#[path = "support/receivables.rs"]
mod receivables;
mod support;

use helpers::{
    ACCT, NS, Res, TestProvider, TestWriter, dispatch_and_reduce, quote_input,
    reserve_invoice_attempt, rub, seed_issued_invoice,
};
use receivables::{accepted, context, id};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closed_basis_and_late_confirmation_hold_without_repricing_or_auto_charge() -> Res {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let scope_p = TenantScope::new(support::TENANT, "inst-e50a", "seller-p", "test")?;
    let scope_f = TenantScope::new(support::TENANT, "inst-e50a", "seller-f", "test")?;
    active_session::install_active_session(pg, &store, &scope_p).await?;
    {
        let mut wr = store.begin_write(&scope_p).await?;
        sqlx::query(
            "INSERT INTO billium_module_state
             (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
             VALUES ('mod_01J00000000000000000000002',$1,'inst-e50a','execution','accepting',1,1,1),
                    ('mod_01J00000000000000000000003',$1,'inst-e50a','rating','accepting',1,2,1)",
        )
        .bind(support::TENANT)
        .execute(wr.conn())
        .await?;
        wr.commit().await?;
    }

    let at: UtcTimestamp = "2026-12-27T10:00:00Z".parse()?;
    let after_ttl: UtcTimestamp = "2026-12-27T12:00:00Z".parse()?;
    let period_start: UtcTimestamp = "2027-01-01T00:00:00Z".parse()?;
    let period_end: UtcTimestamp = "2027-02-01T00:00:00Z".parse()?;
    let deadline: UtcTimestamp = "2026-12-28T00:00:00Z".parse()?;
    let after_dl: UtcTimestamp = "2026-12-28T00:05:00Z".parse()?;
    let ctx_p = context(&scope_p)?;
    let pricing = PgPricing::new(store.clone());

    // 1. Accept quote q8=31500; draft new quote q9=33000 -> q8 stays immutable (31500).
    let q8_snap: billium_rating::QuoteSnapshot = accepted(
        &pricing
            .dispatch(
                &scope_p,
                "q8-draft",
                QuoteCommand {
                    id: id(1)?,
                    received_at: at,
                    op: QuoteOp::Draft(quote_input("q8-v1", 31_500, period_start, period_end)?),
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?
    .decode()?;
    let q8_acc: billium_rating::QuoteSnapshot = accepted(
        &pricing
            .dispatch(
                &scope_p,
                "q8-accept",
                QuoteCommand {
                    id: id(2)?,
                    received_at: at,
                    op: QuoteOp::Accept(
                        q8_snap.quote_id.clone(),
                        q8_snap.revision_digest.clone(),
                        None,
                    ),
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?
    .decode()?;
    assert_eq!(
        pricing
            .dispatch(
                &scope_p,
                "q8-book-late",
                QuoteCommand {
                    id: id(3)?,
                    received_at: after_ttl,
                    op: QuoteOp::Book(q8_snap.quote_id.clone(), None),
                },
            )
            .await
            .err(),
        Some(ProblemCode::QuoteStale.into())
    );
    let _ = accepted(
        &pricing
            .dispatch(
                &scope_p,
                "q9-draft",
                QuoteCommand {
                    id: id(4)?,
                    received_at: at,
                    op: QuoteOp::Draft(quote_input("q9-v2", 33_000, period_start, period_end)?),
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    let q8_reread = pricing
        .execute(&scope_p, ReadQuote(q8_snap.quote_id))
        .await
        .map_err(|p| p.title)?
        .ok_or("missing q8")?;
    assert_eq!(q8_reread.total_amount.minor, 31_500);
    assert_eq!(q8_reread.revision_digest, q8_acc.revision_digest);

    // 2. Setup execution writer/provider and reserve closed & late invoices.
    let merchant = MerchantRevision {
        account_ref: "account-p".into(),
        revision_ref: "merchant-p".into(),
        route: ExecutionRoute {
            executor_ref: "remote-billium".into(),
            routing_epoch: DecimalId::new(1)?,
        },
        credential_revision_ref: "cred-1".into(),
        credential_ref: "secret://vault/merchant-p".into(),
        driver_ref: "card".into(),
        qualification_evidence_ref: "qual-p".into(),
    };
    let lease = WriterLease {
        lease_ref: "lease-1".into(),
        owner_session_ref: "owner-1".into(),
        authority_epoch: DecimalId::new(1)?,
        expires_at: "2099-12-01T00:00:00Z".parse()?,
        merchant: merchant.clone(),
    };
    let exec_op = ExecutionContext::new(ctx_p.clone(), NS, true)?;
    let exec_wr = ExecutionContext::new(ctx_p.clone(), NS, false)?;
    let provider = Arc::new(TestProvider::new());
    let exec = PgExecution::new(store.clone(), Some(Arc::new(TestWriter(lease))))
        .with_driver(provider.clone())
        .with_callback_verifier(provider.clone());
    accepted(
        &exec
            .dispatch(
                &exec_op,
                "install-merchant",
                ExecutionCommand {
                    id: id(10)?,
                    at,
                    input: billium_execution::RegisterMerchant {
                        previous_revision_ref: None,
                        capacity: rub(100_000)?,
                        merchant,
                    },
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;

    seed_issued_invoice(&store, &ctx_p, at, 20, "inv-closed").await?;
    // Reserve both closed and late attempts before either callback trips financial_hold.
    let _: Reservation = reserve_invoice_attempt(
        &exec,
        &exec_wr,
        30,
        at,
        deadline,
        "inv-closed",
        "int-closed",
        "op-closed",
    )
    .await?;
    seed_issued_invoice(&store, &ctx_p, at, 50, "inv-late").await?;
    let late_res = reserve_invoice_attempt(
        &exec, &exec_wr, 60, at, deadline, "inv-late", "int-late", "op-late",
    )
    .await?;
    let _ = exec
        .dispatch(
            &exec_wr,
            "disp-op-late",
            billium_execution::DispatchPayment {
                command: ExecutionCommand {
                    id: id(70)?,
                    at,
                    input: billium_execution::ProviderOperation {
                        reservation_ref: late_res.reservation_ref,
                        operation_ref: "op-late".into(),
                        action: billium_execution::PaymentAction::Execute,
                        money: rub(31_500)?,
                    },
                },
                outcome_id: id(71)?,
            },
        )
        .await;
    // Close inv-closed legitimately via customer credit + Allocate (open=0, status='paid').
    {
        let credit_runner = billium_store_pg::PgFinancialRunner::new(
            store.clone(),
            billium_store_pg::ReceivableHandler::<billium_ledger::RecordCustomerCredit>::new(at),
        );
        accepted(
            &credit_runner
                .dispatch(
                    &ctx_p,
                    "cc-close",
                    billium_ledger::prepare_command(
                        id(31)?,
                        &billium_ledger::RecordCustomerCredit {
                            billing_account_ref: ACCT.into(),
                            credit_ref: "credit-close".into(),
                            source_ref: "prepaid-close".into(),
                            money: rub(31_500)?,
                        },
                    )?,
                )
                .await
                .map_err(|p| p.title)?,
        )?;
        let alloc_runner = billium_store_pg::PgFinancialRunner::new(
            store.clone(),
            billium_store_pg::ReceivableHandler::<billium_ledger::Allocate>::new(at),
        );
        accepted(
            &alloc_runner
                .dispatch(
                    &ctx_p,
                    "alc-close",
                    billium_ledger::prepare_command(
                        id(32)?,
                        &billium_ledger::Allocate {
                            billing_account_ref: ACCT.into(),
                            allocation_ref: "alc-close".into(),
                            obligation_ref: "obl-inv-closed".into(),
                            money: rub(31_500)?,
                            source: billium_ledger::AllocationSource::CustomerCredit {
                                credit_ref: "credit-close".into(),
                            },
                            cause: "manual".into(),
                        },
                    )?,
                )
                .await
                .map_err(|p| p.title)?,
        )?;
    }
    let reduced_closed = dispatch_and_reduce(
        &exec,
        &provider,
        &exec_wr,
        40,
        at,
        at,
        "inv-closed",
        "int-closed",
        "op-closed",
        "evt-closed",
    )
    .await?;
    assert_eq!(reduced_closed["discrepancy"]["kind"], CLOSED_BASIS_REASON);

    // 3. Separate late confirmation (started before deadline, confirmed after deadline, no rule).
    let reduced_late = dispatch_and_reduce(
        &exec, &provider, &exec_wr, 72, at, after_dl, "inv-late", "int-late", "op-late", "evt-late",
    )
    .await?;
    assert_eq!(
        reduced_late["discrepancy"]["kind"],
        LATE_CONFIRMATION_REASON
    );

    let mut rd = store.begin_read(&scope_p).await?;
    let (fin_hold, effects, allocs): (bool, i64, i64) = sqlx::query_as(
        "SELECT (SELECT financial_hold FROM billium_execution_capacity WHERE namespace = $1),
                (SELECT count(*)::bigint FROM billium_execution_cash_effect),
                (SELECT count(*)::bigint FROM billium_allocation)",
    )
    .bind(NS)
    .fetch_one(rd.conn())
    .await?;
    rd.commit().await?;
    assert!(fin_hold);
    assert_eq!(effects, 2);
    // Only the prior closing allocation exists; late/closed callbacks added 0 allocations.
    assert_eq!(allocs, 1);

    // 4. pg.restart() durability, Z57 view verification, transfer guard, and FORCE RLS isolation.
    pg.restart()?;
    let (_, store2) = fixture.connect().await?;
    let exec2 = PgExecution::new(store2.clone(), None);
    let closed_view = exec2
        .execute(
            &exec_wr,
            ReadInvoicePayment {
                billing_account_ref: ACCT.into(),
                invoice_ref: "inv-closed".into(),
                new_calculation_total: Some(rub(33_000)?),
            },
        )
        .await
        .map_err(|p| p.title)?
        .ok_or("missing closed view")?;
    assert_eq!(closed_view.state, AttemptState::Confirmed);
    assert!(!closed_view.debit_allowed);
    assert!(!closed_view.issuance_allowed);
    assert_eq!(
        closed_view.arrival_disposition,
        Some(PaymentArrivalDisposition::ClosedBasisHeld {
            reason: CLOSED_BASIS_REASON.into(),
            received: rub(31_500)?,
            supplementary_due: Some(rub(1_500)?),
            auto_charge: false,
            auto_issue: false,
            options: vec![
                SettlementOption::Refund,
                SettlementOption::SupplementaryAgreement,
            ],
        })
    );
    let late_view = exec2
        .execute(
            &exec_wr,
            ReadInvoicePayment {
                billing_account_ref: ACCT.into(),
                invoice_ref: "inv-late".into(),
                new_calculation_total: None,
            },
        )
        .await
        .map_err(|p| p.title)?
        .ok_or("missing late view")?;
    assert_eq!(
        late_view.arrival_disposition,
        Some(PaymentArrivalDisposition::LateAfterDeadlineHeld {
            reason: LATE_CONFIRMATION_REASON.into(),
            received: rub(31_500)?,
            auto_charge: false,
            auto_issue: false,
        })
    );
    assert!(late_view.started_at.is_some());

    let decision = evaluate_closed_basis_payment(
        &closed_view.invoice_status,
        closed_view.invoice_open,
        closed_view.money,
        PaymentTimingEvidence {
            quote_accepted_at: q8_acc.accepted_at,
            payment_deadline: Some(closed_view.deadline),
            attempt_started_at: closed_view.started_at,
            confirmed_at: at,
            late_policy: closed_view.late_policy,
            active_contract_ref: Some("ctr-q8".into()),
            quote_revision_digest: Some(q8_acc.revision_digest),
        },
        Some(rub(33_000)?),
    )?;
    assert_eq!(decision.closure_reason, ClosedBasisReason::InvoicePaid);
    let mut keys = BTreeSet::new();
    let xfer = TransferToNewContractRequest {
        transfer_key: "xfer-closed-1".into(),
        new_contract_ref: "ctr-e31-33000".into(),
        new_contract_accepted: true,
        new_calculation_total: rub(33_000)?,
        supplementary_agreement_ref: Some("agr-1500".into()),
        pending_or_confirmed_refund_minor: 0,
    };
    assert_eq!(
        evaluate_transfer_to_new_contract(&decision, &xfer, &keys),
        Ok(TransferDecision::Approved {
            transferable: rub(31_500)?,
            supplementary_due: rub(1_500)?,
            auto_charge: false,
        })
    );
    keys.insert(xfer.transfer_key.clone());
    assert_eq!(
        evaluate_transfer_to_new_contract(&decision, &xfer, &keys),
        Ok(TransferDecision::AlreadyApplied)
    );

    let ctx_f = ExecutionContext::new(context(&scope_f)?, NS, false)?;
    assert_eq!(
        exec2
            .execute(
                &ctx_f,
                ReadInvoicePayment {
                    billing_account_ref: ACCT.into(),
                    invoice_ref: "inv-closed".into(),
                    new_calculation_total: None,
                },
            )
            .await
            .map_err(|p| p.title)?,
        None
    );

    let inv = store2
        .execute(
            &scope_p,
            ReadInvoice {
                account: ACCT.into(),
                reference: "inv-closed".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!((inv.status.as_str(), inv.open.minor), ("paid", 0));
    Ok(())
}
