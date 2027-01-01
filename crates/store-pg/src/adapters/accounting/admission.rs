use super::super::query::problem;
use crate::{PgStore, TenantScope, TenantTx};
use billium_core::{ProblemCode, scan_json_strict, sha256_digest};
use billium_platform::valid_reference;
use billium_ports::{CommandBus, PortFuture, SemanticQuery};
use serde_json::json;

/// Admission gate state for a single subscription's ACK writer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AckAdmissionState {
    /// Writes and ACKs are closed until an explicit assignment activates a new generation.
    Frozen,
    /// Only the active owner at the current generation may commit ACKs.
    Active,
}

impl AckAdmissionState {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Frozen => "frozen",
            Self::Active => "active",
        }
    }

    pub(super) fn parse(raw: &str) -> Result<Self, ProblemCode> {
        match raw {
            "frozen" => Ok(Self::Frozen),
            "active" => Ok(Self::Active),
            _ => Err(ProblemCode::LookupUnavailable),
        }
    }
}

/// Transition action persisted in `billium_accounting_ack_transition`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AckAdmissionAction {
    /// Register a subscription in the closed initial state (`frozen`, generation `0`).
    OpenClosed,
    /// Close an active subscription while keeping its current generation number.
    Freeze,
    /// Activate a new owner on a frozen subscription, incrementing generation by one.
    Assign,
}

impl AckAdmissionAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::OpenClosed => "open_closed",
            Self::Freeze => "freeze",
            Self::Assign => "assign",
        }
    }

    fn parse(raw: &str) -> Result<Self, ProblemCode> {
        match raw {
            "open_closed" => Ok(Self::OpenClosed),
            "freeze" => Ok(Self::Freeze),
            "assign" => Ok(Self::Assign),
            _ => Err(ProblemCode::LookupUnavailable),
        }
    }
}

/// Current durable admission record for one subscription scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AckAdmission {
    /// Host-admitted subscriber identifier.
    pub subscriber: String,
    /// Current gate state (`frozen` or `active`).
    pub state: AckAdmissionState,
    /// Current generation number (starts at `0` in the closed initial state).
    pub generation: i64,
    /// Active owner reference when `state` is [`AckAdmissionState::Active`].
    pub owner_ref: Option<String>,
    /// Most recently frozen owner reference, if any.
    pub previous_owner_ref: Option<String>,
    /// `operation_ref` that produced this admission state.
    pub last_operation_ref: String,
}

/// Immutable transition journal entry keyed by `operation_ref`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AckTransitionRecord {
    /// Host-admitted subscriber identifier.
    pub subscriber: String,
    /// Caller-supplied idempotency key for this transition.
    pub operation_ref: String,
    /// Transition action performed.
    pub action: AckAdmissionAction,
    /// Generation expected by the caller before the transition.
    pub expected_generation: i64,
    /// Generation recorded by the transition.
    pub next_generation: i64,
    /// Resulting gate state after the transition.
    pub resulting_state: AckAdmissionState,
    /// Previous owner reference captured on the journal entry.
    pub previous_owner_ref: Option<String>,
    /// Active owner reference when `resulting_state` is [`AckAdmissionState::Active`].
    pub owner_ref: Option<String>,
    /// Canonical RFC 8785 JCS SHA-256 digest of the transition parameters.
    pub request_digest: String,
}

/// Expected-version admission transition command; dispatch key is `operation_ref`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AckTransitionCommand {
    /// Host-admitted subscriber identifier.
    pub subscriber: String,
    /// Requested transition action.
    pub action: AckAdmissionAction,
    /// Expected current generation (`0` for [`AckAdmissionAction::OpenClosed`]).
    pub expected_generation: i64,
    /// Target owner reference (required for [`AckAdmissionAction::Assign`], absent otherwise).
    pub owner_ref: Option<String>,
}

/// Read one transition journal entry by subscriber and `operation_ref`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadAckTransition {
    /// Host-admitted subscriber identifier.
    pub subscriber: String,
    /// Idempotency key of the transition to inspect.
    pub operation_ref: String,
}

