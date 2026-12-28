use super::super::query::problem;
use super::admission::{
    AckAdmission, AckAdmissionState, lock_admission, lock_subscriber_admission, read_admission,
};
use crate::{PgStore, TenantScope, TenantTx};
use billium_core::{DecimalId, ProblemCode};
use billium_finbridge::{AckFacts, FactPage, FactWatermark, ReadFacts};
use billium_platform::valid_reference;
use billium_ports::{CommandBus, PortFuture, SemanticQuery};

/// Owner- and generation-bound ACK command; dispatch key is `attempt_ref`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdmittedAckFacts {
    /// Host-admitted subscriber identifier.
    pub subscriber: String,
    /// Authenticated active owner claiming this ACK.
    pub owner_ref: String,
    /// Active admission generation presented by the caller.
    pub generation: i64,
    /// Positive committed cursor position observed by the consumer.
    pub through: DecimalId,
}

/// Immutable receipt committed atomically with an admitted ACK.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AckReceipt {
    /// Host-admitted subscriber identifier.
    pub subscriber: String,
    /// Caller-supplied attempt identifier.
    pub attempt_ref: String,
    /// Owner recorded when this attempt committed.
    pub owner_ref: String,
    /// Generation recorded when this attempt committed.
    pub generation: i64,
    /// Exact position requested by the attempt.
    pub requested_seq: i64,
    /// Committed durable watermark after applying the attempt.
    pub accepted_seq: i64,
}

/// Compatible view of a subscriber's saved watermark and optional admission state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AckState {
    /// Durable watermark (`None` when no ACK has been recorded yet).
    pub through_seq: Option<i64>,
    /// Owner that committed the latest watermark (`None` for legacy pre-admission rows).
    pub owner_ref: Option<String>,
    /// Generation that committed the latest watermark (`None` for legacy pre-admission rows).
    pub generation: Option<i64>,
    /// Admission gate state (`None` when the subscriber is still in legacy mode).
    pub admission: Option<AckAdmission>,
}

/// Read the durable ACK watermark and admission state for one subscriber.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadAckState {
    /// Host-admitted subscriber identifier.
    pub subscriber: String,
}

/// Look up a committed ACK receipt by subscriber and `attempt_ref`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadAckAttempt {
    /// Host-admitted subscriber identifier.
    pub subscriber: String,
    /// Attempt identifier to inspect without advancing the watermark.
    pub attempt_ref: String,
}

/// Atomic read-only snapshot of one attempt's receipt alongside the current watermark.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AckOutcome {
    /// Committed receipt for the queried `attempt_ref`, or `None` when no proof exists.
    pub receipt: Option<AckReceipt>,
    /// Current durable watermark (`A`), independent of `receipt.accepted_seq`.
    pub current_through_seq: Option<i64>,
    /// Current admission gate state (`None` when the subscriber is still in legacy mode).
    pub admission: Option<AckAdmission>,
}

/// Read an attempt's outcome and the current durable watermark in one consistent snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadAckOutcome {
    /// Host-admitted subscriber identifier.
    pub subscriber: String,
    /// Attempt identifier to inspect without advancing the watermark.
    pub attempt_ref: String,
}

async fn watermark(tx: &mut TenantTx) -> Result<i64, ProblemCode> {
    sqlx::query_scalar("SELECT coalesce(max(cursor_seq),0) FROM billium_accounting_fact")
        .fetch_one(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))
}

async fn ensure_cursor_exists(tx: &mut TenantTx, cursor: i64) -> Result<(), ProblemCode> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM billium_accounting_fact WHERE cursor_seq = $1)",
    )
    .bind(cursor)
    .fetch_one(tx.conn())
    .await
    .map_err(|e| tx.unavailable(e))?;
    if !exists {
        return Err(ProblemCode::ValidationInvalid);
    }
    Ok(())
}

type ReceiptRow = (String, String, String, i64, i64, i64);

fn decode_receipt(row: ReceiptRow) -> AckReceipt {
    AckReceipt {
        subscriber: row.0,
        attempt_ref: row.1,
        owner_ref: row.2,
        generation: row.3,
        requested_seq: row.4,
        accepted_seq: row.5,
    }
}

async fn find_attempt(
    tx: &mut TenantTx,
    subscriber: &str,
    attempt_ref: &str,
) -> Result<Option<AckReceipt>, ProblemCode> {
    let row: Option<ReceiptRow> = sqlx::query_as(
        "SELECT subscriber, attempt_ref, owner_ref, generation, requested_seq, accepted_seq
         FROM billium_accounting_ack_receipt
         WHERE subscriber = $1 AND attempt_ref = $2",
    )
    .bind(subscriber)
    .bind(attempt_ref)
    .fetch_optional(tx.conn())
    .await
    .map_err(|e| tx.unavailable(e))?;
    Ok(row.map(decode_receipt))
}

