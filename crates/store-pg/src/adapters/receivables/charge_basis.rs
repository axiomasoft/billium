use std::collections::{BTreeMap, BTreeSet};

use billium_core::{PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_ledger::{
    CHARGE_BASIS_PREFIX, ChargeBasis, ExistingObligationTerms, RecordObligation, parse_charge_basis,
};
use billium_platform::ReceiptResult;
use billium_rating::{QuoteSnapshot, QuoteState};
use sqlx::Row;

use super::{super::usage::decode, unavailable};
use crate::TenantTx;

/// Compare two quote snapshots across all immutable fields using instant-level
/// timestamp equality so wire precision (`0` vs `6` fractional digits) never causes false drift.
pub(in crate::adapters) fn same_booked_snapshot(a: &QuoteSnapshot, b: &QuoteSnapshot) -> bool {
    a.quote_id == b.quote_id
        && a.seller_ref == b.seller_ref
        && a.environment == b.environment
        && a.billing_account_ref == b.billing_account_ref
        && a.source_revision == b.source_revision
        && a.state == b.state
        && a.currency == b.currency
        && a.period_start.inner() == b.period_start.inner()
        && a.period_end.inner() == b.period_end.inner()
        && a.created_at.inner() == b.created_at.inner()
        && a.expires_at.inner() == b.expires_at.inner()
        && a.accepted_at.map(UtcTimestamp::inner) == b.accepted_at.map(UtcTimestamp::inner)
        && a.booked_at.map(UtcTimestamp::inner) == b.booked_at.map(UtcTimestamp::inner)
        && a.charge_id == b.charge_id
        && a.lines == b.lines
        && a.total_amount == b.total_amount
        && a.revision_digest == b.revision_digest
}

/// Load a booked charge and verify its quote row, immutable snapshot body, and accepted receipt.
/// When `lock_quote` is true, holds `FOR UPDATE OF q` so concurrent writers for the same charge serialize.
pub(in crate::adapters) async fn load_verified_charge(
    tx: &mut TenantTx,
    charge_id: &PrefixedUlid,
    lock_quote: bool,
) -> Result<QuoteSnapshot, ProblemCode> {
    if charge_id.prefix() != "chg" {
        return Err(ProblemCode::ValidationInvalid);
    }
    const R: &str = "SELECT c.quote_id, c.revision_digest, c.total_minor, c.currency, c.body,
            c.seller_ref, c.environment, q.billing_account_ref, q.source_revision,
            q.state AS quote_state, q.charge_id AS quote_charge_id,
            r.command_kind, r.outcome, r.result
        FROM billium_rating_booked_charge c
        JOIN billium_rating_quote q ON q.id = c.quote_id
        LEFT JOIN billium_idempotency_receipt r ON r.id = c.receipt_id
        WHERE c.id = $1";
    const L: &str = "SELECT c.quote_id, c.revision_digest, c.total_minor, c.currency, c.body,
            c.seller_ref, c.environment, q.billing_account_ref, q.source_revision,
            q.state AS quote_state, q.charge_id AS quote_charge_id,
            r.command_kind, r.outcome, r.result
        FROM billium_rating_booked_charge c
        JOIN billium_rating_quote q ON q.id = c.quote_id
        LEFT JOIN billium_idempotency_receipt r ON r.id = c.receipt_id
        WHERE c.id = $1
        FOR UPDATE OF q";
    let row = sqlx::query(if lock_quote { L } else { R })
        .bind(charge_id.as_str())
        .fetch_optional(tx.conn())
        .await
        .map_err(unavailable)?
        .ok_or(ProblemCode::ReferenceUnknown)?;

    let body: &str = row.try_get("body").map_err(unavailable)?;
    let snap: QuoteSnapshot = decode(body)?;
    snap.verify_integrity()?;

    let quote_id: &str = row.try_get("quote_id").map_err(unavailable)?;
    let revision_digest: &str = row.try_get("revision_digest").map_err(unavailable)?;
    let total_minor: i64 = row.try_get("total_minor").map_err(unavailable)?;
    let currency: &str = row.try_get("currency").map_err(unavailable)?;
    let seller_ref: &str = row.try_get("seller_ref").map_err(unavailable)?;
    let environment: &str = row.try_get("environment").map_err(unavailable)?;
    let billing_account_ref: &str = row.try_get("billing_account_ref").map_err(unavailable)?;
    let source_revision: &str = row.try_get("source_revision").map_err(unavailable)?;
    let quote_state: &str = row.try_get("quote_state").map_err(unavailable)?;
    let quote_charge_id: Option<&str> = row.try_get("quote_charge_id").map_err(unavailable)?;

    let fields_ok = quote_state == "BOOKED"
        && quote_charge_id == Some(charge_id.as_str())
        && snap.state == QuoteState::Booked
        && snap.charge_id.as_ref() == Some(charge_id)
        && snap.accepted_at.is_some()
        && snap.booked_at.is_some()
        && quote_id == snap.quote_id.as_str()
        && revision_digest == snap.revision_digest
        && total_minor == snap.total_amount.minor
        && currency == snap.total_amount.currency.as_str()
        && seller_ref == snap.seller_ref
        && environment == snap.environment
        && billing_account_ref == snap.billing_account_ref
        && source_revision == snap.source_revision;
    if !fields_ok {
        return Err(ProblemCode::IdempotencyConflict);
    }

    let command_kind: Option<&str> = row.try_get("command_kind").map_err(unavailable)?;
    let outcome: Option<&str> = row.try_get("outcome").map_err(unavailable)?;
    let result: Option<&str> = row.try_get("result").map_err(unavailable)?;
    let (Some(command_kind), Some(outcome), Some(result)) = (command_kind, outcome, result) else {
        return Err(ProblemCode::LookupUnavailable);
    };
    if command_kind != "rating.quote.book.v1" || outcome != "accepted" {
        return Err(ProblemCode::IdempotencyConflict);
    }
    let ReceiptResult::Accepted {
        class,
        body: receipt_body,
    } = ReceiptResult::from_stored(result.as_bytes())?
    else {
        return Err(ProblemCode::LookupUnavailable);
    };
    let receipt_snap: QuoteSnapshot = receipt_body.decode()?;
    if class != "rating.quote.booked" || !same_booked_snapshot(&receipt_snap, &snap) {
        return Err(ProblemCode::IdempotencyConflict);
    }
    Ok(snap)
}

/// Verify an already-booked quote against its persisted `billium_rating_booked_charge` and receipt.
pub(in crate::adapters) async fn verify_booked_charge(
    tx: &mut TenantTx,
    expected: &QuoteSnapshot,
) -> Result<(), ProblemCode> {
    let chg_id = expected
        .charge_id
        .as_ref()
        .ok_or(ProblemCode::LookupUnavailable)?;
    let actual = load_verified_charge(tx, chg_id, false)
        .await
        .map_err(|err| {
            if err == ProblemCode::ReferenceUnknown {
                ProblemCode::LookupUnavailable
            } else {
                err
            }
        })?;
    if !same_booked_snapshot(&actual, expected) {
        return Err(ProblemCode::IdempotencyConflict);
    }
    Ok(())
}

async fn existing_charge_obligations(
    tx: &mut TenantTx,
    charge_id: &PrefixedUlid,
) -> Result<Vec<(String, String)>, ProblemCode> {
    let exact = format!("{CHARGE_BASIS_PREFIX}{charge_id}");
    let prefix = format!("{exact}:");
    // Use `left(..., length($2))` instead of `LIKE` because ULIDs contain `_`.
    sqlx::query_as(
        "SELECT billing_account_ref, basis_ref FROM billium_obligation
         WHERE basis_ref = $1 OR left(basis_ref, length($2)) = $2",
    )
    .bind(&exact)
    .bind(&prefix)
    .fetch_all(tx.conn())
    .await
    .map_err(unavailable)
}

async fn check_no_unresolved_or_other_account_obligations(
    tx: &mut TenantTx,
    charge_id: &PrefixedUlid,
    billing_account_ref: &str,
) -> Result<(), ProblemCode> {
    for (acct, basis) in existing_charge_obligations(tx, charge_id).await? {
        if acct != billing_account_ref {
            return Err(ProblemCode::IdempotencyConflict);
        }
        match parse_charge_basis(&basis) {
            ChargeBasis::Line { charge_id: cid, .. } if cid == *charge_id => {}
            _ => return Err(ProblemCode::IdempotencyConflict),
        }
    }
    Ok(())
}

/// Validate a `RecordObligation` write when `basis_ref` references a booked charge.
/// Non-charge bases pass through untouched.
pub(super) async fn verify_charge_obligation_write(
    tx: &mut TenantTx,
    obligation: &RecordObligation,
) -> Result<(), ProblemCode> {
    match parse_charge_basis(&obligation.basis_ref) {
        ChargeBasis::None => Ok(()),
        ChargeBasis::Malformed => Err(ProblemCode::ValidationInvalid),
        ChargeBasis::Aggregate(charge_id) => {
            let existing = existing_charge_obligations(tx, &charge_id).await?;
            Err(if existing.is_empty() {
                ProblemCode::ValidationInvalid
            } else {
                ProblemCode::IdempotencyConflict
            })
        }
        ChargeBasis::Line {
            charge_id,
            line_ref,
        } => {
            // Serialize concurrent obligations for the same booked charge when the charge exists.
            let snap = match load_verified_charge(tx, &charge_id, true).await {
                Ok(snap) => {
                    check_no_unresolved_or_other_account_obligations(
                        tx,
                        &charge_id,
                        &obligation.billing_account_ref,
                    )
                    .await?;
                    snap
                }
                Err(ProblemCode::ReferenceUnknown) => {
                    check_no_unresolved_or_other_account_obligations(
                        tx,
                        &charge_id,
                        &obligation.billing_account_ref,
                    )
                    .await?;
                    return Err(ProblemCode::ReferenceUnknown);
                }
                Err(err) => return Err(err),
            };
            if snap.billing_account_ref != obligation.billing_account_ref
                || snap.revision_digest != obligation.terms_digest
            {
                return Err(ProblemCode::IdempotencyConflict);
            }
            let line = snap
                .lines
                .iter()
                .find(|l| l.line_ref == line_ref)
                .ok_or(ProblemCode::ValidationInvalid)?;
            let expected = line.amount.ok_or(ProblemCode::QuoteStale)?;
            if obligation.component_ref != line.line_ref
                || obligation.money.minor != expected.minor
                || obligation.money.currency != expected.currency
            {
                return Err(ProblemCode::IdempotencyConflict);
            }
            Ok(())
        }
    }
}

/// Compare an idempotent replay of `RecordObligation` against the persisted row in `billium_obligation`.
pub(super) async fn verify_existing_obligation(
    tx: &mut TenantTx,
    obligation: &RecordObligation,
) -> Result<(), ProblemCode> {
    let row = sqlx::query(
        "SELECT billing_account_ref, obligation_ref, basis_ref, customer_ref, component_ref,
                terms_digest, price_version_ref, tax_snapshot_ref, amount_due_minor, currency
         FROM billium_obligation
         WHERE billing_account_ref = $1 AND basis_ref = $2",
    )
    .bind(&obligation.billing_account_ref)
    .bind(&obligation.basis_ref)
    .fetch_optional(tx.conn())
    .await
    .map_err(unavailable)?
    .ok_or(ProblemCode::IdempotencyConflict)?;
    let existing = ExistingObligationTerms {
        billing_account_ref: row.try_get("billing_account_ref").map_err(unavailable)?,
        obligation_ref: row.try_get("obligation_ref").map_err(unavailable)?,
        basis_ref: row.try_get("basis_ref").map_err(unavailable)?,
        customer_ref: row.try_get("customer_ref").map_err(unavailable)?,
        component_ref: row.try_get("component_ref").map_err(unavailable)?,
        terms_digest: row.try_get("terms_digest").map_err(unavailable)?,
        price_version_ref: row.try_get("price_version_ref").map_err(unavailable)?,
        tax_snapshot_ref: row.try_get("tax_snapshot_ref").map_err(unavailable)?,
        amount_minor: row.try_get("amount_due_minor").map_err(unavailable)?,
        currency: row.try_get("currency").map_err(unavailable)?,
    };
    if !obligation.matches_existing(&existing) {
        return Err(ProblemCode::IdempotencyConflict);
    }
    Ok(())
}

/// Ensure any charge-backed invoice includes the complete line set of each referenced booked charge
/// and excludes unresolved aggregate debts or partial standalone invoices (e.g. site A without site B).
pub(super) async fn verify_invoice_charge_lines(
    tx: &mut TenantTx,
    billing_account_ref: &str,
    basis_refs: &[String],
) -> Result<(), ProblemCode> {
    let mut by_charge: BTreeMap<PrefixedUlid, BTreeSet<&str>> = BTreeMap::new();
    for basis in basis_refs {
        match parse_charge_basis(basis) {
            ChargeBasis::None => {}
            ChargeBasis::Malformed | ChargeBasis::Aggregate(_) => {
                return Err(ProblemCode::ValidationInvalid);
            }
            ChargeBasis::Line {
                charge_id,
                line_ref,
            } => {
                if !by_charge.entry(charge_id).or_default().insert(line_ref) {
                    return Err(ProblemCode::ValidationInvalid);
                }
            }
        }
    }
    for (charge_id, included) in by_charge {
        check_no_unresolved_or_other_account_obligations(tx, &charge_id, billing_account_ref)
            .await?;
        let snap = load_verified_charge(tx, &charge_id, true).await?;
        if snap.billing_account_ref != billing_account_ref {
            return Err(ProblemCode::IdempotencyConflict);
        }
        let expected: BTreeSet<&str> = snap.lines.iter().map(|l| l.line_ref.as_str()).collect();
        if included != expected {
            return Err(ProblemCode::ValidationInvalid);
        }
    }
    Ok(())
}
