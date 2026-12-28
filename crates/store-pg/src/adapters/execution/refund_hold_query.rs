use std::collections::{BTreeMap, BTreeSet};

use billium_core::{CurrencyCode, Money, PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_execution::{
    AttemptState, ReadRefundCapacity, RefundCapacitySnapshot, RefundHoldRecord, RefundLineBasis,
    RefundTarget,
};
use billium_platform::{JsonObject, valid_reference};
use billium_ports::{PortFuture, SemanticQuery};
use sqlx::Row;

use super::{problem, unavailable};
use crate::{PgStore, TenantScope, TenantTx};

pub(super) struct LineBasisRow {
    pub(super) obligation_ref: String,
    pub(super) confirmed_minor: i64,
    pub(super) refund_released_minor: i64,
    pub(super) last_seq: i64,
}

pub(super) fn parse_currency(raw: &str) -> Result<CurrencyCode, ProblemCode> {
    raw.parse().map_err(|_| ProblemCode::LookupUnavailable)
}

pub(super) fn parse_ts(raw: &str) -> Result<UtcTimestamp, ProblemCode> {
    raw.parse().map_err(|_| ProblemCode::LookupUnavailable)
}

pub(super) fn parse_state(raw: &str) -> Result<AttemptState, ProblemCode> {
    match raw {
        "pending" => Ok(AttemptState::Pending),
        "confirmed" => Ok(AttemptState::Confirmed),
        "declined" => Ok(AttemptState::Declined),
        _ => Err(ProblemCode::LookupUnavailable),
    }
}

pub(super) fn canonicalize_target(
    target: &RefundTarget,
    known: &BTreeSet<&str>,
) -> Result<RefundTarget, ProblemCode> {
    match target {
        RefundTarget::AllEligible => Ok(RefundTarget::AllEligible),
        RefundTarget::SelectedLines { obligation_refs } => {
            if obligation_refs.is_empty() {
                return Err(ProblemCode::ValidationInvalid);
            }
            let mut set = BTreeSet::new();
            for obl in obligation_refs {
                if !valid_reference(obl) || !set.insert(obl.clone()) {
                    return Err(ProblemCode::ValidationInvalid);
                }
                if !known.contains(obl.as_str()) {
                    return Err(ProblemCode::ReferenceUnknown);
                }
            }
            Ok(RefundTarget::SelectedLines {
                obligation_refs: set.into_iter().collect(),
            })
        }
    }
}

pub(super) async fn load_original_lines(
    tx: &mut TenantTx,
    payment_id: &str,
) -> Result<Vec<LineBasisRow>, ProblemCode> {
    let rows = sqlx::query(
        "SELECT o.obligation_ref,
                coalesce(sum(CASE WHEN a.cause <> 'refund'
                                  THEN a.placed_minor - a.reversed_minor ELSE 0 END), 0)::bigint AS confirmed_minor,
                coalesce(sum(CASE WHEN a.cause = 'refund'
                                  THEN a.reversed_minor - a.placed_minor ELSE 0 END), 0)::bigint AS refund_released_minor,
                max(a.posted_seq) FILTER (WHERE a.cause <> 'refund')::bigint AS last_seq
         FROM billium_allocation a
         JOIN billium_obligation o ON o.id = a.obligation_id
         WHERE a.payment_id = $1
         GROUP BY o.obligation_ref
         HAVING coalesce(sum(CASE WHEN a.cause <> 'refund'
                                  THEN a.placed_minor - a.reversed_minor ELSE 0 END), 0) > 0
         ORDER BY o.obligation_ref COLLATE \"C\"",
    )
    .bind(payment_id)
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)?;

    rows.into_iter()
        .map(|row| {
            Ok(LineBasisRow {
                obligation_ref: row.try_get("obligation_ref").map_err(unavailable)?,
                confirmed_minor: row.try_get("confirmed_minor").map_err(unavailable)?,
                refund_released_minor: row.try_get("refund_released_minor").map_err(unavailable)?,
                last_seq: row.try_get("last_seq").map_err(unavailable)?,
            })
        })
        .collect()
}

pub(super) async fn load_holds(
    tx: &mut TenantTx,
    payment_id: &str,
) -> Result<Vec<RefundHoldRecord>, ProblemCode> {
    let rows = sqlx::query(
        "SELECT id, source_authority, payment_ref, operation_ref, policy_version,
                currency, requested_minor, target_json, plan_json, state, evidence_ref,
                to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
                to_char(settled_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS settled_at
         FROM billium_refund_hold
         WHERE payment_id = $1
         ORDER BY created_at, id COLLATE \"C\"",
    )
    .bind(payment_id)
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)?;

    rows.into_iter().map(decode_hold_row).collect()
}

