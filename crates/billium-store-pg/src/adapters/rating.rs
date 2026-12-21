use std::collections::BTreeMap;

use billium_core::{PrefixedUlid, ProblemCode};
use billium_platform::{CommandReceipt, JsonObject, OperationClass};
use billium_ports::{CommandBus, PortFuture, SemanticQuery};
use billium_rating::{
    BookRating, BookRatingInput, FrozenBasis, FrozenComponent, FrozenUsage, PriceVersion,
    RatingEngine, RatingOccurrence, RatingRun, ReplayRating, UsageRevision,
};
use billium_usage::{AggregateSnapshot, digest};

use super::{
    control_receipt::{prepare, record, with_prefix},
    financial_runner::admit_modules,
    module_lifecycle::module_barrier,
    pricing::{PgPricing, load_price},
    query::problem,
    receipt::{claim, unavailable},
    usage::{decode, lock_series},
};
use crate::{TenantScope, TenantTx};

const BOOK: &str = "rating.book.v1";
pub(super) const FROZEN: &str = "rating.basis.frozen.v1";

impl CommandBus<BookRating> for PgPricing {
    type Context = TenantScope;
    type Receipt = CommandReceipt;

    fn dispatch<'a>(
        &'a self,
        scope: &'a TenantScope,
        key: &'a str,
        command: BookRating,
    ) -> PortFuture<'a, Self::Receipt> {
        Box::pin(async move {
            let mut input = command.input;
            input
                .components
                .sort_by(|a, b| a.component_ref.cmp(&b.component_ref));
            let (claimant, key) = prepare(command.id, &[&scope.installation], key, &input)?;
            let mut tx = self.store.begin_write(scope).await.map_err(problem)?;
            if let Some(replay) = claim(&mut tx, BOOK, &key, &claimant).await? {
                tx.commit().await.map_err(problem)?;
                return Ok(replay);
            }

            module_barrier(&mut tx, false).await?;
            let modules: &[_] = if input.components.iter().any(|line| line.usage.is_some()) {
                &["platform", "rating", "usage"]
            } else {
                &["platform", "rating"]
            };
            admit_modules(&mut tx, modules, OperationClass::NewIntent).await?;
            let (run, created) = book_in_tx(
                &mut tx,
                scope,
                input,
                BookingIdentity {
                    receipt_id: claimant.id(),
                    part: 0,
                    run_ref: with_prefix(claimant.id(), "rat")?,
                },
                claimant.digest(),
                None,
            )
            .await?;
            tx.event_destinations.clone_from(&self.event_destinations);
            let receipt = record(
                &mut tx,
                &claimant,
                "rating.basis_frozen",
                booking_body(&run)?,
                created.then_some((FROZEN, command.received_at)),
            )
            .await?;
            tx.commit().await.map_err(problem)?;
            Ok(receipt)
        })
    }
}

impl SemanticQuery<ReplayRating> for PgPricing {
    type Context = TenantScope;
    type Output = Option<RatingRun>;

    fn execute<'a>(
        &'a self,
        scope: &'a TenantScope,
        query: ReplayRating,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            let mut tx = self.store.begin_read(scope).await.map_err(problem)?;
            let run = load_run(&mut tx, &query.run_ref).await?;
            tx.commit().await.map_err(problem)?;
            Ok(run)
        })
    }
}

pub(super) async fn load_run(
    tx: &mut TenantTx,
    run_ref: &PrefixedUlid,
) -> Result<Option<RatingRun>, ProblemCode> {
    let body: Option<String> = sqlx::query_scalar(
        "SELECT body FROM billium_rating_run WHERE id=$1
         UNION ALL SELECT rated_body FROM billium_schedule_usage_correction WHERE id=$1",
    )
    .bind(run_ref.as_str())
    .fetch_optional(tx.conn())
    .await
    .map_err(unavailable)?;
    body.as_deref()
        .map(decode)
        .transpose()?
        .map(RatingEngine::replay)
        .transpose()
}

pub(super) async fn correction_usage(
    tx: &mut TenantTx,
    scope: &TenantScope,
    previous: &RatingRun,
    pin: &UsageRevision,
    customer_ref: &str,
) -> Result<FrozenUsage, ProblemCode> {
    let [component] = previous.basis.components.as_slice() else {
        return Err(ProblemCode::ValidationInvalid);
    };
    let original = &component
        .usage
        .as_ref()
        .ok_or(ProblemCode::ValidationInvalid)?
        .source;
    let ids = [original.snapshot_ref.as_str(), pin.snapshot_ref.as_str()];
    let sources = lock_sources(tx, &ids).await?;
    if sources.get(ids[0]) != sources.get(ids[1]) {
        return Err(ProblemCode::UsageConflict);
    }
    load_usage(
        tx,
        scope,
        &component.price,
        &previous.basis.occurrence,
        (&component.input.component_ref, Some(customer_ref)),
        pin,
        &sources,
    )
    .await
}

