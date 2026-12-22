use crate::{
    MultiSellerScope,
    multiseller::{Error, ScopedTx},
};
use sqlx::{Postgres, Transaction};

pub(crate) async fn next_journal_seq(
    tx: &mut Transaction<'_, Postgres>,
    scope: &MultiSellerScope,
) -> Result<i64, Error> {
    Ok(sqlx::query_scalar(
        "UPDATE billium_seller_counters SET last_journal_seq=last_journal_seq+1
        WHERE tenant_id=$1 AND installation_ref=$2 AND environment=$3 AND seller_ref=$4
        RETURNING last_journal_seq",
    )
    .bind(&scope.tenant_id)
    .bind(&scope.installation_ref)
    .bind(&scope.environment)
    .bind(&scope.seller_ref)
    .fetch_one(&mut **tx)
    .await?)
}

/// Stable command identity across request retries.
pub struct CommandIdentity<'a> {
    /// Idempotency key.
    pub key: &'a str,
    /// Originating workflow.
    pub cause: Option<&'a str>,
    /// Operation name.
    pub class: &'a str,
    /// Digest of body and signed context.
    pub digest: &'a str,
    /// Opaque receipt reference.
    pub opaque_digest: &'a str,
}

/// Result of the serialized replay check.
pub enum Admission {
    /// Reserved journal sequence.
    New(i64),
    /// Previously committed response JSON.
    Replay(String),
}

