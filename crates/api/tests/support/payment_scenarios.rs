use std::sync::{Arc, atomic::Ordering};

use billium_core::{DecimalId, ProblemCode, UtcTimestamp};
use billium_execution::{
    ArchivedCallback, AttemptState, CallbackState, DispatchPayment, ExecutionCommand,
    InvoicePaymentRequest, LATE_CONFIRMATION_REASON, LateConfirmationPolicy, PaymentAction,
    PaymentArrivalDisposition, ProviderOperation, ProviderOutcome, ReadInvoicePayment,
    ReduceCallback, Reservation, VerifiedCharge, VerifiedMaterial,
};
use billium_ledger::{
    Allocate, AllocationSource, CloseSettlementIntent, DeclareSettlementIntent, NoEffectKind,
    NoEffectVerifier, PaymentObservationCommand, PaymentObservationResult, ReadInvoice,
    ReadPaymentStatus, prepare_command,
};
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{
    ExecutionContext, FinancialContext, PaymentObservationContext, PgExecution, PgFinancialRunner,
    PgPaymentObservations, PgStore, ReceivableHandler, TenantScope, TenantTx,
};
use serde_json::Value;

use super::pf::{NS, Res, StubProvider, accepted, id, rub, seed_invoice, signed_observation};

struct VerifiedNoEffect;
impl NoEffectVerifier<TenantTx> for VerifiedNoEffect {
    fn verify<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a billium_core::PrefixedUlid,
        _: &'a CloseSettlementIntent,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), ProblemCode>> + Send + 'a>>
    {
        Box::pin(async { Ok(()) })
    }
}

fn ipr(
    intent: &str,
    op: &str,
    invoice: &str,
    method: &str,
    deadline: UtcTimestamp,
) -> Res<InvoicePaymentRequest> {
    Ok(InvoicePaymentRequest {
        source_context: NS.into(),
        intent_ref: intent.into(),
        operation_ref: op.into(),
        merchant_revision_ref: "merchant-p".into(),
        billing_account_ref: "acct-p".into(),
        invoice_ref: invoice.into(),
        payment_method: method.into(),
        money: rub(31_500)?,
        deadline,
        late_policy: LateConfirmationPolicy::SettlementReview,
        allow_partial_settlement: false,
    })
}