pub(super) fn booking_body(run: &RatingRun) -> Result<JsonObject, ProblemCode> {
    JsonObject::encode(&serde_json::json!({
        "runRef": run.run_ref,
        "occurrenceRef": run.basis.occurrence.occurrence_ref,
        "basisDigest": run.basis_digest,
        "ratedDigest": run.rated_digest,
        "totals": run.result.totals,
    }))
}

pub(super) struct BookingIdentity<'a> {
    pub(super) receipt_id: &'a PrefixedUlid,
    pub(super) part: i16,
    pub(super) run_ref: PrefixedUlid,
}

// The shared booking arbiter runs inside the caller's root transaction.
pub(super) async fn book_in_tx(
    tx: &mut TenantTx,
    scope: &TenantScope,
    input: BookRatingInput,
    booking: BookingIdentity<'_>,
    digest: &str,
    customer_ref: Option<&str>,
) -> Result<(RatingRun, bool), ProblemCode> {
    RatingEngine::validate_input(&input)?;
    let occurrence_ref = &input.occurrence.occurrence_ref;
    let booking_lock = serde_json::to_string(&(scope.parts(), occurrence_ref))
        .map_err(|_| ProblemCode::ValidationInvalid)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 4204))")
        .bind(booking_lock)
        .execute(tx.conn())
        .await
        .map_err(unavailable)?;
    if let Some(run) = existing(tx, occurrence_ref, digest).await? {
        // A direct BookRating can have frozen the basis before a schedule
        // creates its obligation. That command carries no customer identity.
        if customer_ref.is_some()
            && input.components.iter().any(|line| line.usage.is_some())
            && freeze(tx, scope, input, customer_ref).await? != run.basis
        {
            return Err(ProblemCode::UsageConflict);
        }
        return Ok((run, false));
    }
    let basis = freeze(tx, scope, input, customer_ref).await?;
    let run = RatingEngine::run(booking.run_ref, basis)?;
    insert(tx, &run, (booking.receipt_id, booking.part), digest).await?;
    Ok((run, true))
}

async fn insert(
    tx: &mut TenantTx,
    run: &RatingRun,
    (receipt_id, booking_part): (&PrefixedUlid, i16),
    input_digest: &str,
) -> Result<(), ProblemCode> {
    sqlx::query(
        "INSERT INTO billium_rating_run (id,occurrence_ref,receipt_id,input_digest,body,booking_part)
         VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(run.run_ref.as_str())
    .bind(&run.basis.occurrence.occurrence_ref)
    .bind(receipt_id.as_str())
    .bind(input_digest)
    .bind(JsonObject::encode(run)?.canonical()?)
    .bind(booking_part)
    .execute(tx.conn())
    .await
    .map_err(unavailable)?;
    Ok(())
}

async fn existing(
    tx: &mut TenantTx,
    occurrence_ref: &str,
    input_digest: &str,
) -> Result<Option<RatingRun>, ProblemCode> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT input_digest,body FROM billium_rating_run WHERE occurrence_ref=$1")
            .bind(occurrence_ref)
            .fetch_optional(tx.conn())
            .await
            .map_err(unavailable)?;
    row.map(|(digest, body)| {
        if digest != input_digest {
            return Err(ProblemCode::IdempotencyConflict);
        }
        decode(&body)
    })
    .transpose()
}

async fn freeze(
    tx: &mut TenantTx,
    scope: &TenantScope,
    input: BookRatingInput,
    customer_ref: Option<&str>,
) -> Result<FrozenBasis, ProblemCode> {
    let fraction = input
        .occurrence
        .proration
        .resolve(input.occurrence.period)?;
    let ids: Vec<_> = input
        .components
        .iter()
        .filter_map(|line| line.usage.as_ref().map(|pin| pin.snapshot_ref.as_str()))
        .collect();
    let sources = lock_sources(tx, &ids).await?;
    let mut components = Vec::with_capacity(input.components.len());
    for line in input.components {
        let price = load_price(tx, &line.price)
            .await?
            .ok_or(ProblemCode::ReferenceUnknown)?;
        let usage = match &line.usage {
            Some(pin) => Some(
                load_usage(
                    tx,
                    scope,
                    &price,
                    &input.occurrence,
                    (&line.component_ref, customer_ref),
                    pin,
                    &sources,
                )
                .await?,
            ),
            None => None,
        };
        components.push(FrozenComponent {
            input: line,
            price,
            usage,
        });
    }
    Ok(FrozenBasis {
        seller_ref: scope.seller.clone(),
        environment: scope.environment.clone(),
        occurrence: input.occurrence,
        fraction,
        components,
    })
}

