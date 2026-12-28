use std::error::Error;

use billium_core::{
    CurrencyCode, DecimalId, Money, ProblemCode, RoundingMode, UtcTimestamp, WireMoney,
};
use billium_execution::{
    ArchivedCallback, CallbackVerifier, DispatchPayment, ExecutionCommand, MerchantRevision,
    PaymentAction, PaymentAttempt, PaymentDriver, PaymentIntent, ProviderOutcome,
    ReadInvoicePayment, ReduceCallback, VerifiedCharge, WriterAdmission, WriterLease,
};
use billium_ledger::{
    CreateInvoice, InvoiceLineInput, IssueInvoice, RecordObligation, prepare_command,
};
use billium_ports::{CommandBus, PortFuture, SemanticQuery};
use billium_rating::{DraftQuoteInput, QuoteLine, RevRecPolicy};
use billium_store_pg::{
    ExecutionContext, FinancialContext, PgExecution, PgFinancialRunner, PgStore, ReceivableHandler,
};
use serde_json::Value;

use super::receivables::{accepted, id};

pub(super) type Res<T = ()> = Result<T, Box<dyn Error>>;
pub(super) const ACCT: &str = "acct-p";
pub(super) const NS: &str = "checkout";

pub(super) fn rub(minor: i64) -> Res<Money> {
    Ok(Money::new(minor, CurrencyCode::parse("RUB")?))
}

pub(super) struct TestWriter(pub(super) WriterLease);
impl WriterAdmission<FinancialContext> for TestWriter {
    fn verify<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a PaymentIntent,
    ) -> PortFuture<'a, WriterLease> {
        Box::pin(async move { Ok(self.0.clone()) })
    }
}

pub(super) struct TestProvider {
    archive: std::sync::Mutex<std::collections::HashMap<String, VerifiedCharge>>,
}
impl TestProvider {
    pub(super) fn new() -> Self {
        Self {
            archive: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }
    pub(super) fn store_charge(&self, handle: &str, charge: VerifiedCharge) {
        self.archive
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(handle.into(), charge);
    }
}
impl PaymentDriver<FinancialContext> for TestProvider {
    fn perform<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        Box::pin(async { Err(ProblemCode::LookupUnavailable.into()) })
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
impl CallbackVerifier<FinancialContext> for TestProvider {
    fn verify_charge<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a MerchantRevision,
        evidence: &'a ArchivedCallback,
    ) -> PortFuture<'a, VerifiedCharge> {
        let found = self
            .archive
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&evidence.secure_payload_ref)
            .cloned();
        Box::pin(async move { found.ok_or_else(|| ProblemCode::ObservationConflict.into()) })
    }
}

pub(super) fn quote_input(
    rev: &str,
    minor: i64,
    start: UtcTimestamp,
    end: UtcTimestamp,
) -> Res<DraftQuoteInput> {
    let c = CurrencyCode::parse("RUB")?;
    Ok(DraftQuoteInput {
        billing_account_ref: ACCT.into(),
        source_revision: rev.into(),
        currency: c,
        period_start: start,
        period_end: end,
        lines: vec![QuoteLine {
            line_ref: "bundle-q8".into(),
            base_amount: WireMoney::new(minor, c),
            quantity: 1,
            numerator: 1,
            denominator: 1,
            rounding_mode: RoundingMode::HalfEven,
            amount: None,
            tax_regime: "STANDARD_TAXABLE".into(),
            tax_exemption_basis: None,
            revrec_policy: RevRecPolicy::PointInTime,
        }],
        ttl_seconds: Some(DecimalId::new(3600)?),
    })
}