fn validate_transition(cmd: &AckTransitionCommand, operation_ref: &str) -> Result<(), ProblemCode> {
    if !valid_reference(&cmd.subscriber)
        || !valid_reference(operation_ref)
        || cmd.expected_generation < 0
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    match cmd.action {
        AckAdmissionAction::OpenClosed => {
            if cmd.expected_generation != 0 || cmd.owner_ref.is_some() {
                return Err(ProblemCode::ValidationInvalid);
            }
        }
        AckAdmissionAction::Freeze => {
            if cmd.owner_ref.is_some() {
                return Err(ProblemCode::ValidationInvalid);
            }
        }
        AckAdmissionAction::Assign => match cmd.owner_ref.as_deref() {
            Some(owner) if valid_reference(owner) => {}
            _ => return Err(ProblemCode::ValidationInvalid),
        },
    }
    Ok(())
}

fn transition_digest(cmd: &AckTransitionCommand) -> Result<String, ProblemCode> {
    let payload = json!({
        "action": cmd.action.as_str(),
        "expectedGeneration": cmd.expected_generation.to_string(),
        "ownerRef": cmd.owner_ref,
        "subscriber": cmd.subscriber,
    });
    let canonical = scan_json_strict(payload.to_string().as_bytes())
        .and_then(|doc| doc.canonical_bytes())
        .map_err(|_| ProblemCode::LookupUnavailable)?;
    Ok(sha256_digest(&canonical))
}

type AdmissionRow = (String, String, i64, Option<String>, Option<String>, String);
type TransitionRow = (
    String,
    String,
    String,
    i64,
    i64,
    String,
    Option<String>,
    Option<String>,
    String,
);

fn decode_admission(row: AdmissionRow) -> Result<AckAdmission, ProblemCode> {
    Ok(AckAdmission {
        subscriber: row.0,
        state: AckAdmissionState::parse(&row.1)?,
        generation: row.2,
        owner_ref: row.3,
        previous_owner_ref: row.4,
        last_operation_ref: row.5,
    })
}

fn decode_transition(row: TransitionRow) -> Result<AckTransitionRecord, ProblemCode> {
    Ok(AckTransitionRecord {
        subscriber: row.0,
        operation_ref: row.1,
        action: AckAdmissionAction::parse(&row.2)?,
        expected_generation: row.3,
        next_generation: row.4,
        resulting_state: AckAdmissionState::parse(&row.5)?,
        previous_owner_ref: row.6,
        owner_ref: row.7,
        request_digest: row.8,
    })
}

pub(super) async fn lock_subscriber_admission(
    tx: &mut TenantTx,
    ctx: &TenantScope,
    subscriber: &str,
) -> Result<(), ProblemCode> {
    // Distinct domain salt from cursor assignment (26 in accounting/mod.rs).
    // Serializes ownerless v1 AckFacts against OpenClosed before a row exists to lock.
    let lock_key = json!((ctx.parts(), subscriber)).to_string();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 27))")
        .bind(lock_key)
        .execute(tx.conn())
        .await
        .map_err(|e| tx.unavailable(e))?;
    Ok(())
}

pub(super) async fn read_admission(
    tx: &mut TenantTx,
    subscriber: &str,
) -> Result<Option<AckAdmission>, ProblemCode> {
    let row: Option<AdmissionRow> = sqlx::query_as(
        "SELECT subscriber, state, generation, owner_ref, previous_owner_ref, last_operation_ref
         FROM billium_accounting_ack_admission WHERE subscriber = $1",
    )
    .bind(subscriber)
    .fetch_optional(tx.conn())
    .await
    .map_err(|e| tx.unavailable(e))?;
    row.map(decode_admission).transpose()
}