async fn lock_sources(
    tx: &mut TenantTx,
    ids: &[&str],
) -> Result<BTreeMap<String, String>, ProblemCode> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT id,series_digest FROM billium_usage_aggregate WHERE id=ANY($1)")
            .bind(ids)
            .fetch_all(tx.conn())
            .await
            .map_err(unavailable)?;
    let mut series: Vec<_> = rows.iter().map(|row| row.1.as_str()).collect();
    series.sort_unstable();
    series.dedup();
    for series in series {
        lock_series(tx, series).await?;
    }
    Ok(rows.into_iter().collect())
}

async fn load_usage(
    tx: &mut TenantTx,
    scope: &TenantScope,
    price: &PriceVersion,
    occurrence: &RatingOccurrence,
    (component_ref, customer_ref): (&str, Option<&str>),
    pin: &UsageRevision,
    sources: &BTreeMap<String, String>,
) -> Result<FrozenUsage, ProblemCode> {
    let series = sources
        .get(pin.snapshot_ref.as_str())
        .ok_or(ProblemCode::ReferenceUnknown)?;
    // A group can span several accounts within one seller. Check every
    // admitted revision against its immutable attribution before charging.
    // An empty window has no members and may still produce a zero charge.
    let (body, attributed): (String, bool) = sqlx::query_as(
        "SELECT a.body, NOT EXISTS (
            SELECT FROM jsonb_to_recordset(a.body::jsonb#>'{content,members}')
                AS m(source text, \"factId\" text, revision bigint, \"factDigest\" text)
            LEFT JOIN billium_usage_fact f
                ON f.source=m.source AND f.fact_id=m.\"factId\" AND f.revision=m.revision
            WHERE (f.body::jsonb->>'digest'=m.\"factDigest\"
                AND f.attribution_snapshot::jsonb#>>'{attribution,billingAccountRef}'=$2
                AND f.attribution_snapshot::jsonb#>>'{attribution,agreementRef}'=$3
                AND f.attribution_snapshot::jsonb#>>'{attribution,componentRef}'=$4
                AND ($5::text IS NULL OR f.attribution_snapshot::jsonb#>>'{attribution,customerRef}'=$5)
            ) IS NOT TRUE
         )
         FROM billium_usage_aggregate a WHERE series_digest=$1
         ORDER BY snapshot_revision DESC LIMIT 1",
    )
    .bind(series)
    .bind(&occurrence.billing_account_ref)
    .bind(&occurrence.agreement_ref)
    .bind(component_ref)
    .bind(customer_ref)
    .fetch_one(tx.conn())
    .await
    .map_err(unavailable)?;
    let snapshot: AggregateSnapshot = decode(&body)?;
    let content = snapshot.content;
    if !attributed
        || snapshot.snapshot_ref != pin.snapshot_ref
        || snapshot.snapshot_digest != pin.snapshot_digest
    {
        return Err(ProblemCode::UsageConflict);
    }
    if digest(&content, "digest")? != snapshot.snapshot_digest
        || digest(&snapshot.frontier.evidence, "digest")? != content.frontier_digest
        || snapshot.frontier.digest != content.frontier_digest
    {
        return Err(ProblemCode::LookupUnavailable);
    }
    if content.seller_ref != scope.seller
        || content.environment != scope.environment
        || content.policy.unit != price.unit
        || content.window.group != pin.group
        || content.window.interval.start.inner() != occurrence.period.start.inner()
        || content.window.interval.end.inner() != occurrence.period.end.inner()
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    Ok(FrozenUsage {
        source: pin.clone(),
        revision: snapshot
            .snapshot_revision
            .parse()
            .map_err(|_| ProblemCode::LookupUnavailable)?,
        metric_ref: content.window.metric_ref,
        metric_version: content.window.metric_version,
        frontier_digest: content.frontier_digest,
        quantity: content.quantity.parse()?,
    })
}
