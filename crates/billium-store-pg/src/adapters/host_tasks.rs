use crate::{
    MultiSellerScope,
    multiseller::{Error, ScopedTx},
};

/// Worker lease returned by an atomic queue claim.
pub struct LeasedTask {
    /// Stable task identifier.
    pub task_id: String,
    /// Host operation.
    pub kind: String,
    /// Serialized worker input.
    pub payload: String,
    /// Proof of the current lease.
    pub lease_token: String,
    /// Originating workflow.
    pub causation_ref: String,
    /// Stable key for external effects.
    pub idempotency_key: String,
    /// Authority at enqueue time.
    pub authority_epoch: i64,
    /// Sequence of the claim.
    pub journal_seq: i64,
}

// The admin relay may bypass RLS, so the update must enforce the full scope itself.
const PARK_STALE: &str = "UPDATE billium_host_tasks SET state='parked_stale_epoch',updated_at=now()
    WHERE tenant_id=$1 AND installation_ref=$2 AND environment=$3 AND seller_ref=$4
      AND state IN ('queued','leased') AND (authority_epoch < $5 OR authority_epoch > $5)";

pub(crate) async fn park_stale(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    scope: &MultiSellerScope,
    epoch: i64,
) -> Result<(), Error> {
    sqlx::query(PARK_STALE)
        .bind(&scope.tenant_id)
        .bind(&scope.installation_ref)
        .bind(&scope.environment)
        .bind(&scope.seller_ref)
        .bind(epoch)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

impl ScopedTx<'_> {
    /// Queue a host effect alongside its producing command.
    pub async fn enqueue(
        &mut self,
        id: &str,
        kind: &str,
        key: &str,
        cause: &str,
        payload: &str,
        seq: i64,
    ) -> Result<(), Error> {
        let s = self.session.scope();
        sqlx::query(
            "INSERT INTO billium_host_tasks
            (tenant_id,installation_ref,environment,seller_ref,authority_epoch,task_id,kind,
             causation_ref,idempotency_key,payload_json,state,journal_seq)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10::jsonb,'queued',$11)",
        )
        .bind(&s.tenant_id)
        .bind(&s.installation_ref)
        .bind(&s.environment)
        .bind(&s.seller_ref)
        .bind(self.session.authority_epoch())
        .bind(id)
        .bind(kind)
        .bind(cause)
        .bind(key)
        .bind(payload)
        .bind(seq)
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Claim pending or expired tasks for this epoch.
    pub async fn lease(
        &mut self,
        kinds: &[String],
        max: i32,
        ttl: i32,
        seq: i64,
    ) -> Result<Vec<LeasedTask>, Error> {
        if kinds.is_empty() || !(1..=100).contains(&max) || !(1..=3600).contains(&ttl) {
            return Err(Error::Invalid);
        }
        park_stale(
            &mut self.tx,
            self.session.scope(),
            self.session.authority_epoch(),
        )
        .await?;
        let rows = sqlx::query_as(
            "WITH candidates AS MATERIALIZED (
                SELECT task_id FROM billium_host_tasks
                WHERE authority_epoch=$1 AND kind=ANY($2)
                  AND (state='queued' OR (state='leased' AND lease_expires_at <= clock_timestamp()))
                ORDER BY journal_seq, task_id LIMIT $3 FOR UPDATE SKIP LOCKED
             ), claims AS MATERIALIZED (
                SELECT task_id, clock_timestamp() AS claimed_at FROM candidates
             )
             UPDATE billium_host_tasks t SET state='leased', lease_token=gen_random_uuid(),
               updated_at=c.claimed_at, journal_seq=$5,
               lease_expires_at=c.claimed_at+$4::integer*interval '1 second'
             FROM claims c WHERE t.task_id=c.task_id AND t.authority_epoch=$1
             RETURNING t.task_id,t.kind,t.payload_json::text,t.lease_token::text,
                       t.causation_ref,t.idempotency_key,t.authority_epoch,t.journal_seq",
        )
        .bind(self.session.authority_epoch())
        .bind(kinds)
        .bind(max)
        .bind(ttl)
        .bind(seq)
        .fetch_all(&mut *self.tx)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    task_id,
                    kind,
                    payload,
                    lease_token,
                    causation_ref,
                    idempotency_key,
                    authority_epoch,
                    journal_seq,
                )| LeasedTask {
                    task_id,
                    kind,
                    payload,
                    lease_token,
                    causation_ref,
                    idempotency_key,
                    authority_epoch,
                    journal_seq,
                },
            )
            .collect())
    }

    /// The epoch lock taken by begin_scoped spans the lease CAS and its effects.
    pub async fn update_lease(
        &mut self,
        id: &str,
        token: &str,
        result: Option<&str>,
        seq: i64,
    ) -> Result<String, Error> {
        // UPDATE can evaluate its predicate before waiting for a row lock.
        // Sample the clock only after owning the task, once for both the
        // expiry check and renewal, preserving the original lease duration.
        sqlx::query_scalar(
            "WITH owned AS MATERIALIZED (
                SELECT task_id FROM billium_host_tasks
                WHERE task_id=$1 AND lease_token::text=$2 AND state='leased'
                  AND authority_epoch=$3 FOR UPDATE
            ), checked AS MATERIALIZED (
                SELECT task_id, clock_timestamp() AS checked_at FROM owned
            )
            UPDATE billium_host_tasks t SET
            state=CASE WHEN $4::text IS NULL THEN 'leased' ELSE 'completed' END,
            result_json=$4::text::jsonb, journal_seq=$5,
            lease_token=CASE WHEN $4 IS NULL THEN lease_token END,
            lease_expires_at=CASE WHEN $4 IS NULL THEN checked_at+(lease_expires_at-updated_at) END,
            updated_at=checked_at
            FROM checked c WHERE t.task_id=c.task_id AND t.lease_expires_at > c.checked_at
              AND (kind <> 'dispatch_payment' OR $4 IS NULL OR
                  (payload_json->>'provider' = ($4::text::jsonb)->>'provider'
                   AND payload_json->>'execution_id' = ($4::text::jsonb)->>'execution_id'))
            RETURNING kind",
        )
        .bind(id)
        .bind(token)
        .bind(self.session.authority_epoch())
        .bind(result)
        .bind(seq)
        .fetch_optional(&mut *self.tx)
        .await?
        .ok_or(Error::Conflict)
    }
}

#[test]
fn stale_task_parking_requires_full_seller_scope_even_without_rls() {
    let (_, filter) = PARK_STALE.split_once("WHERE").unwrap();
    let predicates: Vec<_> = filter.split("AND").map(str::trim).collect();
    for (index, column) in ["tenant_id", "installation_ref", "environment", "seller_ref"]
        .iter()
        .enumerate()
    {
        assert!(predicates.contains(&format!("{column}=${}", index + 1).as_str()));
    }
    assert!(predicates.contains(&"state IN ('queued','leased')"));
    assert!(predicates.contains(&"(authority_epoch < $5 OR authority_epoch > $5)"));
}
