use axum::Router;
use billium_api::{
    HostOperations, HostSpi, HttpProfile, LedgerHost, SellerBindings, router_with_host_spi,
};
use billium_core::{PrefixedUlid, UtcTimestamp};
use billium_execution::{
    DispatchPayment, ExecutionCommand, InvoicePaymentRequest, LateConfirmationPolicy,
    PaymentAction, ProviderOperation, Reservation,
};
use billium_ledger::{
    Allocate, AllocationSource, CreateInvoice, DeclareSettlementIntent, InvoiceLineInput,
    IssueInvoice, PaymentObservationCommand, PaymentObservationResult, RecordObligation,
    prepare_command,
};
use billium_platform::ObservationGrant;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{
    ExecutionContext, FinancialContext, ObservationContext, PaymentObservationContext, PgExecution,
    PgFinancialRunner, PgPaymentObservations, PgStore, ReceivableHandler, TenantScope,
};
use serde_json::{Value, json};

use super::cf::{VerifyingProvider, archive_and_reduce, make_charge};
use super::pf::{NS, Res, accepted, id, kp, post_exec, rub};
use super::support;

pub(super) fn router_with_receivables(
    store: PgStore,
    scope: TenantScope,
    exec: PgExecution,
    exec_ctx: ExecutionContext,
) -> Res<Router> {
    let (_, verifier) = kp(41, "client");
    let (signer, _) = kp(42, "server");
    let host = LedgerHost {
        store,
        context: ObservationContext {
            financial: FinancialContext {
                scope,
                session: None,
            },
            grant: ObservationGrant {
                channel: "payment.observation".into(),
                source: "remote-billium".into(),
                lineage: "L1".into(),
                partition: "p1".into(),
                origin: None,
            },
        },
        verifier,
        signer,
    };
    Ok(router_with_host_spi(
        host,
        HttpProfile::RemoteBillium,
        SellerBindings::default(),
        HostOperations {
            receivables: true,
            ..HostOperations::default()
        },
        HostSpi {
            execution: Some((exec, exec_ctx)),
            ..HostSpi::default()
        },
    )?)
}

