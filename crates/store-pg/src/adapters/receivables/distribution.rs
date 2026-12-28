use std::collections::BTreeMap;

use billium_core::{Money, ProblemCode, UtcTimestamp};
use billium_ledger::{
    AllocationDistributionV1, AllocationLineInput, AllocationPaymentInput, DistributionEvalInput,
    ReadAllocationDistribution, evaluate_allocation_distribution, validate_distribution_version,
};
use billium_platform::valid_reference;
use billium_ports::{PortFuture, SemanticQuery};
use sqlx::Row;

use super::{invoice::money, unavailable};
use crate::{PgStore, TenantScope, TenantTx, adapters::query::problem};

fn parse_ts(raw: Option<String>) -> Result<Option<UtcTimestamp>, ProblemCode> {
    raw.map(|s| s.parse().map_err(|_| ProblemCode::LookupUnavailable))
        .transpose()
}

async fn has_table(tx: &mut TenantTx, name: &str) -> Result<bool, ProblemCode> {
    sqlx::query_scalar("SELECT pg_catalog.to_regclass($1) IS NOT NULL")
        .bind(name)
        .fetch_one(tx.conn())
        .await
        .map_err(unavailable)
}

async fn select_payment(
    tx: &mut TenantTx,
    invoice_id: &str,
    account: &str,
    source_authority: Option<&str>,
    operation_ref: Option<&str>,
) -> Result<Option<String>, ProblemCode> {
    match (source_authority, operation_ref) {
        (Some(source), Some(operation)) => {
            if !valid_reference(source) || !valid_reference(operation) {
                return Err(ProblemCode::ValidationInvalid);
            }
            let row: Option<(String, bool)> = sqlx::query_as(
                "SELECT p.id, (
                    EXISTS (
                        SELECT 1 FROM billium_settlement_intent i
                        JOIN billium_settlement_target t ON t.intent_id = i.id
                        JOIN billium_invoice_line l ON l.obligation_id = t.obligation_id
                        WHERE i.business_intent_ref = p.business_intent_ref
                          AND i.billing_account_ref = $3
                          AND l.invoice_id = $4
                    ) OR EXISTS (
                        SELECT 1 FROM billium_allocation a
                        JOIN billium_invoice_line l ON l.obligation_id = a.obligation_id
                        WHERE a.payment_id = p.id
                          AND a.billing_account_ref = $3
                          AND l.invoice_id = $4
                    )
                 ) AS linked
                 FROM billium_observed_payment p
                 WHERE p.source_authority = $1 AND p.operation_ref = $2 AND p.parent_id IS NULL",
            )
            .bind(source)
            .bind(operation)
            .bind(account)
            .bind(invoice_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(unavailable)?;
            let Some((id, linked)) = row else {
                return Err(ProblemCode::ReferenceUnknown);
            };
            if !linked {
                return Err(ProblemCode::ValidationInvalid);
            }
            Ok(Some(id))
        }
        (None, None) => {
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT pid FROM (
                    SELECT a.payment_id AS pid
                    FROM billium_allocation a
                    JOIN billium_invoice_line l ON l.obligation_id = a.obligation_id
                    WHERE l.invoice_id = $1 AND l.billing_account_ref = $2 AND a.payment_id IS NOT NULL
                    UNION
                    SELECT p.id AS pid
                    FROM billium_observed_payment p
                    JOIN billium_settlement_intent i ON i.business_intent_ref = p.business_intent_ref
                    JOIN billium_settlement_target t ON t.intent_id = i.id
                    JOIN billium_invoice_line l ON l.obligation_id = t.obligation_id
                    WHERE l.invoice_id = $1 AND i.billing_account_ref = $2 AND p.parent_id IS NULL
                 ) linked
                 ORDER BY pid",
            )
            .bind(invoice_id)
            .bind(account)
            .fetch_all(tx.conn())
            .await
            .map_err(unavailable)?;
            match ids.as_slice() {
                [] => Ok(None),
                [only] => Ok(Some(only.clone())),
                _ => Err(ProblemCode::ValidationInvalid),
            }
        }
        _ => Err(ProblemCode::ValidationInvalid),
    }
}

struct LineAllocAgg {
    payment_allocated: i64,
    refunded_released: i64,
    last_allocation_ref: Option<String>,
    last_occurred_at: Option<UtcTimestamp>,
}

