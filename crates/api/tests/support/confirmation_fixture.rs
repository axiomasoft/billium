use std::{
    collections::BTreeMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use billium_core::{DecimalId, PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_execution::{
    ArchivedCallback, CallbackState, CallbackVerifier, DispatchPayment, ExecutionCommand,
    InvoicePaymentRequest, LateConfirmationPolicy, MerchantRevision, PaymentAction, PaymentAttempt,
    PaymentDriver, ProviderOperation, ProviderOutcome, Reservation, VerifiedCharge,
    VerifiedMaterial,
};
use billium_ports::{CommandBus, PortFuture, SemanticQuery};
use billium_store_pg::{FinancialContext, PgExecution};
use billium_wire::{Ed25519Signer, Ed25519Verifier};
use serde_json::{Value, json};

use super::pf::{NS, Res, SELLER_P, accepted, id, post_exec, rub};

#[derive(Default)]
pub(super) struct VerifyingProvider {
    pub lose_response: AtomicBool,
    archived: Mutex<BTreeMap<String, Result<VerifiedCharge, ProblemCode>>>,
}

impl VerifyingProvider {
    pub(super) fn ok(&self, key: &str, charge: VerifiedCharge) {
        if let Ok(mut guard) = self.archived.lock() {
            guard.insert(key.into(), Ok(charge));
        }
    }
    pub(super) fn reject(&self, key: &str, code: ProblemCode) {
        if let Ok(mut guard) = self.archived.lock() {
            guard.insert(key.into(), Err(code));
        }
    }
}

impl PaymentDriver<FinancialContext> for VerifyingProvider {
    fn perform<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        Box::pin(async move {
            if self.lose_response.load(Ordering::SeqCst) {
                return Err(ProblemCode::LookupUnavailable.into());
            }
            Ok(ProviderOutcome::Confirmed)
        })
    }
    fn find<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        Box::pin(async { Err(ProblemCode::LookupUnavailable.into()) })
    }
}

impl CallbackVerifier<FinancialContext> for VerifyingProvider {
    fn verify_charge<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a MerchantRevision,
        ev: &'a ArchivedCallback,
    ) -> PortFuture<'a, VerifiedCharge> {
        Box::pin(async move {
            self.archived
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?
                .get(&ev.secure_payload_ref)
                .cloned()
                .unwrap_or(Err(ProblemCode::ReferenceUnknown))
                .map_err(Into::into)
        })
    }
}

pub(super) fn now_plus(secs: u64) -> Res<UtcTimestamp> {
    Ok(format!(
        "{:.6}",
        jiff::Timestamp::now() + std::time::Duration::from_secs(secs)
    )
    .parse()?)
}

#[expect(clippy::too_many_arguments, reason = "test verified charge builder")]
pub(super) fn make_charge(
    event_id: &str,
    eff_id: &str,
    op_ref: &str,
    order_ref: &str,
    invoice_ref: &str,
    att_ref: PrefixedUlid,
    action: PaymentAction,
    minor: i64,
    captured: i64,
    rev: i64,
    at: UtcTimestamp,
) -> Res<VerifiedCharge> {
    Ok(VerifiedCharge {
        provider_event_id: event_id.into(),
        stable_effect_id: eff_id.into(),
        operation_ref: op_ref.into(),
        merchant_account_ref: "account-p".into(),
        environment: Some("test".into()),
        seller_ref: Some(SELLER_P.into()),
        payer_ref: Some("payer-p".into()),
        order_ref: Some(order_ref.into()),
        invoice_ref: Some(invoice_ref.into()),
        attempt_ref: Some(att_ref),
        money: rub(minor)?,
        observed_at: at,
        material: VerifiedMaterial {
            state: CallbackState::Succeeded,
            action,
            provider_revision: DecimalId::new(rev)?,
            authorized_total: rub(minor)?,
            captured_total: rub(captured)?,
            refunded_total: rub(0)?,
            voided_total: rub(0)?,
        },
    })
}

