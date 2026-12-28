//! Registry admission and transaction boundary for signed installation requests.
use crate::{CapabilityFlags, MultiSellerScope};
use sqlx::{PgPool, Postgres, Transaction};

/// Features granted by deployment and registry.
pub type EffectiveSellerCaps = CapabilityFlags;

/// Dynamic admission or command failure.
#[derive(Debug)]
pub enum Error {
    /// Previously reserved nonce.
    Replay,
    /// Seller missing or inactive.
    Inactive,
    /// Seller epoch changed.
    Stale,
    /// Failed uniqueness or lease comparison.
    Conflict,
    /// Malformed command.
    Invalid,
    /// Persistence or transport failure.
    Unavailable,
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        match error {
            sqlx::Error::Database(e) if e.is_unique_violation() => Self::Conflict,
            _ => Self::Unavailable,
        }
    }
}

/// Dynamic authority for one admitted request.
#[derive(Clone, Debug)]
pub struct AdoptedSession {
    scope: MultiSellerScope,
    kid: String,
    authority_epoch: i64,
    caps: EffectiveSellerCaps,
    request_id: String,
    modules: Vec<String>,
    units: Vec<String>,
}

impl AdoptedSession {
    /// RLS coordinates.
    pub fn scope(&self) -> &MultiSellerScope {
        &self.scope
    }
    /// Signing key identifier.
    pub fn kid(&self) -> &str {
        &self.kid
    }
    /// Authority at admission.
    pub fn authority_epoch(&self) -> i64 {
        self.authority_epoch
    }
    /// Effective seller permissions.
    pub fn caps(&self) -> EffectiveSellerCaps {
        self.caps
    }
    /// Signed request nonce.
    pub fn request_id(&self) -> &str {
        &self.request_id
    }
    /// Registered modules.
    pub fn modules(&self) -> &[String] {
        &self.modules
    }
    /// Supported units.
    pub fn units(&self) -> &[String] {
        &self.units
    }
}

/// Kept by authentication middleware. The application store has no relay credentials.
#[derive(Clone)]
pub struct Registry(PgPool);

/// Registry commands on the administrator plane.
pub enum Administration {
    /// Create a seller and its counters.
    Register {
        /// Granted modules.
        modules: Vec<String>,
        /// Accepted units.
        units: Vec<String>,
    },
    /// Block new requests.
    Suspend,
    /// Invalidate prior sessions and leases.
    BumpEpoch,
}

type Tx = Transaction<'static, Postgres>;

// Envelope V2 has a separate schema and opaque tenant IDs. Pin the schema
// selected by the pool, and check the role before any seller or nonce access.
async fn begin_runtime(
    pool: &PgPool,
    role: &str,
    scope: Option<&MultiSellerScope>,
    write: bool,
) -> Result<Tx, Error> {
    let mut tx = pool
        .begin_with(if write {
            "BEGIN ISOLATION LEVEL READ COMMITTED"
        } else {
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY"
        })
        .await?;
    let allowed: bool = sqlx::query_scalar(concat!(
        "SELECT pg_catalog.current_setting('server_version_num')::integer / 10000 = 19
                AND rolname::text = $5 AND NOT rolsuper AND NOT rolbypassrls
                AND NOT pg_catalog.has_schema_privilege(pg_catalog.current_schema(), 'CREATE'),
                pg_catalog.set_config('app.tenant_id', coalesce($1,''), true),
                pg_catalog.set_config('app.installation_ref', coalesce($2,''), true),
                pg_catalog.set_config('app.environment', coalesce($3,''), true),
                pg_catalog.set_config('app.seller_ref', coalesce($4,''), true),
                pg_catalog.set_config('search_path', 'pg_catalog,' ||
                    pg_catalog.quote_ident(pg_catalog.current_schema()) || ',pg_temp', true), ",
        include_str!("transaction_limits.sql"),
        " FROM pg_catalog.pg_roles WHERE rolname = current_user"
    ))
    .bind(scope.map(|s| &s.tenant_id))
    .bind(scope.map(|s| &s.installation_ref))
    .bind(scope.map(|s| &s.environment))
    .bind(scope.map(|s| &s.seller_ref))
    .bind(role)
    .fetch_one(&mut *tx)
    .await?;
    if !allowed {
        return Err(Error::Unavailable);
    }
    Ok(tx)
}

fn active(row: Option<(String, i64)>, epoch: i64) -> Result<(), Error> {
    match row {
        Some((status, actual)) if status == "active" => {
            if actual == epoch {
                Ok(())
            } else {
                Err(Error::Stale)
            }
        }
        _ => Err(Error::Inactive),
    }
}

/// Single-use nonce reservation held by envelope authentication until admission.
pub struct ReservedRequest<'a> {
    registry: &'a Registry,
    kid: String,
    nonce: String,
}