pub(super) fn decode_hold_row(row: sqlx::postgres::PgRow) -> Result<RefundHoldRecord, ProblemCode> {
    let id: String = row.try_get("id").map_err(unavailable)?;
    let currency = parse_currency(&row.try_get::<String, _>("currency").map_err(unavailable)?)?;
    let requested_minor: i64 = row.try_get("requested_minor").map_err(unavailable)?;
    let target_json: String = row.try_get("target_json").map_err(unavailable)?;
    let plan_json: String = row.try_get("plan_json").map_err(unavailable)?;
    let state_raw: String = row.try_get("state").map_err(unavailable)?;
    let created_raw: String = row.try_get("created_at").map_err(unavailable)?;
    let settled_raw: Option<String> = row.try_get("settled_at").map_err(unavailable)?;

    Ok(RefundHoldRecord {
        hold_id: PrefixedUlid::parse(&id).map_err(|_| ProblemCode::LookupUnavailable)?,
        source_authority: row.try_get("source_authority").map_err(unavailable)?,
        payment_ref: row.try_get("payment_ref").map_err(unavailable)?,
        operation_ref: row.try_get("operation_ref").map_err(unavailable)?,
        policy_version: row.try_get("policy_version").map_err(unavailable)?,
        requested: Money::new(requested_minor, currency),
        target: JsonObject::parse(target_json.as_bytes())?.decode()?,
        plan: JsonObject::parse(plan_json.as_bytes())?.decode()?,
        state: parse_state(&state_raw)?,
        evidence_ref: row.try_get("evidence_ref").map_err(unavailable)?,
        created_at: parse_ts(&created_raw)?,
        settled_at: settled_raw.as_deref().map(parse_ts).transpose()?,
    })
}

