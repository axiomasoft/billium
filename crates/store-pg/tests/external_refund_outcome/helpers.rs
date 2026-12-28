use billium_core::{DecimalId, PrefixedUlid, ProblemCode, UtcTimestamp, scan_json_strict};
use billium_execution::{
    ArchivedCallback, CallbackState, DispatchExternalRefund, DispatchPayment, ExecutionCommand,
    ExternalRefundOutcome, ExternalRefundRequest, PaymentAction, PaymentIntent, ProviderOperation,
    ReduceCallback, RefundHoldRecord, RefundTarget, Reservation, ReserveRefundHold, VerifiedCharge,
    VerifiedMaterial,
};
use billium_ledger::{
    Allocate, AllocationSource, PaymentObservationCommand, PaymentObservationResult,
};
use billium_platform::{JsonObject, ObservationGrant, ReceiptResult};
use billium_ports::CommandBus;
use billium_store_pg::{
    ExecutionContext, ObservationContext, PaymentObservationContext, PgExecution,
    PgPaymentObservations, PgRefundHold,
};
use serde_json::{Value, json};

use super::{
    AUTH, Res, ScriptedProvider, accepted_body,
    allocation_fixture::{ACCOUNT, seed_two_line_invoice},
    cmd_id, cur,
    ledger::Ledger,
    ledger_fixture::context,
    rub,
};

pub(super) async fn execute_root_payment(
    exec: &PgExecution,
    ctx: &ExecutionContext,
    seq: u64,
    intent_ref: &str,
    op_ref: &str,
    amount: i64,
    at: UtcTimestamp,
) -> Res<Reservation> {
    let r = exec
        .dispatch(
            ctx,
            &format!("res-{op_ref}"),
            ExecutionCommand {
                id: cmd_id(seq)?,
                at,
                input: PaymentIntent {
                    source_context: "order".into(),
                    intent_ref: intent_ref.into(),
                    operation_ref: op_ref.into(),
                    merchant_revision_ref: "merchant-p-v1".into(),
                    money: rub(amount),
                },
            },
        )
        .await
        .map_err(|p| p.title)?;
    let res: Reservation = accepted_body(&r)?.decode()?;
    let d = exec
        .dispatch(
            ctx,
            &format!("disp-{op_ref}"),
            DispatchPayment {
                command: ExecutionCommand {
                    id: cmd_id(seq + 1)?,
                    at,
                    input: ProviderOperation {
                        reservation_ref: res.reservation_ref.clone(),
                        operation_ref: op_ref.into(),
                        action: PaymentAction::Execute,
                        money: rub(amount),
                    },
                },
                outcome_id: cmd_id(seq + 2)?,
            },
        )
        .await
        .map_err(|p| p.title)?;
    accepted_body(&d)?;
    Ok(res)
}

pub(super) async fn observe_root_payment(
    ledger: &Ledger,
    seq: i64,
    intent: &str,
    op: &str,
    rev: i64,
    captured: &str,
    refunded: &str,
) -> Res<PaymentObservationResult> {
    let tpl = include_str!("../fixtures/apply-gap-parked-then-drained.jsonl")
        .lines()
        .next()
        .ok_or("missing observation fixture")?;
    let mut obs: Value = serde_json::from_str(tpl)?;
    obs["sourceAuthority"] = json!(AUTH);
    obs["sellerRef"] = json!(ledger.ctx.scope.parts().2);
    obs["businessIntentRef"] = json!(intent);
    obs["operationRef"] = json!(op);
    obs["operationRevision"] = json!(rev);
    obs["sourceSequence"] = json!(seq);
    obs["eventId"] = json!(format!("01JBX5Q0Z8M3N4P7R9S6{seq:06}"));
    obs["capturedTotal"]["amount"] = json!(captured);
    obs["authorizedTotal"]["amount"] = json!(captured);
    obs["requested"]["amount"] = json!(captured);
    obs["refundedTotal"]["amount"] = json!(refunded);
    obs["contentDigest"] =
        json!(scan_json_strict(obs.to_string().as_bytes())?.envelope_digest("contentDigest")?);
    let bytes = JsonObject::encode(&obs)?.canonical()?;
    let ctx = PaymentObservationContext {
        stream: ObservationContext {
            financial: context(&ledger.ctx.scope)?,
            grant: ObservationGrant {
                channel: "payment.observation".into(),
                source: AUTH.into(),
                lineage: "L1".into(),
                partition: "part-1".into(),
                origin: None,
            },
        },
        proof: None,
    };
    let bus = PgPaymentObservations::new(ledger.store.clone(), ledger.at, vec![])?;
    let key = PrefixedUlid::from_parts("ibx", 1, 0, seq as u64)?;
    Ok(bus
        .dispatch(
            &ctx,
            key.as_str(),
            PaymentObservationCommand::Receive { bytes },
        )
        .await
        .map_err(|p| p.title)?)
}

