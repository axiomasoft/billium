use super::{Source, field, minor, original, unavailable};
use crate::{TenantTx, adapters::receivables::invoice_money};
use billium_core::{PrefixedUlid, ProblemCode};
use billium_platform::OutboxEvent;
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::BTreeMap;

pub(super) async fn sources(
    tx: &mut TenantTx,
    receipt: &PrefixedUlid,
    event: &OutboxEvent,
) -> Result<Vec<Source>, ProblemCode> {
    let body: Value = event.payload.decode()?;
    let mut result = Vec::new();
    if event.topic == "allocation.applied.v1"
        || (event.topic == "credit_note.issued.v1" && body["lines"].is_array())
    {
        // A usage correction can issue several notes under one receipt. Only
        // the releases listed on this note belong to its event (also on backfill).
        let releases = if event.topic == "credit_note.issued.v1" {
            let mut ids = Vec::new();
            for line in body["lines"]
                .as_array()
                .ok_or(ProblemCode::ValidationInvalid)?
            {
                for release in line["released"]
                    .as_array()
                    .ok_or(ProblemCode::ValidationInvalid)?
                {
                    ids.push(field(release, "allocation_id")?);
                }
            }
            Some(ids)
        } else {
            None
        };
        let rows = sqlx::query(
            "SELECT a.id,a.reverses_id,a.placed_minor,a.reversed_minor,a.currency,o.customer_ref
            FROM billium_allocation a JOIN billium_obligation o ON o.id=a.obligation_id
            WHERE a.receipt_id=$1 AND ($2::text[] IS NULL OR (a.reverses_id IS NOT NULL AND a.id=ANY($2)))
            ORDER BY a.part",
        )
        .bind(receipt.as_str())
        .bind(releases.as_deref())
        .fetch_all(tx.conn())
        .await
        .map_err(unavailable)?;
        if releases.is_some_and(|ids| ids.len() != rows.len()) {
            return Err(ProblemCode::RecoveryRequired);
        }
        for row in rows {
            let reversed: Option<String> = row.try_get("reverses_id").map_err(unavailable)?;
            let placed: i64 = row.try_get("placed_minor").map_err(unavailable)?;
            let (kind, amount, link) = if let Some(target) = reversed {
                let prior =
                    original(tx, &target, &["allocation.applied", "allocation.reversed"]).await?;
                let reversed: i64 = row.try_get("reversed_minor").map_err(unavailable)?;
                (
                    "allocation.reversed",
                    reversed
                        .checked_sub(placed)
                        .ok_or(ProblemCode::ValidationInvalid)?,
                    Some(prior),
                )
            } else {
                ("allocation.applied", placed, None)
            };
            result.push(Source {
                kind,
                aggregate: row.try_get("id").map_err(unavailable)?,
                revision: 1,
                buyer: row.try_get("customer_ref").map_err(unavailable)?,
                money: invoice_money(amount, row.try_get("currency").map_err(unavailable)?)?,
                original: link,
                metadata: json!({"settlementChannel":"none"}),
            });
        }
    }
    if event.topic == "allocation.applied.v1" {
        return Ok(result);
    }

    // Reallocation emits a batch of credit notes with the obligation as the link.
    if let Some(notes) = body["credit_notes"].as_array() {
        append_credits(tx, &body, notes, &mut result).await?;
        return Ok(result);
    }
    let invoice = field(&body, "invoice_ref")?;
    let (kind, reference, amount) = match event.topic.as_str() {
        "invoice.issued.v1" => ("invoice.issued", invoice, minor(&body, "total_minor")?),
        "credit_note.issued.v1" => {
            let lines = body["lines"]
                .as_array()
                .ok_or(ProblemCode::ValidationInvalid)?;
            let amount = lines.iter().try_fold(0i64, |sum, line| {
                sum.checked_add(minor(line, "amount_minor")?)
                    .ok_or(ProblemCode::ValidationInvalid)
            })?;
            (
                "credit_note.issued",
                field(&body, "credit_note_ref")?,
                amount,
            )
        }
        "write_off.reversed.v1" => (
            "write_off.reversed",
            field(&body, "reversal_ref")?,
            minor(&body, "amount_minor")?,
        ),
        _ => (
            "write_off.recorded",
            field(&body, "correction_ref")?,
            minor(&body, "amount_minor")?,
        ),
    };
    if amount > 0 {
        result.push(receivable(tx, &body, invoice, kind, reference, amount).await?);
    }
    Ok(result)
}