impl Registry {
    /// Bind the relay credentials.
    pub fn new(relay: PgPool) -> Self {
        Self(relay)
    }

    /// Reserve replay protection independently of command rollback.
    pub async fn reserve_nonce(
        &self,
        kid: &str,
        nonce: &str,
        ts: i64,
    ) -> Result<ReservedRequest<'_>, Error> {
        let mut tx = begin_runtime(&self.0, "billium_relay", None, true).await?;
        // A body read or unique-index wait may outlive the signed window.
        // Check the database clock after insertion, before granting admission.
        let fresh: Option<bool> = sqlx::query_scalar(
            "INSERT INTO billium_request_nonces(kid, nonce, expires_at)
             VALUES ($1,$2, TIMESTAMPTZ 'epoch' + ($3::bigint + 61) * interval '1 second')
             ON CONFLICT DO NOTHING RETURNING expires_at > clock_timestamp()",
        )
        .bind(kid)
        .bind(nonce)
        .bind(ts)
        .fetch_optional(&mut *tx)
        .await?;
        if fresh != Some(true) {
            return Err(Error::Replay);
        }
        tx.commit().await?;
        Ok(ReservedRequest {
            registry: self,
            kid: kid.to_owned(),
            nonce: nonce.to_owned(),
        })
    }

    /// Delete up to `limit` expired request nonces using the expiry index
    /// without requiring UPDATE privilege on `billium_relay`.
    pub async fn prune_expired_nonces(&self, now_ts: i64, limit: i64) -> Result<u64, Error> {
        // Whole Unix seconds for UTC years 0001..9999, including pre-epoch dates.
        if !(-62_135_596_800..=253_402_300_799).contains(&now_ts) {
            return Err(Error::Invalid);
        }
        self.prune(Some(now_ts), limit).await
    }

    /// Use the same database clock for expiry across all dynamic server replicas.
    pub async fn prune_due_nonces(&self, limit: i64) -> Result<u64, Error> {
        self.prune(None, limit).await
    }

    async fn prune(&self, now_ts: Option<i64>, limit: i64) -> Result<u64, Error> {
        if !(1..=10_000).contains(&limit) {
            return Err(Error::Invalid);
        }
        let mut tx = begin_runtime(&self.0, "billium_relay", None, true).await?;
        let deleted = sqlx::query(
            "DELETE FROM billium_request_nonces
             WHERE ctid = ANY(ARRAY(
                 SELECT ctid FROM billium_request_nonces
                 WHERE expires_at <= coalesce(TIMESTAMPTZ 'epoch' + $1::bigint * interval '1 second',
                                              statement_timestamp())
                 ORDER BY expires_at
                 LIMIT $2
             ))",
        )
        .bind(now_ts)
        .bind(limit)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(deleted)
    }
}