pub(super) async fn seed_ab_allocated(
    ledger: &Ledger,
    exec: &PgExecution,
    ctx: &ExecutionContext,
    base: u64,
    tag: &str,
    obs_seq: i64,
    at: UtcTimestamp,
) -> Res<(Reservation, String, String)> {
    let (obl_a, obl_b) = (format!("obl-{tag}-a"), format!("obl-{tag}-b"));
    let (intent, op) = (format!("int-{tag}"), format!("op-{tag}"));
    seed_two_line_invoice(
        ledger,
        cur(),
        base,
        &format!("inv-{tag}"),
        &intent,
        &format!("sha256:{base:064x}"),
        [
            (&obl_a, &format!("basis-{tag}-a"), "site-a", 12_000),
            (&obl_b, &format!("basis-{tag}-b"), "site-b", 19_500),
        ],
    )
    .await?;
    let res = execute_root_payment(exec, ctx, base + 20, &intent, &op, 31_500, at).await?;
    observe_root_payment(ledger, obs_seq, &intent, &op, 1, "315.00", "0.00").await?;
    for (idx, (obl, amt)) in [(&obl_a, 12_000), (&obl_b, 19_500)].into_iter().enumerate() {
        let r = ledger
            .dispatch(
                base + 30 + idx as u64,
                &format!("alloc-{tag}-{idx}"),
                &Allocate {
                    billing_account_ref: ACCOUNT.into(),
                    allocation_ref: format!("alc-{tag}-{idx}"),
                    obligation_ref: obl.clone(),
                    source: AllocationSource::Payment {
                        source_authority: AUTH.into(),
                        operation_ref: op.clone(),
                    },
                    money: rub(amt),
                    cause: "settlement".into(),
                },
            )
            .await?;
        accepted_body(&r)?;
    }
    Ok((res, obl_a, obl_b))
}

#[expect(clippy::too_many_arguments, reason = "test helper")]
pub(super) async fn reserve_hold(
    holds: &PgRefundHold,
    ledger: &Ledger,
    seq: u64,
    key: &str,
    payment_ref: &str,
    op_ref: &str,
    amount: i64,
    policy: &str,
    target: RefundTarget,
) -> Res<RefundHoldRecord> {
    let r = holds
        .dispatch(
            &ledger.ctx,
            key,
            ExecutionCommand {
                id: cmd_id(seq)?,
                at: ledger.at,
                input: ReserveRefundHold {
                    source_authority: AUTH.into(),
                    payment_ref: payment_ref.into(),
                    operation_ref: op_ref.into(),
                    amount: rub(amount),
                    policy_version: policy.into(),
                    target,
                },
            },
        )
        .await
        .map_err(|p| p.title)?;
    Ok(accepted_body(&r)?.decode()?)
}

pub(super) async fn dispatch_refund(
    exec: &PgExecution,
    ctx: &ExecutionContext,
    seq: u64,
    key: &str,
    req: ExternalRefundRequest,
    at: UtcTimestamp,
) -> Result<ExternalRefundOutcome, ProblemCode> {
    let r = exec
        .dispatch(
            ctx,
            key,
            DispatchExternalRefund {
                command: ExecutionCommand {
                    id: cmd_id(seq).map_err(|_| ProblemCode::ValidationInvalid)?,
                    at,
                    input: req,
                },
                outcome_id: cmd_id(seq + 1).map_err(|_| ProblemCode::ValidationInvalid)?,
            },
        )
        .await
        .map_err(|p| p.code())?;
    match &r.result {
        ReceiptResult::Accepted { body, .. } => body.decode(),
        ReceiptResult::Refused(refusal) => Err(refusal.problem),
    }
}

#[expect(clippy::too_many_arguments, reason = "test helper")]
pub(super) async fn deliver_callback(
    exec: &PgExecution,
    ctx: &ExecutionContext,
    provider: &ScriptedProvider,
    seq: u64,
    archive_ref: &str,
    event_id: &str,
    charge: VerifiedCharge,
    at: UtcTimestamp,
) -> Res<Value> {
    provider.set_callback(archive_ref, charge);
    let q = exec
        .dispatch(
            ctx,
            &format!("arc-{seq}"),
            ExecutionCommand {
                id: cmd_id(seq)?,
                at,
                input: ArchivedCallback {
                    merchant_revision_ref: "merchant-p-v1".into(),
                    secure_payload_ref: archive_ref.into(),
                    payload_digest: format!("sha256:{seq:064x}"),
                    provider_event_id: event_id.into(),
                },
            },
        )
        .await
        .map_err(|p| p.title)?;
    let work: ReduceCallback = accepted_body(&q)?.decode()?;
    let red = exec
        .dispatch(
            ctx,
            &format!("red-{seq}"),
            ExecutionCommand {
                id: cmd_id(seq + 1)?,
                at,
                input: work,
            },
        )
        .await
        .map_err(|p| p.title)?;
    Ok(accepted_body(&red)?.decode()?)
}

#[expect(clippy::too_many_arguments, reason = "test helper")]
pub(super) fn make_charge(
    event_id: &str,
    effect_id: &str,
    op_ref: &str,
    action: PaymentAction,
    money: i64,
    captured: i64,
    refunded: i64,
    rev: i64,
    at: UtcTimestamp,
) -> Res<VerifiedCharge> {
    Ok(VerifiedCharge {
        provider_event_id: event_id.into(),
        stable_effect_id: effect_id.into(),
        operation_ref: op_ref.into(),
        merchant_account_ref: "acct-merchant-p".into(),
        environment: None,
        seller_ref: None,
        payer_ref: None,
        order_ref: None,
        invoice_ref: None,
        attempt_ref: None,
        money: rub(money),
        observed_at: at,
        material: VerifiedMaterial {
            state: CallbackState::Succeeded,
            action,
            provider_revision: DecimalId::new(rev)?,
            authorized_total: rub(captured),
            captured_total: rub(captured),
            refunded_total: rub(refunded),
            voided_total: rub(0),
        },
    })
}