pub(super) async fn lock_admission(
    tx: &mut TenantTx,
    subscriber: &str,
) -> Result<Option<AckAdmission>, ProblemCode> {
    let row: Option<AdmissionRow> = sqlx::query_as(
        "SELECT subscriber, state, generation, owner_ref, previous_owner_ref, last_operation_ref
         FROM billium_accounting_ack_admission WHERE subscriber = $1 FOR UPDATE",
    )
    .bind(subscriber)
    .fetch_optional(tx.conn())
    .await
    .map_err(|e| tx.unavailable(e))?;
    row.map(decode_admission).transpose()
}

async fn find_transition(
    tx: &mut TenantTx,
    subscriber: &str,
    operation_ref: &str,
) -> Result<Option<AckTransitionRecord>, ProblemCode> {
    let row: Option<TransitionRow> = sqlx::query_as(
        "SELECT subscriber, operation_ref, action, expected_generation, next_generation,
                resulting_state, previous_owner_ref, owner_ref, request_digest
         FROM billium_accounting_ack_transition
         WHERE subscriber = $1 AND operation_ref = $2",
    )
    .bind(subscriber)
    .bind(operation_ref)
    .fetch_optional(tx.conn())
    .await
    .map_err(|e| tx.unavailable(e))?;
    row.map(decode_transition).transpose()
}