#[expect(clippy::too_many_arguments, reason = "test HTTP callback helper")]
pub(super) async fn archive_and_reduce(
    app: &axum::Router,
    cs: &Ed25519Signer,
    sv: &Ed25519Verifier,
    tenant: &str,
    key: &str,
    arc_ref: &str,
    event_id: &str,
    merchant_rev: &str,
) -> Res<(u16, Value)> {
    let (st, queued) = post_exec(
        app,
        cs,
        sv,
        tenant,
        SELLER_P,
        "execution-commands",
        "execution.host.command.v1",
        Some(&format!("arc-{key}")),
        json!({
            "commandKey": format!("arc-{key}"),
            "command": {
                "operation": "archiveCallback",
                "input": {
                    "merchantRevisionRef": merchant_rev,
                    "securePayloadRef": arc_ref,
                    "payloadDigest": format!("sha256:{}", "b".repeat(64)),
                    "providerEventId": event_id
                }
            }
        }),
    )
    .await?;
    assert_eq!(st, 200);
    let evd = queued["result"]["evidenceRef"]
        .as_str()
        .ok_or("missing evidenceRef")?;
    post_exec(
        app,
        cs,
        sv,
        tenant,
        SELLER_P,
        "execution-commands",
        "execution.host.command.v1",
        Some(&format!("red-{key}")),
        json!({
            "commandKey": format!("red-{key}"),
            "command": { "operation": "reduceCallback", "input": { "evidenceRef": evd } }
        }),
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "test reserve and dispatch helper"
)]
pub(super) async fn reserve_and_start(
    exec: &PgExecution,
    ctx: &billium_store_pg::ExecutionContext,
    provider: &VerifyingProvider,
    seq: u64,
    intent: &str,
    op: &str,
    inv: &str,
    action: PaymentAction,
    allow_partial: bool,
    at: UtcTimestamp,
    dl: UtcTimestamp,
) -> Res<(Reservation, PrefixedUlid)> {
    let req = InvoicePaymentRequest {
        source_context: NS.into(),
        intent_ref: intent.into(),
        operation_ref: op.into(),
        merchant_revision_ref: "merchant-p".into(),
        billing_account_ref: "acct-p".into(),
        invoice_ref: inv.into(),
        payment_method: "card".into(),
        money: rub(31_500)?,
        deadline: dl,
        late_policy: LateConfirmationPolicy::SettlementReview,
        allow_partial_settlement: allow_partial,
    };
    let res: Reservation = accepted(
        &exec
            .dispatch(
                ctx,
                &format!("res-{op}"),
                ExecutionCommand {
                    id: id("cmd", seq)?,
                    at,
                    input: req,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?
    .decode()?;
    provider.lose_response.store(true, Ordering::SeqCst);
    let _ = exec
        .dispatch(
            ctx,
            &format!("disp-{op}"),
            DispatchPayment {
                command: ExecutionCommand {
                    id: id("cmd", seq + 1)?,
                    at,
                    input: ProviderOperation {
                        reservation_ref: res.reservation_ref.clone(),
                        operation_ref: op.into(),
                        action,
                        money: rub(31_500)?,
                    },
                },
                outcome_id: id("cmd", seq + 2)?,
            },
        )
        .await;
    let view = exec
        .execute(
            ctx,
            billium_execution::ReadInvoicePayment {
                billing_account_ref: "acct-p".into(),
                invoice_ref: inv.into(),
                new_calculation_total: None,
            },
        )
        .await
        .map_err(|p| p.title)?
        .ok_or("missing attempt view")?;
    Ok((res, view.attempt_ref.ok_or("missing attempt_ref")?))
}

pub(super) async fn check_z53_tampers(
    app_p: &axum::Router,
    cs: &Ed25519Signer,
    sv: &Ed25519Verifier,
    tenant: &str,
    provider: &VerifyingProvider,
    att_q8: &PrefixedUlid,
    at: UtcTimestamp,
) -> Res {
    let mut base = make_charge(
        "evt-t",
        "eff-q8",
        "op-q8",
        "int-q8",
        "inv-q8",
        att_q8.clone(),
        PaymentAction::Execute,
        31_500,
        31_500,
        1,
        at,
    )?;
    type Tamper<'a> = (&'a str, &'a str, fn(&mut VerifiedCharge) -> Res, &'a str);
    let tampers: &[Tamper<'_>] = &[
        (
            "amt",
            "evt-amt",
            |c| {
                let m = rub(31_499)?;
                c.money = m;
                c.material.authorized_total = m;
                c.material.captured_total = m;
                Ok(())
            },
            "amount_mismatch",
        ),
        (
            "env",
            "evt-env",
            |c| {
                c.environment = Some("prod".into());
                Ok(())
            },
            "environment_mismatch",
        ),
        (
            "sel",
            "evt-sel",
            |c| {
                c.seller_ref = Some(super::pf::SELLER_F.into());
                Ok(())
            },
            "seller_mismatch",
        ),
        (
            "cur",
            "evt-cur",
            |c| {
                let u = billium_core::Money::new(31_500, "USD".parse()?);
                let z = billium_core::Money::new(0, "USD".parse()?);
                c.money = u;
                c.material.authorized_total = u;
                c.material.captured_total = u;
                c.material.refunded_total = z;
                c.material.voided_total = z;
                Ok(())
            },
            "currency_mismatch",
        ),
        (
            "ord",
            "evt-ord",
            |c| {
                c.order_ref = Some("int-other".into());
                Ok(())
            },
            "order_mismatch",
        ),
        (
            "inv",
            "evt-inv",
            |c| {
                c.invoice_ref = Some("inv-other".into());
                Ok(())
            },
            "invoice_mismatch",
        ),
        (
            "att",
            "evt-att",
            |c| {
                c.attempt_ref = Some(id("att", 999)?);
                Ok(())
            },
            "attempt_mismatch",
        ),
        (
            "pay",
            "evt-pay",
            |c| {
                c.payer_ref = Some("payer-f".into());
                Ok(())
            },
            "payer_mismatch",
        ),
        (
            "cap",
            "evt-cap",
            |c| {
                c.material.captured_total = rub(0)?;
                Ok(())
            },
            "capture_required",
        ),
    ];
    for &(tag, evt, mutate, want_detail) in tampers {
        base.provider_event_id = evt.into();
        let mut c = base.clone();
        mutate(&mut c)?;
        let arc = format!("arc-{tag}");
        provider.ok(&arc, c);
        let (st, v) =
            archive_and_reduce(app_p, cs, sv, tenant, tag, &arc, evt, "merchant-p").await?;
        assert_eq!(
            (tag, st, v["detail"].as_str()),
            (tag, 409, Some(want_detail))
        );
    }
    Ok(())
}