async fn load_payment_allocations(
    tx: &mut TenantTx,
    payment_id: &str,
    invoice_id: &str,
) -> Result<(BTreeMap<String, LineAllocAgg>, i64), ProblemCode> {
    let rows = sqlx::query(
        "SELECT a.obligation_id,
                coalesce(sum(a.placed_minor - a.reversed_minor), 0)::bigint AS net_minor,
                coalesce(sum(CASE WHEN a.reverses_id IS NOT NULL AND a.cause = 'refund'
                                  THEN a.reversed_minor - a.placed_minor ELSE 0 END), 0)::bigint AS refunded_minor,
                max(a.posted_seq)::bigint AS max_seq,
                (array_agg(a.entry_ref ORDER BY a.posted_seq DESC))[1] AS last_entry_ref,
                (array_agg(to_char(a.occurred_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
                           ORDER BY a.posted_seq DESC))[1] AS last_occurred_at
         FROM billium_allocation a
         JOIN billium_invoice_line l ON l.obligation_id = a.obligation_id
         WHERE a.payment_id = $1 AND l.invoice_id = $2
         GROUP BY a.obligation_id",
    )
    .bind(payment_id)
    .bind(invoice_id)
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)?;

    let mut max_seq = 0_i64;
    let mut out = BTreeMap::new();
    for row in rows {
        let obl_id: String = row.try_get("obligation_id").map_err(unavailable)?;
        let seq: i64 = row.try_get("max_seq").map_err(unavailable)?;
        max_seq = max_seq.max(seq);
        out.insert(
            obl_id,
            LineAllocAgg {
                payment_allocated: row.try_get("net_minor").map_err(unavailable)?,
                refunded_released: row.try_get("refunded_minor").map_err(unavailable)?,
                last_allocation_ref: row.try_get("last_entry_ref").map_err(unavailable)?,
                last_occurred_at: parse_ts(row.try_get("last_occurred_at").map_err(unavailable)?)?,
            },
        );
    }
    Ok((out, max_seq))
}

