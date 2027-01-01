//! Settling a written-off debt first restores the part it settles. Accounting then sees the
//! write-off, its reversal and the settlement, and the receivable never goes negative.
use std::error::Error;

use billium_core::{Money, PrefixedUlid, ProblemCode};
use billium_ledger::{
    Allocate, AllocationSource, CreditNoteLine, CreditNoteMode, IssueCreditNote, MarkUncollectible,
    RecordWriteOff, ReverseAllocation, ReverseWriteOff,
};
use billium_platform::{FinancialTransaction, JsonObject, OutboxEvent};
use billium_store_pg::{PgStore, TenantScope};
use billium_testkit::TestPg19;
use serde_json::json;
use sqlx::{Connection, PgConnection};

#[path = "support/active_session.rs"]
mod active_session;
#[expect(
    dead_code,
    reason = "Only the invoice and payment helpers are needed here"
)]
#[path = "support/allocation_fixture.rs"]
mod allocation_fixture;
#[path = "support/ledger.rs"]
mod ledger;
#[path = "support/receivables.rs"]
mod ledger_fixture;
#[expect(dead_code, reason = "Only the counted barrier is needed here")]
#[path = "support/lock_wait.rs"]
mod lock_wait;
mod support;

use allocation_fixture::{ACCOUNT, AUTHORITY, observe_payment, seed_two_line_invoice};
use ledger::Ledger;
use ledger_fixture::{accepted, context};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// Export is on, but no consumer has confirmed the reversal fact yet.
fn exporting(store: PgStore) -> TestResult<Ledger> {
    let scope = TenantScope::new(support::TENANT, "inst-test", "seller-p", "test")?;
    let tax = json!({"taxabilityClass":"STANDARD_TAXABLE","priceIncludesVat":true});
    Ok(Ledger {
        ctx: context(&scope)?,
        store: store.with_accounting_export(scope, JsonObject::encode(&tax)?)?,
        at: "2026-12-01T00:00:00Z".parse()?,
    })
}

fn ready(mut ledger: Ledger) -> Ledger {
    ledger.store = ledger.store.with_write_off_reversals();
    ledger
}

fn rub(minor: i64) -> TestResult<Money> {
    Ok(Money::new(minor, "RUB".parse()?))
}