impl ReservedRequest<'_> {
    /// Resolve the active seller after signature, freshness, URL and nonce checks.
    pub async fn admit(
        self,
        scope: MultiSellerScope,
        authority_epoch: i64,
        flags: CapabilityFlags,
    ) -> Result<AdoptedSession, Error> {
        let mut tx = begin_runtime(&self.registry.0, "billium_relay", Some(&scope), false).await?;
        let (status, epoch, modules, units): (String,i64,Vec<String>,Vec<String>) = sqlx::query_as(
            "SELECT status, authority_epoch, ARRAY(SELECT jsonb_array_elements_text(enabled_modules)),
                    ARRAY(SELECT jsonb_array_elements_text(supported_units))
             FROM billium_seller_registry WHERE tenant_id=$1 AND installation_ref=$2 AND environment=$3 AND seller_ref=$4"
        ).bind(&scope.tenant_id).bind(&scope.installation_ref).bind(&scope.environment).bind(&scope.seller_ref)
         .fetch_optional(&mut *tx).await?.ok_or(Error::Inactive)?;
        active(Some((status, epoch)), authority_epoch)?;
        tx.commit().await?;
        Ok(AdoptedSession {
            scope,
            kid: self.kid,
            authority_epoch,
            caps: flags.intersect(&modules),
            request_id: self.nonce,
            modules,
            units,
        })
    }

    /// Serialize registry changes against writers and invalidate stale work.
    pub async fn administer(
        self,
        s: &MultiSellerScope,
        expected: i64,
        action: Administration,
        body_sha256: &str,
    ) -> Result<(i64, i64), Error> {
        let mut tx = begin_runtime(&self.registry.0, "billium_relay", Some(s), true).await?;
        let operation = match &action {
            Administration::Register { .. } => "registerSeller",
            Administration::Suspend => "suspendSeller",
            Administration::BumpEpoch => "bumpEpoch",
        };
        let epoch = match action {
            Administration::Register { modules, units } => {
                if expected != 1 {
                    return Err(Error::Stale);
                }
                sqlx::query("INSERT INTO billium_seller_registry
                    (tenant_id,installation_ref,environment,seller_ref,status,enabled_modules,supported_units)
                    VALUES ($1,$2,$3,$4,'active',to_jsonb($5::text[]),to_jsonb($6::text[]))")
                    .bind(&s.tenant_id).bind(&s.installation_ref).bind(&s.environment).bind(&s.seller_ref)
                    .bind(modules).bind(units).execute(&mut *tx).await?;
                sqlx::query("INSERT INTO billium_seller_counters(tenant_id,installation_ref,environment,seller_ref)
                    VALUES ($1,$2,$3,$4)").bind(&s.tenant_id).bind(&s.installation_ref)
                    .bind(&s.environment).bind(&s.seller_ref).execute(&mut *tx).await?;
                1
            }
            Administration::Suspend | Administration::BumpEpoch => {
                let current: i64 = sqlx::query_scalar("SELECT authority_epoch FROM billium_seller_registry
                    WHERE tenant_id=$1 AND installation_ref=$2 AND environment=$3 AND seller_ref=$4 FOR UPDATE")
                    .bind(&s.tenant_id).bind(&s.installation_ref).bind(&s.environment).bind(&s.seller_ref)
                    .fetch_optional(&mut *tx).await?.ok_or(Error::Inactive)?;
                if current != expected {
                    return Err(Error::Stale);
                }
                let bump = matches!(action, Administration::BumpEpoch);
                if bump && expected == 9_007_199_254_740_991 {
                    return Err(Error::Conflict);
                }
                sqlx::query_scalar(
                    "UPDATE billium_seller_registry
                    SET authority_epoch=authority_epoch + CASE WHEN $5 THEN 1 ELSE 0 END,
                        status=CASE WHEN $5 THEN status ELSE 'suspended' END, updated_at=now()
                    WHERE tenant_id=$1 AND installation_ref=$2 AND environment=$3 AND seller_ref=$4
                    RETURNING authority_epoch",
                )
                .bind(&s.tenant_id)
                .bind(&s.installation_ref)
                .bind(&s.environment)
                .bind(&s.seller_ref)
                .bind(bump)
                .fetch_one(&mut *tx)
                .await?
            }
        };
        if epoch != expected {
            crate::host_tasks::park_stale(&mut tx, s, epoch).await?;
        }
        let seq = crate::journal_seq::next_journal_seq(&mut tx, s).await?;
        sqlx::query("INSERT INTO billium_command_journal
             (tenant_id,installation_ref,environment,seller_ref,journal_seq,request_digest,result_json)
             VALUES ($1,$2,$3,$4,$5,$6,jsonb_build_object('operation',$7::text,'authority_epoch',$8::bigint,
                 'seller_ref',$4::text,'journal_seq',$5::bigint::text))")
            .bind(&s.tenant_id).bind(&s.installation_ref).bind(&s.environment).bind(&s.seller_ref)
            .bind(seq).bind(body_sha256).bind(operation).bind(epoch).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok((epoch, seq))
    }
}

/// Application-role access without exposing the underlying pool.
#[derive(Clone)]
pub struct Store(PgPool);

/// Transaction pinned to one admitted seller.
pub struct ScopedTx<'a> {
    pub(crate) tx: Tx,
    pub(crate) session: &'a AdoptedSession,
}

async fn apply_scoped_rls_prologue(
    tx: &mut Tx,
    session: &AdoptedSession,
    is_write: bool,
) -> Result<(), Error> {
    let s = session.scope();
    let query = if is_write {
        "SELECT status, authority_epoch FROM billium_seller_registry
         WHERE tenant_id=$1 AND installation_ref=$2 AND environment=$3 AND seller_ref=$4 FOR SHARE"
    } else {
        "SELECT status, authority_epoch FROM billium_seller_registry
         WHERE tenant_id=$1 AND installation_ref=$2 AND environment=$3 AND seller_ref=$4"
    };
    let row = sqlx::query_as(query)
        .bind(&s.tenant_id)
        .bind(&s.installation_ref)
        .bind(&s.environment)
        .bind(&s.seller_ref)
        .fetch_optional(&mut **tx)
        .await?;
    active(row, session.authority_epoch())
}

impl Store {
    /// Bind the application credentials.
    pub fn new(app: PgPool) -> Self {
        Self(app)
    }

    /// Install local scope before accessing seller data.
    pub async fn begin_scoped<'a>(
        &self,
        session: &'a AdoptedSession,
        is_write: bool,
    ) -> Result<ScopedTx<'a>, Error> {
        let mut tx = begin_runtime(&self.0, "billium_app", Some(session.scope()), is_write).await?;
        apply_scoped_rls_prologue(&mut tx, session, is_write).await?;
        Ok(ScopedTx { tx, session })
    }
}

impl ScopedTx<'_> {
    /// Publish the command and its effects together.
    pub async fn commit(self) -> Result<(), Error> {
        self.tx.commit().await?;
        Ok(())
    }
}
