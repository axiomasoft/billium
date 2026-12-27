use super::*;
use billium_execution::{
    CallbackMismatchReason, QuarantinedCallback, VerifiedCallbackExpectation,
    VerifiedCallbackRecord, match_verified_callback,
};

pub(super) fn refusal(reason: CallbackMismatchReason) -> BusinessRefusal {
    BusinessRefusal {
        problem: reason.problem_code(),
        detail: reason.as_str().into(),
    }
}

pub(super) fn refusal_reason(problem: ProblemCode, detail: &str) -> Option<&'static str> {
    if !detail.is_empty() {
        return match detail {
            "signature_invalid" => Some("signature_invalid"),
            "event_id_mismatch" => Some("event_id_mismatch"),
            "event_id_reused_with_conflict" => Some("event_id_reused_with_conflict"),
            "environment_mismatch" => Some("environment_mismatch"),
            "seller_mismatch" => Some("seller_mismatch"),
            "merchant_mismatch" => Some("merchant_mismatch"),
            "payer_mismatch" => Some("payer_mismatch"),
            "currency_mismatch" => Some("currency_mismatch"),
            "order_mismatch" => Some("order_mismatch"),
            "invoice_mismatch" => Some("invoice_mismatch"),
            "attempt_mismatch" => Some("attempt_mismatch"),
            "operation_mismatch" => Some("operation_mismatch"),
            "action_mismatch" => Some("action_mismatch"),
            "capture_required" => Some("capture_required"),
            "amount_mismatch" => Some("amount_mismatch"),
            "amount_exceeds_attempt" => Some("amount_exceeds_attempt"),
            "invalid_effect_identity" => Some("invalid_effect_identity"),
            "invalid_amount" => Some("invalid_amount"),
            "revision_conflict" => Some("revision_conflict"),
            _ => None,
        };
    }
    match problem {
        ProblemCode::AuthDenied => Some("signature_invalid"),
        ProblemCode::ObservationConflict => Some("revision_conflict"),
        ProblemCode::MoneyCurrencyMismatch => Some("currency_mismatch"),
        _ => None,
    }
}

/// Build the expectation from tenant scope, optional E46 invoice binding, and invoice owner.
pub(super) async fn load_expectation(
    tx: &mut TenantTx,
    ctx: &ExecutionContext,
    namespace: &str,
    reservation_ref: &str,
) -> Result<VerifiedCallbackExpectation, ProblemCode> {
    let row: Option<(String, String, bool)> = sqlx::query_as(
        "SELECT b.invoice_ref, i.customer_ref, b.allow_partial_settlement
         FROM billium_execution_invoice_binding b
         JOIN billium_invoice i
           ON i.id = b.invoice_id
          AND i.billing_account_ref = b.billing_account_ref
         WHERE b.namespace = $1 AND b.reservation_ref = $2",
    )
    .bind(namespace)
    .bind(reservation_ref)
    .fetch_optional(tx.conn())
    .await
    .map_err(unavailable)?;
    let (_, _, seller, env) = ctx.financial.scope.parts();
    Ok(match row {
        Some((invoice_ref, payer_ref, allow_partial_settlement)) => VerifiedCallbackExpectation {
            environment: env.into(),
            seller_ref: seller.into(),
            payer_ref: Some(payer_ref),
            invoice_ref: Some(invoice_ref),
            allow_partial_settlement,
            require_invoice_coordinates: true,
        },
        None => VerifiedCallbackExpectation {
            environment: env.into(),
            seller_ref: seller.into(),
            payer_ref: None,
            invoice_ref: None,
            allow_partial_settlement: false,
            require_invoice_coordinates: false,
        },
    })
}

/// Reject reuse of an already-accepted provider event ID for a different operation or payload.
pub(super) async fn check_event_id_conflict(
    tx: &mut TenantTx,
    namespace: &str,
    charge: &VerifiedCharge,
) -> Result<(), BusinessRefusal> {
    let existing: Option<(String, String)> = sqlx::query_as(
        "SELECT m.operation_ref, m.material
         FROM billium_execution_callback_material m
         JOIN billium_execution_provider_evidence e ON e.id = m.evidence_ref
         WHERE m.namespace = $1 AND e.provider_event_id = $2
         ORDER BY m.provider_revision DESC LIMIT 1",
    )
    .bind(namespace)
    .bind(&charge.provider_event_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(unavailable)?;
    let Some((op_ref, raw)) = existing else {
        return Ok(());
    };
    let prior = stored_charge(&raw)?;
    if op_ref == charge.operation_ref && prior.money.currency != charge.money.currency {
        return Err(refusal(CallbackMismatchReason::CurrencyMismatch));
    }
    if op_ref == charge.operation_ref && prior.money.minor != charge.money.minor {
        return Err(refusal(CallbackMismatchReason::AmountMismatch));
    }
    if op_ref != charge.operation_ref
        || prior.merchant_account_ref != charge.merchant_account_ref
        || prior.money.currency != charge.money.currency
        || prior.money.minor != charge.money.minor
        || prior.stable_effect_id != charge.stable_effect_id
        || prior.material.action != charge.material.action
        || prior.material.state != charge.material.state
    {
        return Err(refusal(CallbackMismatchReason::EventIdReusedWithConflict));
    }
    Ok(())
}

/// Validate a verified charge strictly against custody frame, attempt, and scope/invoice binding.
pub(super) async fn validate_strict(
    tx: &mut TenantTx,
    ctx: &ExecutionContext,
    frame: &ArchivedCallback,
    charge: &VerifiedCharge,
    attempt: &PaymentAttempt,
) -> Result<VerifiedCallbackExpectation, BusinessRefusal> {
    let expected = load_expectation(
        tx,
        ctx,
        &ctx.namespace,
        attempt.reservation.reservation_ref.as_str(),
    )
    .await?;
    check_event_id_conflict(tx, &ctx.namespace, charge).await?;
    match_verified_callback(frame, charge, attempt, &expected).map_err(refusal)?;
    Ok(expected)
}

/// Inspect a reduction outcome and record an immutable quarantine row when refused for mismatch or signature failure.
#[expect(
    clippy::too_many_arguments,
    reason = "Quarantine record captures the exact custody, correlation, and outcome fields"
)]
pub(super) async fn record_if_refused(
    store: &crate::PgStore,
    ctx: &ExecutionContext,
    work: &ReduceCallback,
    frame: &ArchivedCallback,
    operation_ref: Option<&str>,
    attempt_ref: Option<&str>,
    result: &Result<CommandReceipt, billium_core::ProblemDetails>,
    at: UtcTimestamp,
) {
    let info = match result {
        Ok(receipt) => match &receipt.result {
            billium_platform::ReceiptResult::Refused(refusal) => {
                refusal_reason(refusal.problem, &refusal.detail)
                    .map(|reason| (reason, refusal.detail.as_str()))
            }
            billium_platform::ReceiptResult::Accepted { .. } => None,
        },
        Err(prob) => refusal_reason(prob.code(), "").map(|reason| (reason, prob.title.as_str())),
    };
    if let Some((reason, detail)) = info {
        let _ = record_quarantine(
            store,
            ctx,
            work,
            frame,
            operation_ref,
            attempt_ref,
            reason,
            detail,
            at,
        )
        .await;
    }
}