/// Invoice `name` for 600 + 400 and a captured payment of `paid`.
async fn invoice(ledger: &Ledger, n: u64, name: &str, paid: &str) -> TestResult {
    let (a, b) = (format!("{name}-a"), format!("{name}-b"));
    seed_two_line_invoice(
        ledger,
        "RUB".parse()?,
        n,
        name,
        &format!("intent-{name}"),
        &format!("sha256:{:064x}", 1),
        [(&a, &a, "one", 600), (&b, &b, "two", 400)],
    )
    .await?;
    let sequence = i64::try_from(n / 100)?;
    observe_payment(
        ledger,
        sequence,
        &format!("intent-{name}"),
        &format!("pay-{name}"),
        paid,
    )
    .await?;
    // The executor reports the cash itself. The observation alone carries no captured fact.
    let (event, receipt) = (
        PrefixedUlid::from_parts("evt", 0, 1, n)?,
        PrefixedUlid::from_parts("cmd", 0, 1, n)?,
    );
    let mut tx = ledger.store.begin_write(&ledger.ctx.scope).await?;
    sqlx::query(
        "INSERT INTO billium_idempotency_receipt (id,command_kind,command_key,digest)
         VALUES ($1,'payment.captured',$2,$3)",
    )
    .bind(receipt.as_str())
    .bind(name)
    .bind(format!("sha256:{n:064x}"))
    .execute(tx.conn())
    .await?;
    let payload = json!({"providerAccountRef":"merchant","providerEffectRef":name,
        "buyerPartyRef":"payer-p","money":{"currency":"RUB","amount":paid}});
    tx.append_event(
        &receipt,
        &OutboxEvent {
            id: event,
            topic: "payment.captured.v1".into(),
            occurred_at: ledger.at,
            payload: JsonObject::encode(&payload)?,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

fn pay(name: &str, line: &str, reference: &str, minor: i64) -> TestResult<Allocate> {
    Ok(Allocate {
        billing_account_ref: ACCOUNT.into(),
        allocation_ref: reference.into(),
        obligation_ref: format!("{name}-{line}"),
        money: rub(minor)?,
        source: AllocationSource::Payment {
            source_authority: AUTHORITY.into(),
            operation_ref: format!("pay-{name}"),
        },
        cause: "manual".into(),
    })
}

fn write_off(name: &str, correction: &str, minor: i64) -> TestResult<RecordWriteOff> {
    Ok(RecordWriteOff {
        billing_account_ref: ACCOUNT.into(),
        correction_ref: correction.into(),
        invoice_ref: name.into(),
        money: rub(minor)?,
        reason: "bad_debt".into(),
    })
}

/// Facts after `cursor` as `(type, minor)`. Every balance on the way must be nonnegative,
/// and each reversal must point at the write-off it undoes.
async fn facts(ledger: &Ledger, cursor: i64) -> TestResult<(Vec<(String, i64)>, (i64, i64))> {
    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let rows: Vec<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT f.fact_type,abs(CASE WHEN c.ar_delta<>0 THEN c.ar_delta ELSE c.cash_delta END)::bigint,
                c.open_ar::bigint,c.unapplied_cash::bigint
         FROM billium_accounting_fact f JOIN billium_balance_checkpoint c USING (cursor_seq)
         WHERE f.cursor_seq>$1 ORDER BY f.cursor_seq",
    )
    .bind(cursor)
    .fetch_all(tx.conn())
    .await?;
    let unlinked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM billium_accounting_fact r WHERE r.fact_type='write_off.reversed'
         AND NOT EXISTS (SELECT FROM billium_accounting_fact w WHERE w.fact_type='write_off.recorded'
            AND w.source_fact_ref=convert_from(r.envelope,'UTF8')::jsonb->>'originalFactRef')",
    )
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(unlinked, 0);
    assert!(rows.iter().all(|row| row.2 >= 0 && row.3 >= 0), "{rows:?}");
    let last = rows.last().ok_or("no facts")?;
    let balance = (last.2, last.3);
    Ok((
        rows.into_iter().map(|row| (row.0, row.1)).collect(),
        balance,
    ))
}

async fn head(ledger: &Ledger) -> TestResult<i64> {
    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let head =
        sqlx::query_scalar("SELECT coalesce(max(cursor_seq),0) FROM billium_accounting_fact")
            .fetch_one(tx.conn())
            .await?;
    tx.commit().await?;
    Ok(head)
}

fn expected(list: &[(&str, i64)]) -> Vec<(String, i64)> {
    list.iter().map(|(t, m)| ((*t).to_owned(), *m)).collect()
}

fn refused(result: TestResult<billium_platform::CommandReceipt>, code: ProblemCode) {
    let error = result.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(error.contains(code.as_str()), "{error}");
}

#[tokio::test]
async fn settling_written_off_debt_restores_it_first() -> TestResult {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let ledger = exporting(store.clone())?;
    active_session::install_active_session(pg, &ledger.store, &ledger.ctx.scope).await?;
    payment_restores_only_the_debt_it_settles(ledger).await?;
    // That invoice is settled and leaves 100 of unapplied cash in every later balance.
    uncollectible_debt_returns_only_by_command(ready(exporting(store)?)).await?;
    // One barrier and two writers.
    let (_, store) = fixture.connect_with_limit(3).await?;
    let ledger = ready(exporting(store)?);
    concurrent_write_off_and_payment_count_the_debt_once(pg, ledger).await?;
    let (_, store) = fixture.connect().await?;
    earlier_excess_write_off_is_undone_by_command(ready(exporting(store)?)).await
}

async fn payment_restores_only_the_debt_it_settles(ledger: Ledger) -> TestResult {
    invoice(&ledger, 100, "inv", "7.00").await?;
    accepted(
        &ledger
            .dispatch(110, "wo", &write_off("inv", "wo", 400)?)
            .await?,
    )?;

    // 600 was never written off, so the first line needs no reversal even before the switch.
    accepted(
        &ledger
            .dispatch(111, "p1", &pay("inv", "a", "p1", 600)?)
            .await?,
    )?;
    let start = head(&ledger).await?;
    let rest = pay("inv", "b", "p2", 100)?;
    refused(
        ledger.dispatch(112, "p2", &rest).await,
        ProblemCode::CapabilityUnsupported,
    );
    assert_eq!(head(&ledger).await?, start);

    // Nothing of the refused command remains: the same key succeeds after the switch.
    let ledger = ready(ledger);
    let first = ledger.dispatch(113, "p2", &rest).await?;
    accepted(&first)?;
    assert_eq!(
        facts(&ledger, start).await?,
        (
            expected(&[("write_off.reversed", 100), ("allocation.applied", 100)]),
            (0, 0)
        )
    );
    let replay = ledger.dispatch(114, "p2", &rest).await?;
    assert_eq!((replay.replayed, &replay.id), (true, &first.id));
    assert_eq!(head(&ledger).await?, start + 2);

    // Undoing the payment leaves the restored 100 open. Only a new command writes it off.
    let undo = ReverseAllocation {
        billing_account_ref: ACCOUNT.into(),
        original_entry_ref: "allocation:p2".into(),
        remainder: None,
        reversal_ref: "undo".into(),
        cause: "bounced".into(),
    };
    accepted(&ledger.dispatch(115, "undo", &undo).await?)?;
    assert_eq!(
        facts(&ledger, start + 2).await?,
        (expected(&[("allocation.reversed", 100)]), (100, 100))
    );
    let over = ledger
        .dispatch(116, "over", &write_off("inv", "over", 101)?)
        .await?;
    assert_eq!(accepted(&over), Err(ProblemCode::AllocationExceedsOpen));
    accepted(
        &ledger
            .dispatch(117, "again", &write_off("inv", "again", 100)?)
            .await?,
    )?;
    assert_eq!(facts(&ledger, start + 3).await?.1, (0, 100));

    // Two write-offs are now in force, 300 and 100. The newest comes back first.
    let start = head(&ledger).await?;
    let note = |reference: &str, line: &str, minor| -> TestResult<IssueCreditNote> {
        Ok(IssueCreditNote {
            billing_account_ref: ACCOUNT.into(),
            credit_note_ref: reference.into(),
            invoice_ref: "inv".into(),
            mode: CreditNoteMode::OpenOnly,
            lines: vec![CreditNoteLine {
                obligation_ref: format!("inv-{line}"),
                money: rub(minor)?,
            }],
            reason: "goodwill".into(),
            legal_document_ref: None,
        })
    };
    accepted(&ledger.dispatch(118, "cn", &note("cn", "b", 250)?).await?)?;
    let (rows, balance) = facts(&ledger, start).await?;
    assert_eq!(balance, (0, 100));
    let total: i64 = rows
        .iter()
        .filter(|r| r.0 == "write_off.reversed")
        .map(|r| r.1)
        .sum();
    assert_eq!((rows.len(), total), (3, 250));
    assert_eq!(
        rows.last(),
        expected(&[("credit_note.issued", 250)]).first()
    );
    Ok(())
}

async fn uncollectible_debt_returns_only_by_command(ledger: Ledger) -> TestResult {
    invoice(&ledger, 200, "bad", "6.00").await?;
    accepted(
        &ledger
            .dispatch(210, "bad-wo", &write_off("bad", "bad-wo", 1000)?)
            .await?,
    )?;
    let mark = MarkUncollectible {
        billing_account_ref: ACCOUNT.into(),
        invoice_ref: "bad".into(),
        reason_ref: "insolvent".into(),
        authorization_ref: "operator".into(),
    };
    accepted(&ledger.dispatch(211, "bad-mark", &mark).await?)?;
    let start = head(&ledger).await?;
    let blocked = ledger
        .dispatch(212, "bad-p1", &pay("bad", "a", "bad-p1", 600)?)
        .await?;
    assert_eq!(
        accepted(&blocked),
        Err(ProblemCode::InvoiceTransitionInvalid)
    );
    assert_eq!(head(&ledger).await?, start);

    let reverse = |reference: &str, minor| -> TestResult<ReverseWriteOff> {
        Ok(ReverseWriteOff {
            billing_account_ref: ACCOUNT.into(),
            reversal_ref: reference.into(),
            correction_ref: "bad-wo".into(),
            invoice_ref: "bad".into(),
            money: rub(minor)?,
            reason: "buyer_paid".into(),
        })
    };
    for (n, key, minor, outcome) in [
        (
            213,
            "bad-too-much",
            1001,
            Err(ProblemCode::AllocationExceedsOpen),
        ),
        (214, "bad-back", 600, Ok(())),
        (
            215,
            "bad-rest-over",
            401,
            Err(ProblemCode::AllocationExceedsOpen),
        ),
    ] {
        let receipt = ledger.dispatch(n, key, &reverse(key, minor)?).await?;
        assert_eq!(accepted(&receipt).map(|_| ()), outcome, "{key}");
    }
    accepted(
        &ledger
            .dispatch(216, "bad-p2", &pay("bad", "a", "bad-p2", 600)?)
            .await?,
    )?;
    assert_eq!(
        facts(&ledger, start).await?,
        (
            expected(&[("write_off.reversed", 600), ("allocation.applied", 600)]),
            (0, 100)
        )
    );
    Ok(())
}

/// Releases before the capacity check accepted write-offs above the open debt. Such a row still
/// drives the accounting receivable negative until the excess is reversed.
async fn earlier_excess_write_off_is_undone_by_command(ledger: Ledger) -> TestResult {
    let (_, (receivable, _)) = facts(&ledger, 0).await?;
    invoice(&ledger, 400, "old", "7.00").await?;
    accepted(
        &ledger
            .dispatch(410, "old-p", &pay("old", "a", "old-p", 600)?)
            .await?,
    )?;
    accepted(
        &ledger
            .dispatch(411, "old-wo", &write_off("old", "old-wo", 400)?)
            .await?,
    )?;
    // Copy that write-off as the second one the old release would have accepted.
    let receipt = PrefixedUlid::from_parts("cmd", 0, 1, 412)?;
    let mut tx = ledger.store.begin_write(&ledger.ctx.scope).await?;
    sqlx::query(
        "INSERT INTO billium_idempotency_receipt (id,command_kind,command_key,digest)
         VALUES ($1,'ledger.write_off','old-excess',$2)",
    )
    .bind(receipt.as_str())
    .bind(format!("sha256:{:064x}", 412))
    .execute(tx.conn())
    .await?;
    let evidence: String = sqlx::query_scalar(
        "INSERT INTO billium_receivable_correction
            (receipt_id,billing_account_ref,currency,invoice_id,issue_receipt_id,kind,occurred_at,evidence)
         SELECT $1,billing_account_ref,currency,invoice_id,issue_receipt_id,kind,occurred_at,
                replace(replace(evidence,'old-wo','old-excess'),'\"400\"','\"300\"')
         FROM billium_receivable_correction WHERE evidence::jsonb->>'correction_ref'='old-wo'
         RETURNING evidence",
    )
    .bind(receipt.as_str())
    .fetch_one(tx.conn())
    .await?;
    tx.append_event(
        &receipt,
        &OutboxEvent {
            id: PrefixedUlid::from_parts("evt", 0, 1, 412)?,
            topic: "write_off.recorded.v1".into(),
            occurred_at: ledger.at,
            payload: JsonObject::parse(evidence.as_bytes())?,
        },
    )
    .await?;
    let audit: Vec<(String, String, i64, i64)> = sqlx::query_as(include_str!(
        "../../../docs/operations/excess-write-offs.sql"
    ))
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(audit, [(ACCOUNT.to_owned(), "old".to_owned(), 400, 700)]);

    let undo = ReverseWriteOff {
        billing_account_ref: ACCOUNT.into(),
        reversal_ref: "old-undo".into(),
        correction_ref: "old-excess".into(),
        invoice_ref: "old".into(),
        money: rub(300)?,
        reason: "excess".into(),
    };
    accepted(&ledger.dispatch(413, "old-undo", &undo).await?)?;
    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let (kind, restored): (String, i64) = sqlx::query_as(
        "SELECT f.fact_type,c.open_ar::bigint FROM billium_accounting_fact f
         JOIN billium_balance_checkpoint c USING (cursor_seq) ORDER BY cursor_seq DESC LIMIT 1",
    )
    .fetch_one(tx.conn())
    .await?;
    let audit: Vec<(String, String, i64, i64)> = sqlx::query_as(include_str!(
        "../../../docs/operations/excess-write-offs.sql"
    ))
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(
        (kind.as_str(), restored),
        ("write_off.reversed", receivable)
    );
    assert_eq!(audit, []);
    Ok(())
}

async fn concurrent_write_off_and_payment_count_the_debt_once(
    pg: &TestPg19,
    ledger: Ledger,
) -> TestResult {
    invoice(&ledger, 300, "race", "6.00").await?;
    let mut observer = PgConnection::connect(&pg.admin_url()).await?;
    let mut barrier = ledger.store.begin_write(&ledger.ctx.scope).await?;
    sqlx::query("SELECT id FROM billium_invoice WHERE invoice_ref='race' FOR UPDATE")
        .fetch_one(barrier.conn())
        .await?;
    let (gone, paid) = (
        write_off("race", "race-wo", 1000)?,
        pay("race", "a", "race-p", 600)?,
    );
    let release = async {
        lock_wait::blocked_writers(&mut observer, 2).await?;
        barrier.rollback().await?;
        Ok::<_, Box<dyn Error>>(())
    };
    let (gone, paid, released) = tokio::join!(
        ledger.dispatch(310, "race-wo", &gone),
        ledger.dispatch(311, "race-p", &paid),
        release
    );
    released?;
    accepted(&paid?)?;
    // Either the payment restored its 600, or the write-off came second and no longer fits.
    let receivable = match accepted(&gone?) {
        Ok(_) => 0,
        Err(code) => {
            assert_eq!(code, ProblemCode::AllocationExceedsOpen);
            400
        }
    };
    assert_eq!(facts(&ledger, 0).await?.1, (receivable, 100));
    Ok(())
}