async fn append_credits(
    tx: &mut TenantTx,
    body: &Value,
    notes: &[Value],
    result: &mut Vec<Source>,
) -> Result<(), ProblemCode> {
    if notes.is_empty() {
        return Ok(());
    }
    let refs = notes
        .iter()
        .map(|note| field(note, "obligation_ref"))
        .collect::<Result<Vec<_>, _>>()?;
    // Each obligation belongs to one invoice. Match original()'s earliest fact
    // even during backfill, when later revisions can already be present.
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT o.obligation_ref, i.customer_ref, i.snapshot::text, first_issue.source_fact_ref
         FROM billium_obligation o
         JOIN billium_invoice_line l ON l.obligation_id=o.id
         JOIN billium_invoice i ON i.id=l.invoice_id
         JOIN LATERAL (
             SELECT source_fact_ref FROM billium_accounting_fact
             WHERE aggregate_ref=i.id AND fact_type='invoice.issued'
             ORDER BY cursor_seq LIMIT 1
         ) first_issue ON true
         WHERE o.billing_account_ref=$1 AND o.obligation_ref=ANY($2) AND i.status<>'draft'",
    )
    .bind(field(body, "billing_account_ref")?)
    .bind(&refs)
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)?;
    let mut invoices = BTreeMap::new();
    for (obligation, buyer, snapshot, link) in rows {
        let metadata = invoice_metadata(&snapshot, "credit_note.issued")?;
        invoices.insert(obligation, (buyer, link, metadata));
    }
    // Repeated releases on one obligation each have their own cursor in event order.
    for (note, obligation) in notes.iter().zip(refs) {
        let (buyer, link, metadata) = invoices
            .get(obligation)
            .ok_or(ProblemCode::RecoveryRequired)?;
        result.push(Source {
            kind: "credit_note.issued",
            aggregate: field(note, "credit_note_ref")?.to_owned(),
            revision: 1,
            buyer: buyer.clone(),
            money: invoice_money(minor(note, "amount_minor")?, field(body, "currency")?)?,
            original: Some(link.clone()),
            metadata: metadata.clone(),
        });
    }
    Ok(())
}

async fn receivable(
    tx: &mut TenantTx,
    body: &Value,
    invoice: &str,
    kind: &'static str,
    reference: &str,
    amount: i64,
) -> Result<Source, ProblemCode> {
    let (id, buyer, snapshot): (String, String, String) = sqlx::query_as(
        "SELECT id,customer_ref,snapshot::text FROM billium_invoice
        WHERE billing_account_ref=$1 AND invoice_ref=$2",
    )
    .bind(field(body, "billing_account_ref")?)
    .bind(invoice)
    .fetch_one(tx.conn())
    .await
    .map_err(unavailable)?;
    let (aggregate, revision, link) = if kind == "invoice.issued" {
        (
            id,
            body["revision"]
                .as_i64()
                .ok_or(ProblemCode::ValidationInvalid)?,
            None,
        )
    } else {
        let link = if kind == "write_off.reversed" {
            original(tx, field(body, "correction_ref")?, &["write_off.recorded"]).await?
        } else {
            original(tx, &id, &["invoice.issued"]).await?
        };
        (reference.to_owned(), 1, Some(link))
    };
    let metadata = invoice_metadata(&snapshot, kind)?;
    Ok(Source {
        kind,
        aggregate,
        revision,
        buyer,
        money: invoice_money(amount, field(body, "currency")?)?,
        original: link,
        metadata,
    })
}

fn invoice_metadata(snapshot: &str, kind: &str) -> Result<Value, ProblemCode> {
    let mut metadata: Value =
        serde_json::from_str(snapshot).map_err(|_| ProblemCode::ValidationInvalid)?;
    if kind != "invoice.issued" {
        // Issue-specific dates and settlement details do not describe the correction.
        metadata = json!({"taxContext":metadata.get("taxContext")});
        if metadata["taxContext"].is_null() {
            metadata = json!({});
        }
    }
    metadata["settlementChannel"] = json!("none");
    Ok(metadata)
}