async fn insert_transition(
    tx: &mut TenantTx,
    record: &AckTransitionRecord,
) -> Result<(), ProblemCode> {
    sqlx::query(
        "INSERT INTO billium_accounting_ack_transition
         (subscriber, operation_ref, action, expected_generation, next_generation,
          resulting_state, previous_owner_ref, owner_ref, request_digest)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(&record.subscriber)
    .bind(&record.operation_ref)
    .bind(record.action.as_str())
    .bind(record.expected_generation)
    .bind(record.next_generation)
    .bind(record.resulting_state.as_str())
    .bind(&record.previous_owner_ref)
    .bind(&record.owner_ref)
    .bind(&record.request_digest)
    .execute(tx.conn())
    .await
    .map_err(|e| tx.unavailable(e))?;
    Ok(())
}

impl CommandBus<AckTransitionCommand> for PgStore {
    type Context = TenantScope;
    type Receipt = AckTransitionRecord;

    fn dispatch<'a>(
        &'a self,
        ctx: &'a TenantScope,
        key: &'a str,
        cmd: AckTransitionCommand,
    ) -> PortFuture<'a, AckTransitionRecord> {
        Box::pin(async move {
            validate_transition(&cmd, key)?;
            let digest = transition_digest(&cmd)?;
            let mut tx = self.begin_write(ctx).await.map_err(problem)?;
            lock_subscriber_admission(&mut tx, ctx, &cmd.subscriber).await?;
            let mut inserted_closed = false;
            let mut current = lock_admission(&mut tx, &cmd.subscriber).await?;
            if current.is_none() && cmd.action == AckAdmissionAction::OpenClosed {
                let inserted = sqlx::query(
                    "INSERT INTO billium_accounting_ack_admission
                     (subscriber, state, generation, owner_ref, previous_owner_ref, last_operation_ref)
                     VALUES ($1, 'frozen', 0, NULL, NULL, $2)
                     ON CONFLICT (tenant_id, installation_ref, seller_ref, environment, subscriber)
                     DO NOTHING",
                )
                .bind(&cmd.subscriber)
                .bind(key)
                .execute(tx.conn())
                .await
                .map_err(|e| tx.unavailable(e))?
                .rows_affected();
                inserted_closed = inserted == 1;
                current = lock_admission(&mut tx, &cmd.subscriber).await?;
            }
            if let Some(existing) = find_transition(&mut tx, &cmd.subscriber, key).await? {
                if existing.request_digest != digest {
                    return Err(ProblemCode::IdempotencyConflict.into());
                }
                tx.commit().await.map_err(problem)?;
                return Ok(existing);
            }
            let record = match cmd.action {
                AckAdmissionAction::OpenClosed => {
                    if !inserted_closed {
                        return Err(ProblemCode::IdempotencyConflict.into());
                    }
                    AckTransitionRecord {
                        subscriber: cmd.subscriber,
                        operation_ref: key.to_owned(),
                        action: AckAdmissionAction::OpenClosed,
                        expected_generation: 0,
                        next_generation: 0,
                        resulting_state: AckAdmissionState::Frozen,
                        previous_owner_ref: None,
                        owner_ref: None,
                        request_digest: digest,
                    }
                }
                AckAdmissionAction::Freeze => {
                    let row = current.ok_or(ProblemCode::RecoveryRequired)?;
                    if row.state != AckAdmissionState::Active
                        || row.generation != cmd.expected_generation
                    {
                        return Err(ProblemCode::IdempotencyConflict.into());
                    }
                    let previous_owner_ref = row.owner_ref;
                    sqlx::query(
                        "UPDATE billium_accounting_ack_admission
                         SET state = 'frozen', owner_ref = NULL, previous_owner_ref = $2,
                             last_operation_ref = $3, updated_at = clock_timestamp()
                         WHERE subscriber = $1",
                    )
                    .bind(&cmd.subscriber)
                    .bind(&previous_owner_ref)
                    .bind(key)
                    .execute(tx.conn())
                    .await
                    .map_err(|e| tx.unavailable(e))?;
                    AckTransitionRecord {
                        subscriber: cmd.subscriber,
                        operation_ref: key.to_owned(),
                        action: AckAdmissionAction::Freeze,
                        expected_generation: cmd.expected_generation,
                        next_generation: cmd.expected_generation,
                        resulting_state: AckAdmissionState::Frozen,
                        previous_owner_ref,
                        owner_ref: None,
                        request_digest: digest,
                    }
                }
                AckAdmissionAction::Assign => {
                    let row = current.ok_or(ProblemCode::RecoveryRequired)?;
                    if row.state != AckAdmissionState::Frozen
                        || row.generation != cmd.expected_generation
                    {
                        return Err(ProblemCode::IdempotencyConflict.into());
                    }
                    let next_generation = cmd
                        .expected_generation
                        .checked_add(1)
                        .ok_or(ProblemCode::ValidationInvalid)?;
                    let owner_ref = cmd.owner_ref;
                    sqlx::query(
                        "UPDATE billium_accounting_ack_admission
                         SET state = 'active', generation = $2, owner_ref = $3,
                             last_operation_ref = $4, updated_at = clock_timestamp()
                         WHERE subscriber = $1",
                    )
                    .bind(&cmd.subscriber)
                    .bind(next_generation)
                    .bind(&owner_ref)
                    .bind(key)
                    .execute(tx.conn())
                    .await
                    .map_err(|e| tx.unavailable(e))?;
                    AckTransitionRecord {
                        subscriber: cmd.subscriber,
                        operation_ref: key.to_owned(),
                        action: AckAdmissionAction::Assign,
                        expected_generation: cmd.expected_generation,
                        next_generation,
                        resulting_state: AckAdmissionState::Active,
                        previous_owner_ref: row.previous_owner_ref,
                        owner_ref,
                        request_digest: digest,
                    }
                }
            };
            insert_transition(&mut tx, &record).await?;
            tx.commit().await.map_err(problem)?;
            Ok(record)
        })
    }
}

impl SemanticQuery<ReadAckTransition> for PgStore {
    type Context = TenantScope;
    type Output = Option<AckTransitionRecord>;

    fn execute<'a>(
        &'a self,
        ctx: &'a TenantScope,
        query: ReadAckTransition,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            if !valid_reference(&query.subscriber) || !valid_reference(&query.operation_ref) {
                return Err(ProblemCode::ValidationInvalid.into());
            }
            let mut tx = self.begin_read(ctx).await.map_err(problem)?;
            let record = find_transition(&mut tx, &query.subscriber, &query.operation_ref).await?;
            tx.commit().await.map_err(problem)?;
            Ok(record)
        })
    }
}