pub(super) async fn settle_q8(
    store: &PgStore,
    scope: &TenantScope,
    fin: &FinancialContext,
    obs_bus: &PgPaymentObservations,
    obs_ctx: &PaymentObservationContext,
    winner: &Reservation,
    at: UtcTimestamp,
) -> Res {
    let decl = DeclareSettlementIntent {
        billing_account_ref: "acct-p".into(),
        business_intent_ref: winner.intent.intent_ref.clone(),
        currency: "RUB".parse()?,
        policy_version: "pro_rata_open/1".into(),
        obligation_refs: vec!["obl-a".into(), "obl-b".into()],
    };
    accepted(
        &PgFinancialRunner::new(
            store.clone(),
            ReceivableHandler::<DeclareSettlementIntent>::new(at),
        )
        .dispatch(fin, "sti-q8", prepare_command(id("cmd", 110)?, &decl)?)
        .await
        .map_err(|p| p.title)?,
    )?;
    let (obs_bytes, _) = signed_observation(
        scope,
        111,
        1,
        &winner.intent.operation_ref,
        &winner.intent.intent_ref,
        31_500,
        at,
    )?;
    assert!(matches!(
        obs_bus
            .dispatch(
                obs_ctx,
                id("ibx", 111)?.as_str(),
                PaymentObservationCommand::Receive { bytes: obs_bytes }
            )
            .await
            .map_err(|p| p.title)?,
        PaymentObservationResult::Applied(_)
    ));
    for (n, alc_ref, obl, minor) in [
        (112, "alc-a", "obl-a", 12_000),
        (113, "alc-b", "obl-b", 19_500),
    ] {
        let alc = Allocate {
            billing_account_ref: "acct-p".into(),
            obligation_ref: obl.into(),
            allocation_ref: alc_ref.into(),
            money: rub(minor)?,
            cause: "z52".into(),
            source: AllocationSource::Payment {
                source_authority: "remote-billium".into(),
                operation_ref: winner.intent.operation_ref.clone(),
            },
        };
        accepted(
            &PgFinancialRunner::new(store.clone(), ReceivableHandler::<Allocate>::new(at))
                .dispatch(fin, alc_ref, prepare_command(id("cmd", n)?, &alc)?)
                .await
                .map_err(|p| p.title)?,
        )?;
    }
    let inv_q8 = store
        .execute(
            scope,
            ReadInvoice {
                account: "acct-p".into(),
                reference: "inv-q8".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!((inv_q8.status.as_str(), inv_q8.open.minor), ("paid", 0));
    Ok(())
}

pub(super) async fn check_closed_intent(
    store: &PgStore,
    scope: &TenantScope,
    fin: &FinancialContext,
    obs_bus: &PgPaymentObservations,
    obs_ctx: PaymentObservationContext,
    at: UtcTimestamp,
) -> Res {
    let decl_c = DeclareSettlementIntent {
        billing_account_ref: "acct-p".into(),
        business_intent_ref: "int-closed".into(),
        currency: "RUB".parse()?,
        policy_version: "pro_rata_open/1".into(),
        obligation_refs: vec!["obl-c".into()],
    };
    accepted(
        &PgFinancialRunner::new(
            store.clone(),
            ReceivableHandler::<DeclareSettlementIntent>::new(at),
        )
        .dispatch(fin, "sti-c", prepare_command(id("cmd", 120)?, &decl_c)?)
        .await
        .map_err(|p| p.title)?,
    )?;
    let close_c = CloseSettlementIntent {
        billing_account_ref: "acct-p".into(),
        business_intent_ref: "int-closed".into(),
        closure_ref: "cls-1".into(),
        currency: "RUB".parse()?,
        expected_revision: 1,
        proof_kind: NoEffectKind::NotDispatched,
        evidence_ref: "evd-no-effect".into(),
        step_authorization_ref: "step-1".into(),
        cause: "closed".into(),
    };
    accepted(
        &PgFinancialRunner::new(
            store.clone(),
            ReceivableHandler::<CloseSettlementIntent>::with_no_effect_verifier(
                at,
                VerifiedNoEffect,
            ),
        )
        .dispatch(fin, "cls-c", prepare_command(id("cmd", 121)?, &close_c)?)
        .await
        .map_err(|p| p.title)?,
    )?;
    let (late_closed, _) =
        signed_observation(scope, 122, 2, "op-closed", "int-closed", 31_500, at)?;
    assert!(matches!(
        obs_bus
            .dispatch(
                &obs_ctx,
                id("ibx", 122)?.as_str(),
                PaymentObservationCommand::Receive { bytes: late_closed }
            )
            .await
            .map_err(|p| p.title)?,
        PaymentObservationResult::Applied(_)
    ));
    let closed_ps = store
        .execute(
            scope,
            ReadPaymentStatus {
                source_authority: "remote-billium".into(),
                operation_ref: "op-closed".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        (
            closed_ps.held,
            closed_ps.applied,
            closed_ps.discrepancy.as_deref()
        ),
        (true, false, Some("closed_intent_effect"))
    );
    Ok(())
}

pub(super) async fn check_decline_unlocks_new_attempt(
    exec: &PgExecution,
    ctx: &ExecutionContext,
    provider: &Arc<StubProvider>,
    at: UtcTimestamp,
    deadline: UtcTimestamp,
) -> Res {
    let r_res = accepted(
        &exec
            .dispatch(
                ctx,
                "retry-1",
                ExecutionCommand {
                    id: id("cmd", 130)?,
                    at,
                    input: ipr("int-retry-1", "op-retry-1", "inv-retry", "card", deadline)?,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?
    .decode::<Reservation>()?;
    if let Ok(mut guard) = provider.perform_outcome.lock() {
        *guard = Some(ProviderOutcome::Declined);
    }
    accepted(
        &exec
            .dispatch(
                ctx,
                "disp-retry-1",
                DispatchPayment {
                    command: ExecutionCommand {
                        id: id("cmd", 131)?,
                        at,
                        input: ProviderOperation {
                            reservation_ref: r_res.reservation_ref.clone(),
                            operation_ref: "op-retry-1".into(),
                            action: PaymentAction::Execute,
                            money: rub(31_500)?,
                        },
                    },
                    outcome_id: id("cmd", 132)?,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    let retry_view = exec
        .execute(
            ctx,
            ReadInvoicePayment {
                billing_account_ref: "acct-p".into(),
                invoice_ref: "inv-retry".into(),
                new_calculation_total: None,
            },
        )
        .await
        .map_err(|p| p.title)?
        .ok_or("missing retry view")?;
    assert_eq!(
        (retry_view.state, retry_view.new_attempt_allowed),
        (AttemptState::Declined, true)
    );
    let r_res2 = accepted(
        &exec
            .dispatch(
                ctx,
                "retry-2",
                ExecutionCommand {
                    id: id("cmd", 133)?,
                    at,
                    input: ipr("int-retry-2", "op-retry-2", "inv-retry", "sbp", deadline)?,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?
    .decode::<Reservation>()?;
    assert_ne!(r_res2.reservation_ref, r_res.reservation_ref);
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "test scenario helper")]
pub(super) async fn check_late_confirmation_hold(
    store: &PgStore,
    scope: &TenantScope,
    fin: &FinancialContext,
    exec: &PgExecution,
    ctx: &ExecutionContext,
    provider: &Arc<StubProvider>,
    at: UtcTimestamp,
    short_deadline: UtcTimestamp,
    after_dl: UtcTimestamp,
) -> Res {
    seed_invoice(
        store,
        fin,
        at,
        140,
        "inv-late",
        &[("obl-l", 31_500)],
        true,
        Some(short_deadline),
    )
    .await?;
    let late_res = accepted(
        &exec
            .dispatch(
                ctx,
                "late-res",
                ExecutionCommand {
                    id: id("cmd", 155)?,
                    at,
                    input: ipr("int-late", "op-late", "inv-late", "card", short_deadline)?,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?
    .decode::<Reservation>()?;
    provider.lose_response.store(true, Ordering::SeqCst);
    let _ = exec
        .dispatch(
            ctx,
            "late-disp",
            DispatchPayment {
                command: ExecutionCommand {
                    id: id("cmd", 156)?,
                    at,
                    input: ProviderOperation {
                        reservation_ref: late_res.reservation_ref,
                        operation_ref: "op-late".into(),
                        action: PaymentAction::Execute,
                        money: rub(31_500)?,
                    },
                },
                outcome_id: id("cmd", 157)?,
            },
        )
        .await;
    let evd = accepted(
        &exec
            .dispatch(
                ctx,
                "late-arc",
                ExecutionCommand {
                    id: id("cmd", 158)?,
                    at,
                    input: ArchivedCallback {
                        merchant_revision_ref: "merchant-p".into(),
                        secure_payload_ref: "arc-late".into(),
                        payload_digest: format!("sha256:{}", "c".repeat(64)),
                        provider_event_id: "evt-late".into(),
                    },
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?
    .decode::<ReduceCallback>()?;
    let late_att = exec
        .execute(
            ctx,
            ReadInvoicePayment {
                billing_account_ref: "acct-p".into(),
                invoice_ref: "inv-late".into(),
                new_calculation_total: None,
            },
        )
        .await
        .map_err(|p| p.title)?
        .and_then(|v| v.attempt_ref)
        .ok_or("missing late attempt_ref")?;
    provider.archive(
        "arc-late".into(),
        VerifiedCharge {
            provider_event_id: "evt-late".into(),
            stable_effect_id: "eff-late".into(),
            operation_ref: "op-late".into(),
            merchant_account_ref: "account-p".into(),
            environment: Some("test".into()),
            seller_ref: Some("seller-p".into()),
            payer_ref: Some("payer-p".into()),
            order_ref: Some("int-late".into()),
            invoice_ref: Some("inv-late".into()),
            attempt_ref: Some(late_att),
            money: rub(31_500)?,
            observed_at: after_dl,
            material: VerifiedMaterial {
                state: CallbackState::Succeeded,
                action: PaymentAction::Execute,
                provider_revision: DecimalId::new(1)?,
                authorized_total: rub(31_500)?,
                captured_total: rub(31_500)?,
                refunded_total: rub(0)?,
                voided_total: rub(0)?,
            },
        },
    );
    let reduced = accepted(
        &exec
            .dispatch(
                ctx,
                "late-red",
                ExecutionCommand {
                    id: id("cmd", 159)?,
                    at,
                    input: evd,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?
    .decode::<Value>()?;
    assert_eq!(reduced["discrepancy"]["kind"], LATE_CONFIRMATION_REASON);
    let mut tx = store.begin_read(scope).await?;
    let fin_hold: bool = sqlx::query_scalar(
        "SELECT financial_hold FROM billium_execution_capacity WHERE namespace='checkout'",
    )
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert!(fin_hold);
    let late_view = exec
        .execute(
            ctx,
            ReadInvoicePayment {
                billing_account_ref: "acct-p".into(),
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
    Ok(())
}