/// Persist an isolated callback record outside the rolled-back financial savepoint.
#[expect(
    clippy::too_many_arguments,
    reason = "Quarantine record captures the exact custody, correlation, and reason fields"
)]
pub(super) async fn record_quarantine(
    store: &crate::PgStore,
    ctx: &ExecutionContext,
    work: &ReduceCallback,
    frame: &ArchivedCallback,
    operation_ref: Option<&str>,
    attempt_ref: Option<&str>,
    reason: &str,
    detail: &str,
    at: UtcTimestamp,
) -> Result<(), ProblemCode> {
    let mut tx = store
        .begin_write(&ctx.financial.scope)
        .await
        .map_err(|p| problem(p).code())?;
    sqlx::query(
        "INSERT INTO billium_execution_callback_quarantine
         (evidence_ref,namespace,provider_event_id,operation_ref,attempt_ref,reason,detail,recorded_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8::text::timestamptz)
         ON CONFLICT (evidence_ref) DO NOTHING",
    )
    .bind(work.evidence_ref.as_str())
    .bind(&ctx.namespace)
    .bind(&frame.provider_event_id)
    .bind(operation_ref)
    .bind(attempt_ref)
    .bind(reason)
    .bind(detail)
    .bind(at.to_string())
    .execute(tx.conn())
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(|p| problem(p).code())?;
    Ok(())
}

/// Load accepted verified callback revisions and isolated/quarantined responses for an operation.
pub(in crate::adapters::execution) async fn load_callback_history(
    tx: &mut TenantTx,
    namespace: &str,
    operation_ref: &str,
) -> Result<(Vec<VerifiedCallbackRecord>, Vec<QuarantinedCallback>), ProblemCode> {
    let verified_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT evidence_ref, material FROM billium_execution_callback_material
         WHERE namespace = $1 AND operation_ref = $2
         ORDER BY provider_revision ASC, evidence_ref ASC",
    )
    .bind(namespace)
    .bind(operation_ref)
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)?;
    let mut verified = Vec::with_capacity(verified_rows.len());
    for (evd_raw, mat_raw) in verified_rows {
        let charge = stored_charge(&mat_raw)?;
        verified.push(VerifiedCallbackRecord {
            evidence_ref: billium_core::PrefixedUlid::parse(&evd_raw)
                .map_err(|_| ProblemCode::LookupUnavailable)?,
            provider_event_id: charge.provider_event_id,
            operation_ref: charge.operation_ref,
            state: charge.material.state,
            money: charge.money,
            provider_revision: charge.material.provider_revision,
        });
    }
    type QuarantineRow = (
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        String,
        String,
    );
    let q_rows: Vec<QuarantineRow> = sqlx::query_as(
        "SELECT evidence_ref, provider_event_id, operation_ref, attempt_ref, reason, detail,
                    to_char(recorded_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
             FROM billium_execution_callback_quarantine
             WHERE namespace = $1 AND (operation_ref = $2 OR operation_ref IS NULL)
             ORDER BY recorded_at ASC, evidence_ref ASC",
    )
    .bind(namespace)
    .bind(operation_ref)
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)?;
    let mut quarantined = Vec::with_capacity(q_rows.len());
    for (evd, evt, op, att, reason, detail, rec_at) in q_rows {
        quarantined.push(QuarantinedCallback {
            evidence_ref: billium_core::PrefixedUlid::parse(&evd)
                .map_err(|_| ProblemCode::LookupUnavailable)?,
            provider_event_id: evt,
            operation_ref: op,
            attempt_ref: att
                .as_deref()
                .map(billium_core::PrefixedUlid::parse)
                .transpose()
                .map_err(|_| ProblemCode::LookupUnavailable)?,
            reason,
            detail,
            recorded_at: rec_at.parse().map_err(|_| ProblemCode::LookupUnavailable)?,
        });
    }
    Ok((verified, quarantined))
}