pub(super) async fn seed_issued_invoice(
    store: &PgStore,
    ctx: &FinancialContext,
    at: UtcTimestamp,
    seq: u64,
    inv_ref: &str,
) -> Res {
    let c = CurrencyCode::parse("RUB")?;
    let obl_ref = format!("obl-{inv_ref}");
    let rec = PgFinancialRunner::new(
        store.clone(),
        ReceivableHandler::<RecordObligation>::new(at),
    );
    accepted(
        &rec.dispatch(
            ctx,
            &obl_ref,
            prepare_command(
                id(seq)?,
                &RecordObligation {
                    billing_account_ref: ACCT.into(),
                    obligation_ref: obl_ref.clone(),
                    basis_ref: format!("basis-{obl_ref}"),
                    customer_ref: "payer-p".into(),
                    component_ref: "bundle".into(),
                    money: Money::new(31_500, c),
                    terms_digest: format!("sha256:{seq:064x}"),
                    price_version_ref: Some("price-v1".into()),
                    tax_snapshot_ref: None,
                    due_policy: None,
                },
            )?,
        )
        .await
        .map_err(|p| p.title)?,
    )?;
    let create = PgFinancialRunner::new(store.clone(), ReceivableHandler::<CreateInvoice>::new(at));
    accepted(
        &create
            .dispatch(
                ctx,
                &format!("cr-{inv_ref}"),
                prepare_command(
                    id(seq + 1)?,
                    &CreateInvoice {
                        billing_account_ref: ACCT.into(),
                        invoice_ref: inv_ref.into(),
                        customer_ref: "payer-p".into(),
                        snapshot: None,
                        lines: vec![InvoiceLineInput {
                            obligation_ref: obl_ref,
                            tax_minor: 0,
                            snapshot: None,
                        }],
                    },
                )?,
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    let issue = PgFinancialRunner::new(store.clone(), ReceivableHandler::<IssueInvoice>::new(at));
    accepted(
        &issue
            .dispatch(
                ctx,
                &format!("is-{inv_ref}"),
                prepare_command(
                    id(seq + 2)?,
                    &IssueInvoice {
                        billing_account_ref: ACCT.into(),
                        invoice_ref: inv_ref.into(),
                        expected_revision: Some(1),
                    },
                )?,
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "test fixture helper")]
pub(super) async fn reserve_invoice_attempt(
    exec: &PgExecution,
    exec_wr: &ExecutionContext,
    seq: u64,
    at: UtcTimestamp,
    deadline: UtcTimestamp,
    inv_ref: &str,
    intent_ref: &str,
    op_ref: &str,
) -> Res<billium_execution::Reservation> {
    Ok(accepted(
        &exec
            .dispatch(
                exec_wr,
                &format!("res-{op_ref}"),
                ExecutionCommand {
                    id: id(seq)?,
                    at,
                    input: billium_execution::InvoicePaymentRequest {
                        source_context: NS.into(),
                        intent_ref: intent_ref.into(),
                        operation_ref: op_ref.into(),
                        merchant_revision_ref: "merchant-p".into(),
                        billing_account_ref: ACCT.into(),
                        invoice_ref: inv_ref.into(),
                        payment_method: "card".into(),
                        money: rub(31_500)?,
                        deadline,
                        late_policy: billium_execution::LateConfirmationPolicy::SettlementReview,
                        allow_partial_settlement: false,
                    },
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?
    .decode()?)
}

#[expect(clippy::too_many_arguments, reason = "test fixture helper")]
pub(super) async fn dispatch_and_reduce(
    exec: &PgExecution,
    provider: &TestProvider,
    exec_ctx: &ExecutionContext,
    seq: u64,
    at: UtcTimestamp,
    observed_at: UtcTimestamp,
    inv_ref: &str,
    intent_ref: &str,
    op_ref: &str,
    ev_id: &str,
) -> Res<Value> {
    let view = exec
        .execute(
            exec_ctx,
            ReadInvoicePayment {
                billing_account_ref: ACCT.into(),
                invoice_ref: inv_ref.into(),
                new_calculation_total: None,
            },
        )
        .await
        .map_err(|p| p.title)?
        .ok_or("missing invoice payment view")?;
    let _ = exec
        .dispatch(
            exec_ctx,
            &format!("disp-{op_ref}"),
            DispatchPayment {
                command: ExecutionCommand {
                    id: id(seq)?,
                    at,
                    input: billium_execution::ProviderOperation {
                        reservation_ref: view.reservation_ref,
                        operation_ref: op_ref.into(),
                        action: PaymentAction::Execute,
                        money: rub(31_500)?,
                    },
                },
                outcome_id: id(seq + 1)?,
            },
        )
        .await;
    let att_ref = exec
        .execute(
            exec_ctx,
            ReadInvoicePayment {
                billing_account_ref: ACCT.into(),
                invoice_ref: inv_ref.into(),
                new_calculation_total: None,
            },
        )
        .await
        .map_err(|p| p.title)?
        .and_then(|v| v.attempt_ref)
        .ok_or("missing attempt_ref")?;
    let archived = ArchivedCallback {
        merchant_revision_ref: "merchant-p".into(),
        secure_payload_ref: format!("arc-{op_ref}"),
        payload_digest: format!("sha256:{seq:064x}"),
        provider_event_id: ev_id.into(),
    };
    let evd: ReduceCallback = accepted(
        &exec
            .dispatch(
                exec_ctx,
                &format!("intake-{op_ref}"),
                ExecutionCommand {
                    id: id(seq + 2)?,
                    at,
                    input: archived,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?
    .decode()?;
    provider.store_charge(
        &format!("arc-{op_ref}"),
        VerifiedCharge {
            provider_event_id: ev_id.into(),
            stable_effect_id: format!("eff-{op_ref}"),
            operation_ref: op_ref.into(),
            merchant_account_ref: "account-p".into(),
            environment: Some("test".into()),
            seller_ref: Some("seller-p".into()),
            payer_ref: Some("payer-p".into()),
            order_ref: Some(intent_ref.into()),
            invoice_ref: Some(inv_ref.into()),
            attempt_ref: Some(att_ref),
            money: rub(31_500)?,
            observed_at,
            material: billium_execution::VerifiedMaterial {
                state: billium_execution::CallbackState::Succeeded,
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
                exec_ctx,
                &format!("reduce-{op_ref}"),
                ExecutionCommand {
                    id: id(seq + 3)?,
                    at: observed_at,
                    input: evd,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?
    .decode::<Value>()?;
    Ok(reduced)
}