impl SemanticQuery<FactWatermark> for PgStore {
    type Context = TenantScope;
    type Output = i64;
    fn execute<'a>(&'a self, ctx: &'a TenantScope, _: FactWatermark) -> PortFuture<'a, i64> {
        Box::pin(async move {
            let mut tx = self.begin_read(ctx).await.map_err(problem)?;
            let head = watermark(&mut tx).await?;
            tx.commit().await.map_err(problem)?;
            Ok(head)
        })
    }
}

impl SemanticQuery<ReadFacts> for PgStore {
    type Context = TenantScope;
    type Output = FactPage;
    fn execute<'a>(&'a self, ctx: &'a TenantScope, query: ReadFacts) -> PortFuture<'a, FactPage> {
        Box::pin(async move {
            let query = query.validate()?;
            let mut tx = self.begin_read(ctx).await.map_err(problem)?;
            let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
                "SELECT cursor_seq,envelope FROM billium_accounting_fact WHERE cursor_seq > $1 ORDER BY cursor_seq LIMIT $2"
            ).bind(query.after_cursor).bind(i64::from(query.limit)).fetch_all(tx.conn()).await.map_err(|e| tx.unavailable(e))?;
            tx.commit().await.map_err(problem)?;
            Ok(FactPage {
                through: rows.last().map_or(query.after_cursor, |row| row.0),
                envelopes: rows.into_iter().map(|(_, envelope)| envelope).collect(),
            })
        })
    }
}

impl SemanticQuery<ReadAckState> for PgStore {
    type Context = TenantScope;
    type Output = Option<AckState>;

    fn execute<'a>(
        &'a self,
        ctx: &'a TenantScope,
        query: ReadAckState,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            if !valid_reference(&query.subscriber) {
                return Err(ProblemCode::ValidationInvalid.into());
            }
            let mut tx = self.begin_read(ctx).await.map_err(problem)?;
            let ack: Option<(i64, Option<String>, Option<i64>)> = sqlx::query_as(
                "SELECT through_seq, owner_ref, generation
                 FROM billium_accounting_ack WHERE subscriber = $1",
            )
            .bind(&query.subscriber)
            .fetch_optional(tx.conn())
            .await
            .map_err(|e| tx.unavailable(e))?;
            let admission = read_admission(&mut tx, &query.subscriber).await?;
            tx.commit().await.map_err(problem)?;
            if ack.is_none() && admission.is_none() {
                return Ok(None);
            }
            let (through_seq, owner_ref, generation) = match ack {
                Some((seq, owner, generation)) => (Some(seq), owner, generation),
                None => (None, None, None),
            };
            Ok(Some(AckState {
                through_seq,
                owner_ref,
                generation,
                admission,
            }))
        })
    }
}

impl SemanticQuery<ReadAckAttempt> for PgStore {
    type Context = TenantScope;
    type Output = Option<AckReceipt>;

    fn execute<'a>(
        &'a self,
        ctx: &'a TenantScope,
        query: ReadAckAttempt,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            if !valid_reference(&query.subscriber) || !valid_reference(&query.attempt_ref) {
                return Err(ProblemCode::ValidationInvalid.into());
            }
            let mut tx = self.begin_read(ctx).await.map_err(problem)?;
            let receipt = find_attempt(&mut tx, &query.subscriber, &query.attempt_ref).await?;
            tx.commit().await.map_err(problem)?;
            Ok(receipt)
        })
    }
}

impl SemanticQuery<ReadAckOutcome> for PgStore {
    type Context = TenantScope;
    type Output = AckOutcome;

    fn execute<'a>(
        &'a self,
        ctx: &'a TenantScope,
        query: ReadAckOutcome,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            if !valid_reference(&query.subscriber) || !valid_reference(&query.attempt_ref) {
                return Err(ProblemCode::ValidationInvalid.into());
            }
            let mut tx = self.begin_read(ctx).await.map_err(problem)?;
            let receipt = find_attempt(&mut tx, &query.subscriber, &query.attempt_ref).await?;
            let current_through_seq: Option<i64> = sqlx::query_scalar(
                "SELECT through_seq FROM billium_accounting_ack WHERE subscriber = $1",
            )
            .bind(&query.subscriber)
            .fetch_optional(tx.conn())
            .await
            .map_err(|e| tx.unavailable(e))?;
            let admission = read_admission(&mut tx, &query.subscriber).await?;
            tx.commit().await.map_err(problem)?;
            Ok(AckOutcome {
                receipt,
                current_through_seq,
                admission,
            })
        })
    }
}

