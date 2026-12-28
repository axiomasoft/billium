use super::{ExecutionContext, PgExecution, problem, unavailable};
use crate::TenantTx;
use billium_core::{Money, PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_execution::{
    AttemptState, CLOSED_BASIS_REASON, InvoiceBasisSnapshot, InvoicePaymentView,
    LATE_CONFIRMATION_REASON, LateConfirmationPolicy, PartialLineBasis, PartialSettlementView,
    PriorInvoiceAttempt, ReadInvoicePayment, ReadPartialSettlement, Reservation,
    classify_payment_arrival, evaluate_partial_settlement,
};
use billium_platform::JsonObject;
use billium_ports::{PortFuture, SemanticQuery};

const LOCK_INVOICE: &str = "SELECT id, status, currency, total_minor - credited_minor - allocated_minor AS open_minor \
    FROM billium_invoice WHERE billing_account_ref = $1 AND invoice_ref = $2 FOR UPDATE";
const READ_INVOICE: &str = "SELECT id, status, currency, total_minor - credited_minor - allocated_minor AS open_minor \
    FROM billium_invoice WHERE billing_account_ref = $1 AND invoice_ref = $2";
const LATEST_BINDING: &str = "SELECT r.body, b.billing_account_ref, b.invoice_ref, b.payment_method, \
    to_char(b.deadline AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
    b.late_policy, b.allow_partial_settlement, a.id, a.outcome, \
    to_char(a.started_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
    FROM billium_execution_invoice_binding b \
    JOIN billium_execution_reservation r ON r.id = b.reservation_ref \
    LEFT JOIN billium_execution_attempt a ON a.reservation_ref = r.id AND a.action IN ('execute','authorize') \
    WHERE b.namespace = $1 AND b.billing_account_ref = $2 AND b.invoice_id = $3 \
    ORDER BY r.id DESC LIMIT 1";
const BINDING_BY_ID: &str = "SELECT r.body, b.billing_account_ref, b.invoice_ref, b.payment_method, \
    to_char(b.deadline AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
    b.late_policy, b.allow_partial_settlement, a.id, a.outcome, \
    to_char(a.started_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
    FROM billium_execution_invoice_binding b \
    JOIN billium_execution_reservation r ON r.id = b.reservation_ref \
    LEFT JOIN billium_execution_attempt a ON a.reservation_ref = r.id AND a.action IN ('execute','authorize') \
    WHERE b.namespace = $1 AND (r.intent_ref = $2 OR r.operation_ref = $3) \
    ORDER BY r.id DESC LIMIT 1";

type BindingRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    bool,
    Option<String>,
    Option<String>,
    Option<String>,
);
pub(super) type LoadedBinding = (Reservation, Option<PrefixedUlid>, PriorInvoiceAttempt);

pub(super) fn parse_ts(raw: String) -> Result<UtcTimestamp, ProblemCode> {
    raw.parse().map_err(|_| ProblemCode::LookupUnavailable)
}

fn parse_state(outcome: Option<&str>) -> Result<AttemptState, ProblemCode> {
    match outcome {
        None => Ok(AttemptState::Pending),
        Some("confirmed") => Ok(AttemptState::Confirmed),
        Some("declined") => Ok(AttemptState::Declined),
        Some(_) => Err(ProblemCode::LookupUnavailable),
    }
}

pub(super) struct LockedInvoice {
    pub id: String,
    pub basis: InvoiceBasisSnapshot,
}

pub(super) async fn load_invoice(
    tx: &mut TenantTx,
    account: &str,
    invoice_ref: &str,
    lock: bool,
) -> Result<Option<LockedInvoice>, ProblemCode> {
    let row: Option<(String, String, String, i64)> =
        sqlx::query_as(if lock { LOCK_INVOICE } else { READ_INVOICE })
            .bind(account)
            .bind(invoice_ref)
            .fetch_optional(tx.conn())
            .await
            .map_err(|e| tx.unavailable(e))?;
    let Some((id, status, currency, open_minor)) = row else {
        return Ok(None);
    };
    let due_at: Option<String> = sqlx::query_scalar(
        "SELECT to_char(min(o.due_at) AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM billium_invoice_line l JOIN billium_obligation o ON o.id = l.obligation_id
         WHERE l.invoice_id = $1 AND l.billing_account_ref = $2 AND o.due_at IS NOT NULL",
    )
    .bind(&id)
    .bind(account)
    .fetch_one(tx.conn())
    .await
    .map_err(|e| tx.unavailable(e))?;
    let currency = currency
        .parse()
        .map_err(|_| ProblemCode::LookupUnavailable)?;
    Ok(Some(LockedInvoice {
        id,
        basis: InvoiceBasisSnapshot {
            status,
            open: Money::new(open_minor, currency),
            due_at: due_at.map(parse_ts).transpose()?,
        },
    }))
}

fn decode_binding(row: BindingRow) -> Result<LoadedBinding, ProblemCode> {
    let (
        body,
        account,
        invoice_ref,
        method,
        deadline,
        policy,
        allow_partial_settlement,
        att_id,
        outcome,
        started,
    ) = row;
    let reservation: Reservation = JsonObject::parse(body.as_bytes())?.decode()?;
    let attempt_ref = att_id
        .as_deref()
        .map(PrefixedUlid::parse)
        .transpose()
        .map_err(|_| ProblemCode::LookupUnavailable)?;
    let prior = PriorInvoiceAttempt {
        reservation_ref: reservation.reservation_ref.clone(),
        source_context: reservation.intent.source_context.clone(),
        intent_ref: reservation.intent.intent_ref.clone(),
        operation_ref: reservation.intent.operation_ref.clone(),
        merchant_revision_ref: reservation.intent.merchant_revision_ref.clone(),
        billing_account_ref: account,
        invoice_ref,
        payment_method: method,
        money: reservation.intent.money,
        deadline: parse_ts(deadline)?,
        late_policy: LateConfirmationPolicy::parse(&policy)?,
        allow_partial_settlement,
        state: parse_state(outcome.as_deref())?,
        started_at: started.map(parse_ts).transpose()?,
    };
    Ok((reservation, attempt_ref, prior))
}

pub(super) async fn latest_binding(
    tx: &mut TenantTx,
    namespace: &str,
    account: &str,
    invoice_id: &str,
) -> Result<Option<LoadedBinding>, ProblemCode> {
    sqlx::query_as::<_, BindingRow>(LATEST_BINDING)
        .bind(namespace)
        .bind(account)
        .bind(invoice_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?
        .map(decode_binding)
        .transpose()
}

pub(super) async fn binding_by_id(
    tx: &mut TenantTx,
    namespace: &str,
    intent_ref: &str,
    operation_ref: &str,
) -> Result<Option<LoadedBinding>, ProblemCode> {
    sqlx::query_as::<_, BindingRow>(BINDING_BY_ID)
        .bind(namespace)
        .bind(intent_ref)
        .bind(operation_ref)
        .fetch_optional(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?
        .map(decode_binding)
        .transpose()
}

/// Check whether a confirmed charge callback arrived for an already-closed invoice.
pub(super) async fn closed_basis_violation(
    tx: &mut TenantTx,
    namespace: &str,
    attempt_id: &str,
) -> Result<Option<&'static str>, ProblemCode> {
    let row: Option<(String, i64)> = sqlx::query_as(
        "SELECT i.status, (i.total_minor - i.credited_minor - i.allocated_minor)::bigint
         FROM billium_execution_invoice_binding b
         JOIN billium_execution_attempt a ON a.reservation_ref = b.reservation_ref
         JOIN billium_invoice i ON i.id = b.invoice_id
         WHERE b.namespace = $1 AND a.id = $2",
    )
    .bind(namespace)
    .bind(attempt_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(unavailable)?;
    let Some((status, open_minor)) = row else {
        return Ok(None);
    };
    let closed = open_minor <= 0
        || matches!(
            status.as_str(),
            "paid" | "uncollectible" | "void" | "closed_no_effect"
        );
    Ok(closed.then_some(CLOSED_BASIS_REASON))
}

/// Check whether a confirmed charge callback arrived after its frozen invoice deadline
/// without an explicit rule permitting started-before-deadline settlement.
pub(super) async fn late_confirmation_violation(
    tx: &mut TenantTx,
    namespace: &str,
    attempt_id: &str,
    observed_at: UtcTimestamp,
) -> Result<Option<&'static str>, ProblemCode> {
    let row: Option<(Option<String>, String, String)> = sqlx::query_as(
        "SELECT to_char(a.started_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                to_char(b.deadline AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                b.late_policy
         FROM billium_execution_invoice_binding b
         JOIN billium_execution_attempt a ON a.reservation_ref = b.reservation_ref
         WHERE b.namespace = $1 AND a.id = $2",
    )
    .bind(namespace)
    .bind(attempt_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(unavailable)?;
    let Some((started, deadline, policy)) = row else {
        return Ok(None);
    };
    let deadline = parse_ts(deadline)?;
    let started = started.map(parse_ts).transpose()?;
    let policy = LateConfirmationPolicy::parse(&policy)?;
    let permitted_late = policy == LateConfirmationPolicy::AllowStartedBeforeDeadline
        && started.is_some_and(|s| s.inner() < deadline.inner());
    let late_violation = observed_at.inner() > deadline.inner() && !permitted_late;
    Ok(late_violation.then_some(LATE_CONFIRMATION_REASON))
}

impl SemanticQuery<ReadInvoicePayment> for PgExecution {
    type Context = ExecutionContext;
    type Output = Option<InvoicePaymentView>;

    fn execute<'a>(
        &'a self,
        ctx: &'a ExecutionContext,
        query: ReadInvoicePayment,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            let mut tx = self
                .store
                .begin_read(&ctx.financial.scope)
                .await
                .map_err(problem)?;
            let Some(invoice) = load_invoice(
                &mut tx,
                &query.billing_account_ref,
                &query.invoice_ref,
                false,
            )
            .await?
            else {
                tx.commit().await.map_err(problem)?;
                return Ok(None);
            };
            let Some((_, attempt_ref, prior)) = latest_binding(
                &mut tx,
                &ctx.namespace,
                &query.billing_account_ref,
                &invoice.id,
            )
            .await?
            else {
                tx.commit().await.map_err(problem)?;
                return Ok(None);
            };
            let now: String = sqlx::query_scalar(
                "SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
            )
            .fetch_one(tx.conn())
            .await
            .map_err(unavailable)?;
            let observed_at: Option<String> = if attempt_ref.is_some() {
                sqlx::query_scalar(
                    "SELECT m.payload::jsonb->>'observedAt' FROM billium_execution_callback_material m
                     WHERE m.namespace = $1 AND m.operation_ref = $2
                     ORDER BY m.provider_revision DESC LIMIT 1",
                )
                .bind(&ctx.namespace)
                .bind(&prior.operation_ref)
                .fetch_optional(tx.conn())
                .await
                .map_err(unavailable)?
            } else {
                None
            };
            let (verified_responses, quarantined_callbacks) =
                super::callback::load_callback_history(
                    &mut tx,
                    &ctx.namespace,
                    &prior.operation_ref,
                )
                .await?;
            let fin_hold: bool = sqlx::query_scalar(
                "SELECT financial_hold FROM billium_execution_capacity WHERE namespace = $1",
            )
            .bind(&ctx.namespace)
            .fetch_optional(tx.conn())
            .await
            .map_err(unavailable)?
            .unwrap_or(false);
            tx.commit().await.map_err(problem)?;
            let arrival_disposition = if prior.state == AttemptState::Confirmed
                || (invoice.basis.open.minor == 0 && query.new_calculation_total.is_some())
            {
                let at = observed_at
                    .map(parse_ts)
                    .transpose()?
                    .unwrap_or(parse_ts(now)?);
                Some(classify_payment_arrival(
                    &invoice.basis.status,
                    invoice.basis.open,
                    prior.money,
                    prior.started_at,
                    at,
                    Some(prior.deadline),
                    query.new_calculation_total,
                    prior.late_policy,
                )?)
            } else {
                None
            };
            let reconciliation_required = fin_hold || !quarantined_callbacks.is_empty();
            Ok(Some(InvoicePaymentView {
                reservation_ref: prior.reservation_ref,
                attempt_ref,
                intent_ref: prior.intent_ref,
                operation_ref: prior.operation_ref,
                billing_account_ref: prior.billing_account_ref,
                invoice_ref: prior.invoice_ref,
                payment_method: prior.payment_method,
                money: prior.money,
                state: prior.state,
                started_at: prior.started_at,
                deadline: prior.deadline,
                late_policy: prior.late_policy,
                invoice_status: invoice.basis.status,
                invoice_open: invoice.basis.open,
                check_payment_allowed: matches!(
                    prior.state,
                    AttemptState::Pending | AttemptState::Confirmed
                ),
                new_attempt_allowed: prior.state == AttemptState::Declined
                    && invoice.basis.open.minor > 0,
                debit_allowed: false,
                issuance_allowed: false,
                arrival_disposition,
                reconciliation_required,
                verified_responses,
                quarantined_callbacks,
            }))
        })
    }
}

impl SemanticQuery<ReadPartialSettlement> for PgExecution {
    type Context = ExecutionContext;
    type Output = Option<PartialSettlementView>;

    fn execute<'a>(
        &'a self,
        ctx: &'a ExecutionContext,
        query: ReadPartialSettlement,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            let mut tx = self
                .store
                .begin_read(&ctx.financial.scope)
                .await
                .map_err(problem)?;
            let Some(invoice) = load_invoice(
                &mut tx,
                &query.billing_account_ref,
                &query.invoice_ref,
                false,
            )
            .await?
            else {
                tx.commit().await.map_err(problem)?;
                return Ok(None);
            };
            let lines: Vec<(String, i64, i64)> = sqlx::query_as(
                "SELECT o.obligation_ref,
                        (o.amount_due_minor + o.adjusted_minor)::bigint,
                        (o.allocated_minor + o.credited_minor)::bigint
                 FROM billium_invoice_line l
                 JOIN billium_obligation o ON o.id = l.obligation_id
                 WHERE l.invoice_id = $1 AND l.billing_account_ref = $2
                 ORDER BY l.position ASC",
            )
            .bind(&invoice.id)
            .bind(&query.billing_account_ref)
            .fetch_all(tx.conn())
            .await
            .map_err(unavailable)?;
            let confirmed_minor: i64 = sqlx::query_scalar(
                "SELECT coalesce(sum(c.actual_minor), 0)::bigint
                 FROM billium_execution_invoice_binding b
                 JOIN billium_execution_attempt a ON a.reservation_ref = b.reservation_ref
                 JOIN billium_execution_cash_effect c ON c.attempt_ref = a.id
                 WHERE b.namespace = $1 AND b.billing_account_ref = $2 AND b.invoice_id = $3
                   AND a.action IN ('execute', 'capture')",
            )
            .bind(&ctx.namespace)
            .bind(&query.billing_account_ref)
            .bind(&invoice.id)
            .fetch_one(tx.conn())
            .await
            .map_err(unavailable)?;
            let invoice_total_minor: i64 = sqlx::query_scalar(
                "SELECT total_minor FROM billium_invoice WHERE id = $1 AND billing_account_ref = $2",
            )
            .bind(&invoice.id)
            .bind(&query.billing_account_ref)
            .fetch_one(tx.conn())
            .await
            .map_err(unavailable)?;
            tx.commit().await.map_err(problem)?;
            let cur = invoice.basis.open.currency;
            let basis: Vec<PartialLineBasis> = lines
                .into_iter()
                .map(|(obligation_ref, total, allocated)| PartialLineBasis {
                    obligation_ref,
                    total: Money::new(total, cur),
                    allocated: Money::new(allocated, cur),
                })
                .collect();
            let view = evaluate_partial_settlement(
                Money::new(confirmed_minor, cur),
                Money::new(invoice_total_minor, cur),
                &basis,
                query.split_policy,
            )?;
            Ok(Some(view))
        })
    }
}