pub(super) async fn seed_basis_invoice(
    store: &PgStore,
    fin: &FinancialContext,
    at: UtcTimestamp,
    seq: u64,
    inv_ref: &str,
    terms_digest: &str,
    lines: &[(&str, &str, &str, i64)],
) -> Res {
    for (idx, (obl_ref, basis_ref, component_ref, minor)) in lines.iter().enumerate() {
        let cmd = prepare_command(
            id("cmd", seq + idx as u64)?,
            &RecordObligation {
                billing_account_ref: "acct-p".into(),
                obligation_ref: (*obl_ref).into(),
                basis_ref: (*basis_ref).into(),
                customer_ref: "payer-p".into(),
                component_ref: (*component_ref).into(),
                money: rub(*minor)?,
                terms_digest: terms_digest.into(),
                price_version_ref: Some("price-v1".into()),
                tax_snapshot_ref: None,
                due_policy: None,
            },
        )
        .map_err(|p| format!("{p:?}"))?;
        accepted(
            &PgFinancialRunner::new(
                store.clone(),
                ReceivableHandler::<RecordObligation>::new(at),
            )
            .dispatch(fin, &format!("obl-{obl_ref}"), cmd)
            .await
            .map_err(|p| p.title)?,
        )?;
    }
    let create = prepare_command(
        id("cmd", seq + 5)?,
        &CreateInvoice {
            billing_account_ref: "acct-p".into(),
            invoice_ref: inv_ref.into(),
            customer_ref: "payer-p".into(),
            lines: lines
                .iter()
                .map(|(obl, _, _, _)| InvoiceLineInput {
                    obligation_ref: (*obl).into(),
                    tax_minor: 0,
                    snapshot: None,
                })
                .collect(),
            snapshot: None,
        },
    )
    .map_err(|p| format!("{p:?}"))?;
    accepted(
        &PgFinancialRunner::new(store.clone(), ReceivableHandler::<CreateInvoice>::new(at))
            .dispatch(fin, &format!("crt-{inv_ref}"), create)
            .await
            .map_err(|p| p.title)?,
    )?;
    let issue = prepare_command(
        id("cmd", seq + 6)?,
        &IssueInvoice {
            billing_account_ref: "acct-p".into(),
            invoice_ref: inv_ref.into(),
            expected_revision: Some(1),
        },
    )
    .map_err(|p| format!("{p:?}"))?;
    accepted(
        &PgFinancialRunner::new(store.clone(), ReceivableHandler::<IssueInvoice>::new(at))
            .dispatch(fin, &format!("iss-{inv_ref}"), issue)
            .await
            .map_err(|p| p.title)?,
    )?;
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "test observation intake helper")]
pub(super) async fn capture_and_apply_obs(
    store: &PgStore,
    fin: &FinancialContext,
    exec_cmd: &PgExecution,
    ctx_cmd: &ExecutionContext,
    app: &Router,
    provider: &VerifyingProvider,
    seq: u64,
    intent_ref: &str,
    op_ref: &str,
    inv_ref: &str,
    ev_id: &str,
    requested_minor: i64,
    captured_minor: i64,
    obligations: &[&str],
    allow_partial: bool,
    at: UtcTimestamp,
    dl: UtcTimestamp,
) -> Res<PrefixedUlid> {
    let (cs, _) = kp(41, "client");
    let (_, sv) = kp(42, "server");
    let res: Reservation = accepted(
        &exec_cmd
            .dispatch(
                ctx_cmd,
                &format!("res-{op_ref}"),
                ExecutionCommand {
                    id: id("cmd", seq)?,
                    at,
                    input: InvoicePaymentRequest {
                        source_context: NS.into(),
                        intent_ref: intent_ref.into(),
                        operation_ref: op_ref.into(),
                        merchant_revision_ref: "merchant-p".into(),
                        billing_account_ref: "acct-p".into(),
                        invoice_ref: inv_ref.into(),
                        payment_method: "card".into(),
                        money: rub(requested_minor)?,
                        deadline: dl,
                        late_policy: LateConfirmationPolicy::SettlementReview,
                        allow_partial_settlement: allow_partial,
                    },
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?
    .decode()?;
    provider
        .lose_response
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = exec_cmd
        .dispatch(
            ctx_cmd,
            &format!("disp-{op_ref}"),
            DispatchPayment {
                command: ExecutionCommand {
                    id: id("cmd", seq + 1)?,
                    at,
                    input: ProviderOperation {
                        reservation_ref: res.reservation_ref,
                        operation_ref: op_ref.into(),
                        action: PaymentAction::Execute,
                        money: rub(requested_minor)?,
                    },
                },
                outcome_id: id("cmd", seq + 2)?,
            },
        )
        .await;
    let att = exec_cmd
        .execute(
            ctx_cmd,
            billium_execution::ReadInvoicePayment {
                billing_account_ref: "acct-p".into(),
                invoice_ref: inv_ref.into(),
                new_calculation_total: None,
            },
        )
        .await
        .map_err(|p| p.title)?
        .ok_or("missing attempt view")?
        .attempt_ref
        .ok_or("missing attempt_ref")?;
    let arc = format!("arc-{ev_id}");
    provider.ok(
        &arc,
        make_charge(
            ev_id,
            &format!("eff-{op_ref}"),
            op_ref,
            intent_ref,
            inv_ref,
            att.clone(),
            PaymentAction::Execute,
            captured_minor,
            captured_minor,
            1,
            at,
        )?,
    );
    let (st, obs) = archive_and_reduce(
        app,
        &cs,
        &sv,
        support::TENANT,
        &format!("rd-{ev_id}"),
        &arc,
        ev_id,
        "merchant-p",
    )
    .await?;
    assert_eq!(st, 200, "archive_and_reduce failed for {op_ref}: {obs}");
    let obs_bus = PgPaymentObservations::new(store.clone(), at, vec![])?;
    let obs_ctx = PaymentObservationContext {
        stream: ObservationContext {
            financial: fin.clone(),
            grant: ObservationGrant {
                channel: "payment.observation".into(),
                source: "remote-billium".into(),
                lineage: obs["result"]["sourceLineage"]
                    .as_str()
                    .ok_or("missing sourceLineage")?
                    .into(),
                partition: obs["result"]["partitionRef"]
                    .as_str()
                    .ok_or("missing partitionRef")?
                    .into(),
                origin: None,
            },
        },
        proof: None,
    };
    PgFinancialRunner::new(
        store.clone(),
        ReceivableHandler::<DeclareSettlementIntent>::new(at),
    )
    .dispatch(
        fin,
        &format!("sti-{intent_ref}"),
        prepare_command(
            id("cmd", seq + 5)?,
            &DeclareSettlementIntent {
                billing_account_ref: "acct-p".into(),
                business_intent_ref: intent_ref.into(),
                currency: "RUB".parse()?,
                policy_version: "pro_rata_open/1".into(),
                obligation_refs: obligations.iter().map(|s| (*s).into()).collect(),
            },
        )?,
    )
    .await
    .map_err(|p| p.title)?;
    assert!(matches!(
        obs_bus
            .dispatch(
                &obs_ctx,
                id("ibx", seq + 6)?.as_str(),
                PaymentObservationCommand::Receive {
                    bytes: obs["result"].to_string()
                }
            )
            .await
            .map_err(|p| p.title)?,
        PaymentObservationResult::Applied(_)
    ));
    Ok(att)
}

#[expect(clippy::too_many_arguments, reason = "test allocation helper")]
pub(super) async fn allocate_line(
    store: &PgStore,
    fin: &FinancialContext,
    at: UtcTimestamp,
    seq: u64,
    alc_ref: &str,
    obl_ref: &str,
    op_ref: &str,
    minor: i64,
) -> Res {
    accepted(
        &PgFinancialRunner::new(store.clone(), ReceivableHandler::<Allocate>::new(at))
            .dispatch(
                fin,
                alc_ref,
                prepare_command(
                    id("cmd", seq)?,
                    &Allocate {
                        billing_account_ref: "acct-p".into(),
                        allocation_ref: alc_ref.into(),
                        obligation_ref: obl_ref.into(),
                        money: rub(minor)?,
                        source: AllocationSource::Payment {
                            source_authority: "remote-billium".into(),
                            operation_ref: op_ref.into(),
                        },
                        cause: "e48a".into(),
                    },
                )?,
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    Ok(())
}

pub(super) async fn query_dist(app: &Router, seller: &str, input: Value) -> Res<(u16, Value)> {
    let (cs, _) = kp(41, "client");
    let (_, sv) = kp(42, "server");
    post_exec(
        app,
        &cs,
        &sv,
        support::TENANT,
        seller,
        "receivable-queries",
        "ledger.receivable.query.v1",
        None,
        json!({"query": {"operation": "readAllocationDistribution", "input": input}}),
    )
    .await
}
