//! Cash facts of payments that an external executor only observes for us.
//!
//! An observation carries cumulative totals. Each applied revision therefore moves cash by its
//! difference to the previous applied one, exactly as the ledger counts spendable funds.
use super::{Source, payments::digest, unavailable};
use crate::{TenantScope, TenantTx, adapters::receivables::invoice_money};
use billium_core::{PrefixedUlid, ProblemCode};
use serde_json::{Value, json};
use std::collections::HashSet;

/// Unpublished movements of the payments that this receipt observed or allocated.
///
/// Allocation repeats the lookup, so cash reaches accounting before the allocation that spends
/// it even when the payment arrived before its settlement intent or before the switch.
pub(super) async fn sources(
    tx: &mut TenantTx,
    scope: &TenantScope,
    receipt: &PrefixedUlid,
) -> Result<Vec<Source>, ProblemCode> {
    // Billium's own executions have an owner namespace and publish their provider effects.
    let payments: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT p.id,p.source_authority,p.operation_ref,p.business_intent_ref,p.currency
         FROM billium_observed_payment p
         WHERE p.owner_namespace IS NULL AND p.parent_id IS NULL AND p.id IN (
            SELECT payment_id FROM billium_payment_revision WHERE receipt_id=$1
            UNION SELECT payment_id FROM billium_allocation WHERE receipt_id=$1)
         ORDER BY p.id",
    )
    .bind(receipt.as_str())
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)?;
    let mut result = Vec::new();
    for (payment, authority, operation, intent, currency) in payments {
        let revisions: Vec<(String, i64, i64, i64, String)> = sqlx::query_as(
            r#"SELECT receipt_id,revision,captured_minor,refunded_minor,
                      to_char(received_at AT TIME ZONE 'UTC','YYYY-MM-DD')
               FROM billium_payment_revision
               WHERE payment_id=$1 AND mode='assign' ORDER BY revision"#,
        )
        .bind(&payment)
        .fetch_all(tx.conn())
        .await
        .map_err(unavailable)?;
        let mut movements = Vec::new();
        let (mut captured, mut refunded) = (0, 0);
        let mut first = None;
        for (source, revision, captures, refunds, received) in revisions {
            let aggregate = digest(&json!([authority, operation, revision.to_string()]))?;
            for (kind, minor) in [
                ("payment.captured", captures - captured),
                ("refund.succeeded", refunds - refunded),
            ] {
                if minor <= 0 {
                    continue;
                }
                let original = if kind == "payment.captured" {
                    first.get_or_insert_with(|| aggregate.clone());
                    None
                } else {
                    let capture = first.as_ref().ok_or(ProblemCode::RecoveryRequired)?;
                    Some(captured_ref(scope, capture)?)
                };
                movements.push((
                    kind,
                    aggregate.clone(),
                    minor,
                    original,
                    source.clone(),
                    received.clone(),
                ));
            }
            (captured, refunded) = (captures, refunds);
        }
        let aggregates: Vec<&str> = movements.iter().map(|m| m.1.as_str()).collect();
        let published: HashSet<(String, String)> = sqlx::query_as::<_, (String, String)>(
            "SELECT fact_type,aggregate_ref FROM billium_accounting_fact WHERE aggregate_ref=ANY($1)",
        )
        .bind(&aggregates)
        .fetch_all(tx.conn())
        .await
        .map_err(unavailable)?
        .into_iter()
        .collect();
        movements.retain(|m| !published.contains(&(m.0.to_owned(), m.1.clone())));
        if movements.is_empty() {
            continue;
        }
        let buyers = super::payments::buyers(tx, &intent).await?;
        let buyer = match buyers.as_slice() {
            // Nobody can spend the payment before its intent names the debt and the buyer.
            [] => continue,
            [one] => one,
            _ => return Err(ProblemCode::RecoveryRequired),
        };
        for (kind, aggregate, minor, original, source, received) in movements {
            let date = observed_date(tx, &source).await?.unwrap_or(received);
            result.push(Source {
                kind,
                aggregate,
                revision: 1,
                buyer: buyer.clone(),
                money: invoice_money(minor, &currency)?,
                original,
                metadata: json!({"economicDate":date}),
            });
        }
    }
    Ok(result)
}

/// The executor's observation date. Retention can remove the event; the receipt date remains.
async fn observed_date(tx: &mut TenantTx, source: &str) -> Result<Option<String>, ProblemCode> {
    let source = PrefixedUlid::parse_with_prefix("cmd", source)
        .map_err(|_| ProblemCode::LookupUnavailable)?;
    let event = crate::adapters::control_receipt::with_prefix(&source, "evt")?;
    let payload: Option<String> =
        sqlx::query_scalar("SELECT payload FROM billium_outbox_event WHERE id=$1")
            .bind(event.as_str())
            .fetch_optional(tx.conn())
            .await
            .map_err(unavailable)?;
    let Some(payload) = payload else {
        return Ok(None);
    };
    let body: Value = serde_json::from_str(&payload).map_err(|_| ProblemCode::LookupUnavailable)?;
    let at: billium_core::UtcTimestamp = super::field(&body, "observed_at")?
        .parse()
        .map_err(|_| ProblemCode::LookupUnavailable)?;
    Ok(Some(at.to_string()[..10].to_owned()))
}

/// `sourceFactRef` of a capture that may still be unpublished in this same batch.
fn captured_ref(scope: &TenantScope, aggregate: &str) -> Result<String, ProblemCode> {
    digest(&json!({
        "aggregateRef":aggregate,"environment":scope.environment,"factType":"payment.captured",
        "installationRef":scope.installation,"revision":1,"sellerRef":scope.seller
    }))
}