impl ScopedTx<'_> {
    /// Current completeness watermark.
    pub async fn current_seq(&mut self) -> Result<i64, Error> {
        Ok(
            sqlx::query_scalar("SELECT last_journal_seq FROM billium_seller_counters")
                .fetch_one(&mut *self.tx)
                .await?,
        )
    }

    /// Fetch only the requested event payloads, skipping receipt keys from
    /// the nearer end. The public event cursor is dense, unlike journal_seq.
    pub async fn event_rows(
        &mut self,
        cause: &str,
        offset: i64,
        count: i64,
        from_end: bool,
    ) -> Result<Vec<String>, Error> {
        if offset < 0 || !(1..=1000).contains(&count) {
            return Err(Error::Invalid);
        }
        // Keep the index order explicit even when PostgreSQL selects a generic plan.
        Ok(sqlx::query_scalar(
            "WITH page AS MATERIALIZED (
                (SELECT journal_seq, command_key, hash_profile FROM billium_opaque_receipt_lookup
                 WHERE causation_ref=$1 AND command_class='events' AND NOT $4
                 ORDER BY journal_seq LIMIT $3 OFFSET $2)
                UNION ALL
                (SELECT journal_seq, command_key, hash_profile FROM billium_opaque_receipt_lookup
                 WHERE causation_ref=$1 AND command_class='events' AND $4
                 ORDER BY journal_seq DESC LIMIT $3 OFFSET $2)
             )
             SELECT CASE WHEN p.hash_profile='2027-01' THEN j.result_json::text END
             FROM page p LEFT JOIN billium_command_journal j
               ON j.command_key=p.command_key AND j.journal_seq=p.journal_seq
             ORDER BY p.journal_seq",
        )
        .bind(cause)
        .bind(offset)
        .bind(count)
        .bind(from_end)
        .fetch_all(&mut *self.tx)
        .await?)
    }

    /// Serialize replay checks before consuming a sequence number or producing effects.
    pub async fn start_command(
        &mut self,
        command: &CommandIdentity<'_>,
    ) -> Result<Admission, Error> {
        sqlx::query("SELECT last_journal_seq FROM billium_seller_counters FOR UPDATE")
            .fetch_one(&mut *self.tx)
            .await?;
        let existing: Option<(String, String)> = sqlx::query_as(
            "SELECT request_digest,result_json::text FROM billium_command_journal WHERE command_key=$1")
            .bind(command.key).fetch_optional(&mut *self.tx).await?;
        if let Some((digest, result)) = existing {
            if digest != command.digest {
                return Err(Error::Conflict);
            }
            return Ok(Admission::Replay(result));
        }
        let seq = next_journal_seq(&mut self.tx, self.session.scope()).await?;
        Ok(Admission::New(seq))
    }

    /// Reserve the next seller invoice number.
    pub async fn next_invoice_no(&mut self) -> Result<i64, Error> {
        Ok(sqlx::query_scalar(
            "UPDATE billium_seller_counters SET last_invoice_no=last_invoice_no+1
            RETURNING last_invoice_no",
        )
        .fetch_one(&mut *self.tx)
        .await?)
    }

    /// Persist the result and reverse index in the same transaction.
    pub async fn record_command(
        &mut self,
        command: &CommandIdentity<'_>,
        seq: i64,
        result: &str,
    ) -> Result<(), Error> {
        let s = self.session.scope();
        sqlx::query("INSERT INTO billium_command_journal
            (tenant_id,installation_ref,environment,seller_ref,journal_seq,command_key,request_digest,result_json)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8::jsonb)")
            .bind(&s.tenant_id).bind(&s.installation_ref).bind(&s.environment).bind(&s.seller_ref)
            .bind(seq).bind(command.key).bind(command.digest).bind(result).execute(&mut *self.tx).await?;
        sqlx::query("INSERT INTO billium_opaque_receipt_lookup
            (tenant_id,installation_ref,environment,seller_ref,hash_profile,opaque_digest,schema_hash,
             command_class,command_key,causation_ref,target_table,target_pk,kid,journal_seq)
            VALUES ($1,$2,$3,$4,'2027-01',$5,
             (SELECT schema_hash FROM billium_hash_profiles WHERE profile_id='2027-01' AND mode='active'),
             $6,$7,$8,'billium_command_journal',$9,$10,$11)")
            .bind(&s.tenant_id).bind(&s.installation_ref).bind(&s.environment).bind(&s.seller_ref)
            .bind(command.opaque_digest).bind(command.class).bind(command.key).bind(command.cause)
            .bind(seq.to_string()).bind(self.session.kid()).bind(seq).execute(&mut *self.tx).await?;
        Ok(())
    }

    /// Recover a command or ordered workflow results.
    pub async fn lookup(
        &mut self,
        key: Option<&str>,
        cause: Option<&str>,
    ) -> Result<Vec<String>, Error> {
        if key.is_some() == cause.is_some() {
            return Err(Error::Invalid);
        }
        Ok(sqlx::query_scalar("SELECT jsonb_build_object('commandKey',r.command_key,
            'causationRef',r.causation_ref,'commandClass',r.command_class,'journal_seq',r.journal_seq::text,
            'seller_ref',r.seller_ref,'opaqueDigest',r.opaque_digest,'hashProfile',r.hash_profile,
            'targetTable',r.target_table,'targetPk',r.target_pk,'result',j.result_json)::text
            FROM billium_opaque_receipt_lookup r LEFT JOIN billium_command_journal j
            ON j.command_key=r.command_key AND j.journal_seq=r.journal_seq
            WHERE r.command_key=$1 OR r.causation_ref=$2 ORDER BY r.journal_seq,r.command_key")
            .bind(key).bind(cause).fetch_all(&mut *self.tx).await?)
    }

    /// Read the original seller-scoped payment sequence and corroboration flag.
    /// Two matches suffice to reject an ambiguous reference across providers.
    pub async fn payment_status(
        &mut self,
        external: &str,
        provider: Option<&str>,
    ) -> Result<Vec<(String, i64, bool)>, Error> {
        let caps = self.session.caps();
        Ok(sqlx::query_as(
            "SELECT provider,journal_seq,corroborated_at IS NOT NULL
             FROM billium_payment_external_facts
             WHERE external_payment_ref=$1 AND ($2::text IS NULL OR provider=$2)
               AND (($3 AND execution_id IS NOT NULL) OR ($4 AND observation_ref IS NOT NULL))
             LIMIT 2",
        )
        .bind(external)
        .bind(provider)
        .bind(caps.outgoing_payments)
        .bind(caps.incoming_observations)
        .fetch_all(&mut *self.tx)
        .await?)
    }

    /// A matching observation only annotates the original payment fact.
    pub async fn payment_fact(
        &mut self,
        provider: &str,
        external: &str,
        execution: Option<&str>,
        observation: Option<&str>,
        seq: i64,
    ) -> Result<(bool, i64), Error> {
        let s = self.session.scope();
        if execution.is_some() == observation.is_some() {
            return Err(Error::Invalid);
        }
        sqlx::query_as("INSERT INTO billium_payment_external_facts AS f
            (tenant_id,installation_ref,environment,seller_ref,provider,external_payment_ref,execution_id,observation_ref,journal_seq)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
            ON CONFLICT (tenant_id,installation_ref,environment,seller_ref,provider,external_payment_ref)
            DO UPDATE SET execution_id=COALESCE(f.execution_id, excluded.execution_id),
                observation_ref=COALESCE(f.observation_ref, excluded.observation_ref),
                corroborated_at=COALESCE(f.corroborated_at,now())
            WHERE (excluded.execution_id IS NOT NULL AND f.execution_id IS NULL)
               OR (excluded.observation_ref IS NOT NULL AND f.observation_ref IS NULL)
            RETURNING corroborated_at IS NOT NULL,journal_seq")
            .bind(&s.tenant_id).bind(&s.installation_ref).bind(&s.environment).bind(&s.seller_ref)
            .bind(provider).bind(external).bind(execution).bind(observation).bind(seq)
            .fetch_optional(&mut *self.tx).await?.ok_or(Error::Conflict)
    }
}

impl ScopedTx<'_> {
    /// Record the validated obligation and issue its single draft on the same connection.
    pub async fn issue_invoice(
        &mut self,
        obligation_ref: &str,
        invoice_ref: &str,
        record: &str,
        draft: &str,
        issue: &str,
        seq: i64,
    ) -> Result<i64, Error> {
        let s = self.session.scope();
        sqlx::query("INSERT INTO billium_seller_obligations
            (tenant_id,installation_ref,environment,seller_ref,obligation_ref,record_json,journal_seq)
            VALUES ($1,$2,$3,$4,$5,$6::jsonb,$7)")
            .bind(&s.tenant_id).bind(&s.installation_ref).bind(&s.environment).bind(&s.seller_ref)
            .bind(obligation_ref).bind(record).bind(seq).execute(&mut *self.tx).await?;
        sqlx::query("INSERT INTO billium_seller_invoices
            (tenant_id,installation_ref,environment,seller_ref,invoice_ref,obligation_ref,status,draft_json,journal_seq)
            VALUES ($1,$2,$3,$4,$5,$6,'draft',$7::jsonb,$8)")
            .bind(&s.tenant_id).bind(&s.installation_ref).bind(&s.environment).bind(&s.seller_ref)
            .bind(invoice_ref).bind(obligation_ref).bind(draft).bind(seq).execute(&mut *self.tx).await?;
        let number = self.next_invoice_no().await?;
        sqlx::query_scalar(
            "UPDATE billium_seller_invoices SET status='issued',invoice_no=$2,issue_json=$3::jsonb
            WHERE invoice_ref=$1 AND status='draft' RETURNING invoice_no",
        )
        .bind(invoice_ref)
        .bind(number)
        .bind(issue)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(Into::into)
    }
}