impl CommandBus<AckFacts> for PgStore {
    type Context = TenantScope;
    type Receipt = DecimalId;
    fn dispatch<'a>(
        &'a self,
        ctx: &'a TenantScope,
        key: &'a str,
        ack: AckFacts,
    ) -> PortFuture<'a, DecimalId> {
        Box::pin(async move {
            // The position itself is the replay key within a subscriber's scope.
            if key != ack.through.to_string() || !valid_reference(&ack.subscriber) {
                return Err(ProblemCode::ValidationInvalid.into());
            }
            let mut tx = self.begin_write(ctx).await.map_err(problem)?;
            // Serialize legacy v1 ACKs against OpenClosed before a row exists to lock.
            lock_subscriber_admission(&mut tx, ctx, &ack.subscriber).await?;
            // Once admission is configured for a subscriber (frozen or active),
            // generation-less legacy ACK calls are denied under the same row lock.
            if lock_admission(&mut tx, &ack.subscriber).await?.is_some() {
                return Err(ProblemCode::AuthDenied.into());
            }
            // Imported streams can start above one. Check the actual, immutable
            // position even on stale acknowledgements. Replays need no row lock.
            let current: Option<i64> = sqlx::query_scalar(
                "SELECT (SELECT through_seq FROM billium_accounting_ack WHERE subscriber=$1)
                 FROM billium_accounting_fact WHERE cursor_seq=$2",
            )
            .bind(&ack.subscriber)
            .bind(ack.through.get())
            .fetch_optional(tx.conn())
            .await
            .map_err(|e| tx.unavailable(e))?
            .ok_or(ProblemCode::ValidationInvalid)?;
            let through = if let Some(through) = current.filter(|&n| n >= ack.through.get()) {
                through
            } else {
                // A concurrent ack may have advanced since the read above.
                sqlx::query_scalar(
                    "INSERT INTO billium_accounting_ack AS a (subscriber, through_seq) VALUES ($1,$2)
                     ON CONFLICT (tenant_id,installation_ref,seller_ref,environment,subscriber)
                     DO UPDATE SET through_seq=greatest(a.through_seq,excluded.through_seq) RETURNING through_seq"
                ).bind(ack.subscriber).bind(ack.through.get()).fetch_one(tx.conn()).await.map_err(|e| tx.unavailable(e))?
            };
            tx.commit().await.map_err(problem)?;
            Ok(DecimalId::new(through).map_err(|_| ProblemCode::LookupUnavailable)?)
        })
    }
}

impl CommandBus<AdmittedAckFacts> for PgStore {
    type Context = TenantScope;
    type Receipt = AckReceipt;

    fn dispatch<'a>(
        &'a self,
        ctx: &'a TenantScope,
        key: &'a str,
        ack: AdmittedAckFacts,
    ) -> PortFuture<'a, AckReceipt> {
        Box::pin(async move {
            if !valid_reference(&ack.subscriber)
                || !valid_reference(&ack.owner_ref)
                || !valid_reference(key)
                || ack.generation < 1
            {
                return Err(ProblemCode::ValidationInvalid.into());
            }
            let mut tx = self.begin_write(ctx).await.map_err(problem)?;
            // Authorize against the locked admission record before reading any prior
            // receipt or modifying the durable watermark.
            let Some(admission) = lock_admission(&mut tx, &ack.subscriber).await? else {
                return Err(ProblemCode::AuthDenied.into());
            };
            if admission.state != AckAdmissionState::Active
                || admission.generation != ack.generation
                || admission.owner_ref.as_deref() != Some(ack.owner_ref.as_str())
            {
                return Err(ProblemCode::AuthDenied.into());
            }
            let requested = ack.through.get();
            ensure_cursor_exists(&mut tx, requested).await?;
            if let Some(existing) = find_attempt(&mut tx, &ack.subscriber, key).await? {
                if existing.owner_ref != ack.owner_ref
                    || existing.generation != ack.generation
                    || existing.requested_seq != requested
                {
                    return Err(ProblemCode::IdempotencyConflict.into());
                }
                tx.commit().await.map_err(problem)?;
                return Ok(existing);
            }
            let accepted_seq: i64 = sqlx::query_scalar(
                "INSERT INTO billium_accounting_ack AS a (subscriber, through_seq, owner_ref, generation)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (tenant_id, installation_ref, seller_ref, environment, subscriber)
                 DO UPDATE SET
                     through_seq = greatest(a.through_seq, excluded.through_seq),
                     owner_ref = CASE WHEN excluded.through_seq >= a.through_seq THEN excluded.owner_ref ELSE a.owner_ref END,
                     generation = CASE WHEN excluded.through_seq >= a.through_seq THEN excluded.generation ELSE a.generation END
                 RETURNING through_seq",
            )
            .bind(&ack.subscriber)
            .bind(requested)
            .bind(&ack.owner_ref)
            .bind(ack.generation)
            .fetch_one(tx.conn())
            .await
            .map_err(|e| tx.unavailable(e))?;
            let receipt = AckReceipt {
                subscriber: ack.subscriber,
                attempt_ref: key.to_owned(),
                owner_ref: ack.owner_ref,
                generation: ack.generation,
                requested_seq: requested,
                accepted_seq,
            };
            sqlx::query(
                "INSERT INTO billium_accounting_ack_receipt
                 (subscriber, attempt_ref, owner_ref, generation, requested_seq, accepted_seq)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(&receipt.subscriber)
            .bind(&receipt.attempt_ref)
            .bind(&receipt.owner_ref)
            .bind(receipt.generation)
            .bind(receipt.requested_seq)
            .bind(receipt.accepted_seq)
            .execute(tx.conn())
            .await
            .map_err(|e| tx.unavailable(e))?;
            tx.commit().await.map_err(problem)?;
            Ok(receipt)
        })
    }
}