pub(super) async fn lock_payment_graph(
    tx: &mut TenantTx,
    source_authority: &str,
    payment_ref: &str,
) -> Result<String, ProblemCode> {
    let payment_id: String = sqlx::query_scalar(
        "SELECT id FROM billium_observed_payment
         WHERE source_authority = $1 AND operation_ref = $2 AND parent_id IS NULL",
    )
    .bind(source_authority)
    .bind(payment_ref)
    .fetch_optional(tx.conn())
    .await
    .map_err(unavailable)?
    .ok_or(ProblemCode::ReferenceUnknown)?;

    sqlx::query(
        "SELECT o.id FROM billium_obligation o
         WHERE EXISTS (SELECT FROM billium_allocation a
                       WHERE a.obligation_id = o.id AND a.payment_id = $1)
         ORDER BY o.id FOR UPDATE",
    )
    .bind(&payment_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|e| tx.unavailable(e))?;

    sqlx::query(
        "SELECT i.id FROM billium_invoice i
         WHERE EXISTS (SELECT FROM billium_invoice_line l
                       JOIN billium_allocation a ON a.obligation_id = l.obligation_id
                       WHERE l.invoice_id = i.id AND a.payment_id = $1)
         ORDER BY i.id FOR UPDATE",
    )
    .bind(&payment_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|e| tx.unavailable(e))?;

    sqlx::query(
        "SELECT i.id FROM billium_settlement_intent i
         JOIN billium_observed_payment p ON p.business_intent_ref = i.business_intent_ref
         WHERE p.id = $1 FOR UPDATE OF i",
    )
    .bind(&payment_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|e| tx.unavailable(e))?;

    sqlx::query("SELECT id FROM billium_observed_payment WHERE id = $1 FOR UPDATE")
        .bind(&payment_id)
        .fetch_one(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?;

    Ok(payment_id)
}

pub(super) async fn find_hold(
    tx: &mut TenantTx,
    payment_id: &str,
    operation_ref: &str,
    for_update: bool,
) -> Result<Option<RefundHoldRecord>, ProblemCode> {
    let sql = if for_update {
        "SELECT id, source_authority, payment_ref, operation_ref, policy_version,
                currency, requested_minor, target_json, plan_json, state, evidence_ref,
                to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
                to_char(settled_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS settled_at
         FROM billium_refund_hold
         WHERE payment_id = $1 AND operation_ref = $2 FOR UPDATE"
    } else {
        "SELECT id, source_authority, payment_ref, operation_ref, policy_version,
                currency, requested_minor, target_json, plan_json, state, evidence_ref,
                to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
                to_char(settled_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS settled_at
         FROM billium_refund_hold
         WHERE payment_id = $1 AND operation_ref = $2"
    };
    let row = sqlx::query(sql)
        .bind(payment_id)
        .bind(operation_ref)
        .fetch_optional(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?;
    row.map(decode_hold_row).transpose()
}

pub(super) fn summarize_holds(holds: &[RefundHoldRecord]) -> Result<(i64, i64), ProblemCode> {
    let mut pending_total = 0_i64;
    let mut confirmed_total = 0_i64;
    for h in holds {
        match h.state {
            AttemptState::Pending => {
                pending_total = pending_total
                    .checked_add(h.requested.minor)
                    .ok_or(ProblemCode::ValidationInvalid)?;
            }
            AttemptState::Confirmed => {
                confirmed_total = confirmed_total
                    .checked_add(h.requested.minor)
                    .ok_or(ProblemCode::ValidationInvalid)?;
            }
            AttemptState::Declined => {}
        }
    }
    Ok((pending_total, confirmed_total))
}

pub(super) fn fold_current_basis(
    original: &[RefundLineBasis],
    refund_released: &[i64],
    holds: &[RefundHoldRecord],
) -> Result<Vec<RefundLineBasis>, ProblemCode> {
    let mut current = original.to_vec();
    let index: BTreeMap<&str, usize> = original
        .iter()
        .enumerate()
        .map(|(i, line)| (line.obligation_ref.as_str(), i))
        .collect();
    for hold in holds {
        if hold.state == AttemptState::Declined {
            continue;
        }
        for share in &hold.plan.lines {
            if share.share.minor == 0 {
                continue;
            }
            let idx = *index
                .get(share.obligation_ref.as_str())
                .ok_or(ProblemCode::ReferenceUnknown)?;
            let line = &mut current[idx];
            match hold.state {
                AttemptState::Pending => {
                    line.held.minor = line
                        .held
                        .minor
                        .checked_add(share.share.minor)
                        .ok_or(ProblemCode::ValidationInvalid)?;
                }
                AttemptState::Confirmed => {
                    line.refunded.minor = line
                        .refunded
                        .minor
                        .checked_add(share.share.minor)
                        .ok_or(ProblemCode::ValidationInvalid)?;
                }
                AttemptState::Declined => {}
            }
        }
    }
    for (line, &released) in current.iter_mut().zip(refund_released.iter()) {
        if released < 0 {
            return Err(ProblemCode::ValidationInvalid);
        }
        line.refunded.minor = line.refunded.minor.max(released);
    }
    for line in &current {
        let _ = line.remaining()?;
    }
    Ok(current)
}

impl SemanticQuery<ReadRefundCapacity> for PgStore {
    type Context = TenantScope;
    type Output = RefundCapacitySnapshot;

    fn execute<'a>(
        &'a self,
        ctx: &'a TenantScope,
        query: ReadRefundCapacity,
    ) -> PortFuture<'a, RefundCapacitySnapshot> {
        Box::pin(async move {
            if !valid_reference(&query.source_authority) || !valid_reference(&query.payment_ref) {
                return Err(ProblemCode::ValidationInvalid.into());
            }
            let mut tx = self.begin_read(ctx).await.map_err(problem)?;
            let (payment_id, currency_raw, captured, refunded): (String, String, i64, i64) =
                sqlx::query_as(
                    "SELECT p.id, p.currency,
                            coalesce(r.captured_minor, 0)::bigint AS captured,
                            coalesce(r.refunded_minor, 0)::bigint AS refunded
                     FROM billium_observed_payment p
                     LEFT JOIN billium_payment_revision r
                       ON r.payment_id = p.id AND r.revision = p.applied_revision
                     WHERE p.source_authority = $1
                       AND p.operation_ref = $2
                       AND p.parent_id IS NULL",
                )
                .bind(&query.source_authority)
                .bind(&query.payment_ref)
                .fetch_optional(tx.conn())
                .await
                .map_err(unavailable)?
                .ok_or(ProblemCode::ReferenceUnknown)?;

            let currency = parse_currency(&currency_raw)?;
            let orig_rows = load_original_lines(&mut tx, &payment_id).await?;
            let holds = load_holds(&mut tx, &payment_id).await?;
            tx.commit().await.map_err(problem)?;

            let zero = Money::new(0, currency);
            let refund_released: Vec<i64> =
                orig_rows.iter().map(|r| r.refund_released_minor).collect();
            let original_distribution: Vec<RefundLineBasis> = orig_rows
                .into_iter()
                .map(|r| RefundLineBasis {
                    obligation_ref: r.obligation_ref,
                    confirmed: Money::new(r.confirmed_minor, currency),
                    refunded: zero,
                    held: zero,
                })
                .collect();
            let current_basis =
                fold_current_basis(&original_distribution, &refund_released, &holds)?;

            let (total_held, confirmed_total) = summarize_holds(&holds)?;
            let total_refunded = refunded.max(confirmed_total);
            let total_refundable = captured
                .checked_sub(total_refunded)
                .and_then(|v| v.checked_sub(total_held))
                .ok_or(ProblemCode::ValidationInvalid)?
                .max(0);

            Ok(RefundCapacitySnapshot {
                source_authority: query.source_authority,
                payment_ref: query.payment_ref,
                original_distribution,
                current_basis,
                adjustments: holds,
                total_refundable: Money::new(total_refundable, currency),
                total_held: Money::new(total_held, currency),
                total_refunded: Money::new(total_refunded, currency),
            })
        })
    }
}
