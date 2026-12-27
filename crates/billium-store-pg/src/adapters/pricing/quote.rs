use billium_core::{PrefixedUlid, ProblemCode};
use billium_platform::{CommandReceipt, JsonObject, OperationClass};
use billium_ports::{CommandBus, PortFuture, SemanticQuery};
use billium_rating::{QuoteCommand, QuoteOp, QuoteSnapshot, QuoteState, ReadQuote};

use super::super::{
    control_receipt::{prepare, record, with_prefix},
    financial_runner::admit_modules,
    module_lifecycle::module_barrier,
    query::problem,
    receipt::{claim, unavailable},
    receivables::verify_booked_charge,
    usage::decode,
};
use crate::{PgPricing, TenantScope, TenantTx};

type Row = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
);

const DRAFT_META: (&str, &str, &str) = (
    "rating.quote.draft.v1",
    "rating.quote.drafted",
    "rating.quote.drafted.v1",
);
const ACCEPT_META: (&str, &str, &str) = (
    "rating.quote.accept.v1",
    "rating.quote.accepted",
    "rating.quote.accepted.v1",
);
const BOOK_META: (&str, &str, &str) = (
    "rating.quote.book.v1",
    "rating.quote.booked",
    "rating.quote.booked.v1",
);

async fn load_quote(
    tx: &mut TenantTx,
    id: &PrefixedUlid,
    lock: bool,
) -> Result<Option<QuoteSnapshot>, ProblemCode> {
    if id.prefix() != "qte" {
        return Err(ProblemCode::ValidationInvalid);
    }
    const R: &str = "SELECT billing_account_ref,source_revision,currency,revision_digest,state,charge_id,to_char(accepted_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),to_char(booked_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),snapshot_body FROM billium_rating_quote WHERE id=$1";
    const L: &str = "SELECT billing_account_ref,source_revision,currency,revision_digest,state,charge_id,to_char(accepted_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),to_char(booked_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),snapshot_body FROM billium_rating_quote WHERE id=$1 FOR UPDATE";
    let u = ProblemCode::LookupUnavailable;
    let Some((acct, src_rev, ccy, rev_dig, st, chg, acc, book, body)) =
        sqlx::query_as::<_, Row>(if lock { L } else { R })
            .bind(id.as_str())
            .fetch_optional(tx.conn())
            .await
            .map_err(unavailable)?
    else {
        return Ok(None);
    };
    let mut s: QuoteSnapshot = decode(&body)?;
    if s.quote_id != *id
        || s.billing_account_ref != acct
        || s.source_revision != src_rev
        || s.currency.as_str() != ccy
        || s.revision_digest != rev_dig
    {
        return Err(ProblemCode::IdempotencyConflict);
    }
    s.state = match st.as_str() {
        "DRAFT" => QuoteState::Draft,
        "ACCEPTED" => QuoteState::Accepted,
        "BOOKED" => QuoteState::Booked,
        _ => return Err(u),
    };
    s.accepted_at = acc.map(|x| x.parse().map_err(|_| u)).transpose()?;
    s.booked_at = book.map(|x| x.parse().map_err(|_| u)).transpose()?;
    s.charge_id = chg
        .map(|x| PrefixedUlid::parse_with_prefix("chg", &x).map_err(|_| u))
        .transpose()?;
    if lock {
        s.verify_integrity()?;
    }
    Ok(Some(s))
}

impl CommandBus<QuoteCommand> for PgPricing {
    type Context = TenantScope;
    type Receipt = CommandReceipt;

