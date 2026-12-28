use super::{
    ExecutionContext, PgExecution, applied,
    invoice_payment_query::{binding_by_id, latest_binding, load_invoice, parse_ts},
    prepare, problem,
    reservation::lookup,
    with_prefix,
};
use crate::{PgFinancialRunner, TenantTx};
use billium_core::{Money, ProblemCode, UtcTimestamp};
use billium_execution::{
    ExecutionCommand, InvoicePaymentRequest, MerchantRevision, Reservation, ReserveDecision,
    WriterLease, evaluate_invoice_attempt, reserve_capacity, verify_lease,
};
use billium_platform::{
    AppliedCommand, BusinessRefusal, CommandReceipt, FinancialCommand, FinancialOperation,
    JsonObject,
};
use billium_ports::{CommandBus, PortFuture};

const MODULES: &[&str] = &["platform", "ledger", "execution"];
const CLASS: &str = "execution.invoice_payment.reserved.v1";

struct ReserveInvoice<'a> {
    ctx: &'a ExecutionContext,
    at: UtcTimestamp,
    lease: Result<WriterLease, ProblemCode>,
    active_driver: Option<&'a str>,
    allowed_methods: Option<&'a [String]>,
}

impl FinancialOperation<TenantTx> for ReserveInvoice<'_> {
    const KIND: &'static str = "execution.invoice_payment.reserve.v1";
    const MODULES: &'static [&'static str] = MODULES;

    async fn apply(
        &self,
        tx: &mut TenantTx,
        cmd: &FinancialCommand,
    ) -> Result<AppliedCommand, BusinessRefusal> {
        let req: InvoicePaymentRequest = cmd.input().decode()?;
        req.validate()?;
        let ns = &self.ctx.namespace;
        // Lock invoice BEFORE execution capacity consistently across all callers.
        let invoice = load_invoice(tx, &req.billing_account_ref, &req.invoice_ref, true)
            .await?
            .ok_or(ProblemCode::ReferenceUnknown)?;
        let (revision, currency, available, held, now): (String, String, i64, bool, String) =
            sqlx::query_as(
                "SELECT revision_ref, currency, ceiling_minor - held_minor, financial_hold,
                 to_char(clock_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
                 FROM billium_execution_capacity WHERE namespace = $1 FOR UPDATE",
            )
            .bind(ns)
            .fetch_optional(tx.conn())
            .await
            .map_err(|e| tx.unavailable(e))?
            .ok_or(ProblemCode::RecoveryRequired)?;
        let now = parse_ts(now)?;

        if let Some((stored, _, prior)) =
            binding_by_id(tx, ns, &req.intent_ref, &req.operation_ref).await?
            && evaluate_invoice_attempt(&req, &invoice.basis, Some(&prior), &[], now)?
                == ReserveDecision::ReplayExisting
        {
            return Ok(applied(
                cmd,
                CLASS,
                JsonObject::encode(&stored)?,
                self.at,
                false,
            )?);
        }
        if lookup(tx, ns, &req.source_context, &req.intent_ref)
            .await?
            .is_some()
        {
            return Err(ProblemCode::IdempotencyConflict.into());
        }
        let latest = latest_binding(tx, ns, &req.billing_account_ref, &invoice.id).await?;
        let merchant_body: String = sqlx::query_scalar(
            "SELECT body FROM billium_execution_merchant_revision WHERE namespace=$1 AND revision_ref=$2",
        )
        .bind(ns)
        .bind(revision)
        .fetch_one(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?;
        let merchant: MerchantRevision = JsonObject::parse(merchant_body.as_bytes())?.decode()?;
        let allowed: Vec<&str> = match self.allowed_methods {
            Some(list) => list.iter().map(String::as_str).collect(),
            None => vec![merchant.driver_ref.as_str()],
        };
        if evaluate_invoice_attempt(
            &req,
            &invoice.basis,
            latest.as_ref().map(|(_, _, p)| p),
            &allowed,
            now,
        )? == ReserveDecision::ReplayExisting
        {
            let (stored, _, _) = latest.ok_or(ProblemCode::LookupUnavailable)?;
            return Ok(applied(
                cmd,
                CLASS,
                JsonObject::encode(&stored)?,
                self.at,
                false,
            )?);
        }
        if held {
            return Err(ProblemCode::RecoveryRequired.into());
        }
        let lease = self.lease.as_ref().map_err(|p| *p)?;
        let session = self
            .ctx
            .financial
            .session
            .as_ref()
            .ok_or(ProblemCode::RecoveryRequired)?;
        if self
            .active_driver
            .is_some_and(|driver| driver != merchant.driver_ref)
        {
            return Err(ProblemCode::CapabilityUnsupported.into());
        }
        let intent = req.to_payment_intent();
        verify_lease(
            lease,
            &merchant,
            &intent,
            &session.owner_session_ref,
            session.authority_epoch,
            now,
        )?;
        let currency = currency
            .parse()
            .map_err(|_| ProblemCode::LookupUnavailable)?;
        reserve_capacity(Money::new(available, currency), intent.money)?;

        let reservation = Reservation {
            reservation_ref: with_prefix(cmd.id(), "exe")?,
            intent,
            admission: lease.clone(),
        };
        let body = JsonObject::encode(&reservation)?;
        let rows = sqlx::query(
            "INSERT INTO billium_execution_reservation (id,namespace,revision_ref,source_context,intent_ref,operation_ref,body)
             SELECT $1,$2,$3,$4,$5,$6,$7 WHERE NOT EXISTS (
               SELECT FROM billium_execution_attempt WHERE namespace=$2 AND operation_ref=$6
             ) ON CONFLICT DO NOTHING",
        )
        .bind(reservation.reservation_ref.as_str())
        .bind(ns)
        .bind(&merchant.revision_ref)
        .bind(&reservation.intent.source_context)
        .bind(&reservation.intent.intent_ref)
        .bind(&reservation.intent.operation_ref)
        .bind(body.canonical()?)
        .execute(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?
        .rows_affected();
        if rows != 1 {
            return Err(ProblemCode::IdempotencyConflict.into());
        }
        sqlx::query(
            "INSERT INTO billium_execution_invoice_binding
             (reservation_ref,namespace,billing_account_ref,currency,invoice_id,invoice_ref,payment_method,deadline,late_policy,allow_partial_settlement)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8::text::timestamptz,$9,$10)",
        )
        .bind(reservation.reservation_ref.as_str())
        .bind(ns)
        .bind(&req.billing_account_ref)
        .bind(req.money.currency.as_str())
        .bind(&invoice.id)
        .bind(&req.invoice_ref)
        .bind(&req.payment_method)
        .bind(req.deadline.to_string())
        .bind(req.late_policy.as_str())
        .bind(req.allow_partial_settlement)
        .execute(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?;
        sqlx::query(
            "UPDATE billium_execution_capacity SET held_minor=held_minor+$1 WHERE namespace=$2",
        )
        .bind(reservation.intent.money.minor)
        .bind(ns)
        .execute(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?;
        Ok(applied(cmd, CLASS, body, self.at, true)?)
    }

    async fn project(
        &self,
        _: &mut TenantTx,
        _: &FinancialCommand,
        _: &AppliedCommand,
    ) -> Result<(), ProblemCode> {
        Ok(())
    }
}

impl CommandBus<ExecutionCommand<InvoicePaymentRequest>> for PgExecution {
    type Context = ExecutionContext;
    type Receipt = CommandReceipt;

    fn dispatch<'a>(
        &'a self,
        ctx: &'a ExecutionContext,
        key: &'a str,
        request: ExecutionCommand<InvoicePaymentRequest>,
    ) -> PortFuture<'a, CommandReceipt> {
        Box::pin(async move {
            let input = request.input;
            let (cmd, key) = prepare(
                request.id,
                &[&ctx.financial.scope.installation, &ctx.namespace],
                key,
                &input,
            )?;
            let intent = input.to_payment_intent();
            let existing = {
                let mut tx = self
                    .store
                    .begin_read(&ctx.financial.scope)
                    .await
                    .map_err(problem)?;
                let found = binding_by_id(
                    &mut tx,
                    &ctx.namespace,
                    &input.intent_ref,
                    &input.operation_ref,
                )
                .await?
                .is_some();
                tx.commit().await.map_err(problem)?;
                found
            };
            let lease = match (&self.writer, existing, &ctx.financial.session) {
                (Some(host), false, Some(_)) => host
                    .verify(&ctx.financial, &ctx.namespace, &intent)
                    .await
                    .map_err(|p| p.code()),
                _ => Err(ProblemCode::RecoveryRequired),
            };
            PgFinancialRunner::new(
                self.store.clone(),
                ReserveInvoice {
                    ctx,
                    at: request.at,
                    lease,
                    active_driver: self.active_driver.as_deref(),
                    allowed_methods: self.allowed_methods.as_deref(),
                },
            )
            .dispatch(&ctx.financial, &key, cmd)
            .await
        })
    }
}