async fn load_payment(
    tx: &mut TenantTx,
    payment_id: &str,
    max_posted_seq: i64,
    has_quarantine: bool,
) -> Result<AllocationPaymentInput, ProblemCode> {
    let row = sqlx::query(
        "SELECT p.source_authority, p.operation_ref, p.business_intent_ref, p.currency,
                p.applied_revision, p.allocated_minor,
                p.held OR EXISTS (SELECT FROM billium_observed_payment d WHERE d.parent_id = p.id AND d.held) AS held,
                coalesce(r.captured_minor, 0) AS captured_minor,
                coalesce(r.refunded_minor, 0) AS refunded_minor,
                to_char(r.received_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS observed_at,
                (SELECT h.hold_reason FROM billium_payment_revision h
                 JOIN billium_observed_payment d ON d.id = h.payment_id
                 WHERE (d.id = p.id OR d.parent_id = p.id) AND d.held AND h.hold_reason IS NOT NULL
                 ORDER BY h.received_at DESC, h.receipt_id DESC LIMIT 1) AS hold_reason,
                EXISTS (SELECT FROM billium_refund_comparison c
                        WHERE c.payment_id = p.id AND c.mismatch AND c.resolved_by IS NULL) AS refund_mismatch,
                EXISTS (SELECT FROM billium_pending_payment_observation q
                        WHERE q.source_authority = p.source_authority
                          AND q.operation_ref = p.operation_ref) AS pending
         FROM billium_observed_payment p
         LEFT JOIN billium_payment_revision r
           ON r.payment_id = p.id AND r.revision = p.applied_revision
         WHERE p.id = $1",
    )
    .bind(payment_id)
    .fetch_one(tx.conn())
    .await
    .map_err(unavailable)?;

    let operation_ref: String = row.try_get("operation_ref").map_err(unavailable)?;
    let currency: &str = row.try_get("currency").map_err(unavailable)?;
    let quarantined_count: i64 = if has_quarantine {
        sqlx::query_scalar(
            "SELECT count(*)::bigint FROM billium_execution_callback_quarantine
             WHERE operation_ref = $1",
        )
        .bind(&operation_ref)
        .fetch_one(tx.conn())
        .await
        .map_err(unavailable)?
    } else {
        0
    };

    Ok(AllocationPaymentInput {
        source_authority: row.try_get("source_authority").map_err(unavailable)?,
        operation_ref,
        business_intent_ref: row.try_get("business_intent_ref").map_err(unavailable)?,
        applied_revision: row.try_get("applied_revision").map_err(unavailable)?,
        observed_at: parse_ts(row.try_get("observed_at").map_err(unavailable)?)?,
        captured: money(
            row.try_get("captured_minor").map_err(unavailable)?,
            currency,
        )?,
        refunded: money(
            row.try_get("refunded_minor").map_err(unavailable)?,
            currency,
        )?,
        allocated: money(
            row.try_get("allocated_minor").map_err(unavailable)?,
            currency,
        )?,
        held: row.try_get("held").map_err(unavailable)?,
        pending: row.try_get("pending").map_err(unavailable)?,
        refund_mismatch: row.try_get("refund_mismatch").map_err(unavailable)?,
        quarantined_count: u64::try_from(quarantined_count)
            .map_err(|_| ProblemCode::LookupUnavailable)?,
        discrepancy_reason: row.try_get("hold_reason").map_err(unavailable)?,
        max_posted_seq,
    })
}

impl SemanticQuery<ReadAllocationDistribution> for PgStore {
    type Context = TenantScope;
    type Output = AllocationDistributionV1;

    fn execute<'a>(
        &'a self,
        ctx: &'a TenantScope,
        query: ReadAllocationDistribution,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            validate_distribution_version(&query.contract_version)?;
            if !valid_reference(&query.billing_account_ref) || !valid_reference(&query.invoice_ref)
            {
                return Err(ProblemCode::ValidationInvalid.into());
            }
            let mut tx = self.begin_read(ctx).await.map_err(problem)?;
            let inv = sqlx::query(
                "SELECT id, status, revision, currency, total_minor,
                        total_minor - credited_minor - allocated_minor AS open_minor
                 FROM billium_invoice
                 WHERE billing_account_ref = $1 AND invoice_ref = $2",
            )
            .bind(&query.billing_account_ref)
            .bind(&query.invoice_ref)
            .fetch_optional(tx.conn())
            .await
            .map_err(unavailable)?
            .ok_or(ProblemCode::ReferenceUnknown)?;

            let invoice_id: String = inv.try_get("id").map_err(unavailable)?;
            let currency: String = inv.try_get("currency").map_err(unavailable)?;
            let invoice_status: String = inv.try_get("status").map_err(unavailable)?;
            let invoice_revision: i32 = inv.try_get("revision").map_err(unavailable)?;
            let total_minor: i64 = inv.try_get("total_minor").map_err(unavailable)?;
            let open_minor: i64 = inv.try_get("open_minor").map_err(unavailable)?;

            let contract_allows_partial =
                if has_table(&mut tx, "billium_execution_invoice_binding").await? {
                    sqlx::query_scalar::<_, bool>(
                        "SELECT allow_partial_settlement
                     FROM billium_execution_invoice_binding
                     WHERE billing_account_ref = $1 AND invoice_id = $2
                     ORDER BY reservation_ref DESC LIMIT 1",
                    )
                    .bind(&query.billing_account_ref)
                    .bind(&invoice_id)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(unavailable)?
                    .unwrap_or(false)
                } else {
                    false
                };

            let payment_id = select_payment(
                &mut tx,
                &invoice_id,
                &query.billing_account_ref,
                query.source_authority.as_deref(),
                query.operation_ref.as_deref(),
            )
            .await?;

            let (alloc_map, max_seq) = if let Some(pid) = payment_id.as_deref() {
                load_payment_allocations(&mut tx, pid, &invoice_id).await?
            } else {
                (BTreeMap::new(), 0)
            };

            let payment = if let Some(pid) = payment_id.as_deref() {
                let has_q = has_table(&mut tx, "billium_execution_callback_quarantine").await?;
                Some(load_payment(&mut tx, pid, max_seq, has_q).await?)
            } else {
                None
            };

            let rows = sqlx::query(
                "SELECT l.position, o.id AS obligation_id, o.obligation_ref, o.basis_ref,
                        o.revision, o.amount_due_minor, o.adjusted_minor,
                        o.credited_minor, o.allocated_minor, o.open_minor
                 FROM billium_invoice_line l
                 JOIN billium_obligation o ON o.id = l.obligation_id
                 WHERE l.invoice_id = $1 AND l.billing_account_ref = $2
                 ORDER BY l.position ASC",
            )
            .bind(&invoice_id)
            .bind(&query.billing_account_ref)
            .fetch_all(tx.conn())
            .await
            .map_err(unavailable)?;
            tx.commit().await.map_err(problem)?;

            let zero = Money::new(
                0,
                currency
                    .parse()
                    .map_err(|_| ProblemCode::LookupUnavailable)?,
            );
            let mut lines = Vec::with_capacity(rows.len());
            for row in rows {
                let obl_id: String = row.try_get("obligation_id").map_err(unavailable)?;
                let agg = alloc_map.get(&obl_id);
                lines.push(AllocationLineInput {
                    position: row.try_get("position").map_err(unavailable)?,
                    obligation_ref: row.try_get("obligation_ref").map_err(unavailable)?,
                    basis_ref: row.try_get("basis_ref").map_err(unavailable)?,
                    revision: row.try_get("revision").map_err(unavailable)?,
                    total: money(
                        row.try_get("amount_due_minor").map_err(unavailable)?,
                        &currency,
                    )?,
                    adjusted: money(
                        row.try_get("adjusted_minor").map_err(unavailable)?,
                        &currency,
                    )?,
                    credited: money(
                        row.try_get("credited_minor").map_err(unavailable)?,
                        &currency,
                    )?,
                    total_allocated: money(
                        row.try_get("allocated_minor").map_err(unavailable)?,
                        &currency,
                    )?,
                    payment_allocated: agg
                        .map_or(zero, |a| Money::new(a.payment_allocated, zero.currency)),
                    refunded_released: agg
                        .map_or(zero, |a| Money::new(a.refunded_released, zero.currency)),
                    open: money(row.try_get("open_minor").map_err(unavailable)?, &currency)?,
                    last_allocation_ref: agg.and_then(|a| a.last_allocation_ref.clone()),
                    last_occurred_at: agg.and_then(|a| a.last_occurred_at),
                });
            }

            Ok(evaluate_allocation_distribution(DistributionEvalInput {
                billing_account_ref: query.billing_account_ref,
                invoice_ref: query.invoice_ref,
                invoice_status,
                invoice_revision,
                invoice_total: money(total_minor, &currency)?,
                invoice_remaining: money(open_minor, &currency)?,
                contract_allows_partial,
                requested_split_policy: query.split_policy,
                lines,
                payment,
            })?)
        })
    }
}