    fn dispatch<'a>(
        &'a self,
        scope: &'a TenantScope,
        key: &'a str,
        cmd: QuoteCommand,
    ) -> PortFuture<'a, CommandReceipt> {
        Box::pin(async move {
            let (kind, class, topic) = match &cmd.op {
                QuoteOp::Draft(_) => DRAFT_META,
                QuoteOp::Accept(..) => ACCEPT_META,
                QuoteOp::Book(..) => BOOK_META,
            };
            let (c, scoped_key) = prepare(cmd.id, &[&scope.installation], key, &cmd.op)?;
            let mut tx = self.store.begin_write(scope).await.map_err(problem)?;
            if let Some(replay) = claim(&mut tx, kind, &scoped_key, &c).await? {
                tx.commit().await.map_err(problem)?;
                return Ok(replay);
            }
            module_barrier(&mut tx, false).await?;
            admit_modules(&mut tx, &["platform", "rating"], OperationClass::NewIntent).await?;

            let at = cmd.received_at;
            let (s, emit) = match cmd.op {
                QuoteOp::Draft(input) => {
                    let s = QuoteSnapshot::draft(
                        with_prefix(c.id(), "qte")?,
                        scope.seller.clone(),
                        scope.environment.clone(),
                        at,
                        input,
                    )?;
                    let body = JsonObject::encode(&s)?.canonical()?;
                    sqlx::query("INSERT INTO billium_rating_quote (id,billing_account_ref,source_revision,currency,revision_digest,state,expires_at,snapshot_body) VALUES ($1,$2,$3,$4,$5,'DRAFT',$6::text::timestamptz,$7)")
                        .bind(s.quote_id.as_str()).bind(&s.billing_account_ref).bind(&s.source_revision)
                        .bind(s.currency.as_str()).bind(&s.revision_digest).bind(s.expires_at.to_string()).bind(&body)
                        .execute(tx.conn()).await.map_err(unavailable)?;
                    (s, true)
                }
                QuoteOp::Accept(quote_id, rev_digest, src_rev) => {
                    let mut s = load_quote(&mut tx, &quote_id, true)
                        .await?
                        .ok_or(ProblemCode::ReferenceUnknown)?;
                    let stale = rev_digest != s.revision_digest
                        || src_rev.as_deref().is_some_and(|r| r != s.source_revision)
                        || at.inner() > s.expires_at.inner();
                    if stale {
                        return Err(ProblemCode::QuoteStale.into());
                    }
                    let emit = match s.state {
                        QuoteState::Draft => {
                            let n = sqlx::query("UPDATE billium_rating_quote SET state='ACCEPTED',accepted_at=$2::text::timestamptz WHERE id=$1 AND state='DRAFT'")
                                .bind(s.quote_id.as_str()).bind(at.to_string()).execute(tx.conn()).await.map_err(unavailable)?.rows_affected();
                            if n != 1 {
                                return Err(ProblemCode::QuoteStale.into());
                            }
                            (s.state, s.accepted_at) = (QuoteState::Accepted, Some(at));
                            true
                        }
                        QuoteState::Accepted => false,
                        QuoteState::Booked => {
                            return Err(ProblemCode::InvoiceTransitionInvalid.into());
                        }
                    };
                    (s, emit)
                }
                QuoteOp::Book(quote_id, rev_digest) => {
                    let mut s = load_quote(&mut tx, &quote_id, true)
                        .await?
                        .ok_or(ProblemCode::ReferenceUnknown)?;
                    if s.seller_ref != scope.seller || s.environment != scope.environment {
                        return Err(ProblemCode::AuthDenied.into());
                    }
                    if rev_digest
                        .as_deref()
                        .is_some_and(|d| d != s.revision_digest)
                    {
                        return Err(ProblemCode::QuoteStale.into());
                    }
                    let emit = match s.state {
                        QuoteState::Draft => {
                            return Err(ProblemCode::InvoiceTransitionInvalid.into());
                        }
                        QuoteState::Booked => {
                            verify_booked_charge(&mut tx, &s).await?;
                            false
                        }
                        QuoteState::Accepted => {
                            if s.accepted_at
                                .is_none_or(|acc| acc.inner() > s.expires_at.inner())
                                || at.inner() > s.expires_at.inner()
                            {
                                return Err(ProblemCode::QuoteStale.into());
                            }
                            let chg = with_prefix(c.id(), "chg")?;
                            (s.state, s.booked_at, s.charge_id) =
                                (QuoteState::Booked, Some(at), Some(chg.clone()));
                            let n = sqlx::query("UPDATE billium_rating_quote SET state='BOOKED',booked_at=$2::text::timestamptz,charge_id=$3 WHERE id=$1 AND state='ACCEPTED'")
                                .bind(s.quote_id.as_str()).bind(at.to_string()).bind(chg.as_str()).execute(tx.conn()).await.map_err(unavailable)?.rows_affected();
                            if n != 1 {
                                return Err(ProblemCode::InvoiceTransitionInvalid.into());
                            }
                            let body = JsonObject::encode(&s)?.canonical()?;
                            sqlx::query("INSERT INTO billium_rating_booked_charge (id,quote_id,revision_digest,receipt_id,total_minor,currency,body) VALUES ($1,$2,$3,$4,$5,$6,$7)")
                                .bind(chg.as_str()).bind(s.quote_id.as_str()).bind(&s.revision_digest).bind(c.id().as_str())
                                .bind(s.total_amount.minor).bind(s.total_amount.currency.as_str()).bind(&body)
                                .execute(tx.conn()).await.map_err(unavailable)?;
                            true
                        }
                    };
                    (s, emit)
                }
            };
            tx.event_destinations.clone_from(&self.event_destinations);
            let receipt = record(
                &mut tx,
                &c,
                class,
                JsonObject::encode(&s)?,
                emit.then_some((topic, at)),
            )
            .await?;
            tx.commit().await.map_err(problem)?;
            Ok(receipt)
        })
    }
}

impl SemanticQuery<ReadQuote> for PgPricing {
    type Context = TenantScope;
    type Output = Option<QuoteSnapshot>;

    fn execute<'a>(
        &'a self,
        scope: &'a TenantScope,
        query: ReadQuote,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            let mut tx = self.store.begin_read(scope).await.map_err(problem)?;
            let s = load_quote(&mut tx, &query.0, false).await?;
            tx.commit().await.map_err(problem)?;
            Ok(s)
        })
    }
}
