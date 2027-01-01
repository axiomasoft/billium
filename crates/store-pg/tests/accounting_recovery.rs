//! Cash observed from an external executor reaches accounting once, and history recorded before
//! export was enabled is published through backfill in a recovery session.
use std::error::Error;

use billium_core::{Money, PrefixedUlid, ProblemCode};
use billium_finbridge::BackfillAccountingEvent;
use billium_ledger::{Allocate, AllocationSource, RecordWriteOff};
use billium_platform::JsonObject;
use billium_ports::CommandBus;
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
mod support;

use allocation_fixture::{
    ACCOUNT, AUTHORITY, observe_payment, observe_totals, seed_two_line_invoice,
};
use ledger::Ledger;
use ledger_fixture::{accepted, context};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn ledger(store: PgStore) -> TestResult<Ledger> {
    let scope = TenantScope::new(support::TENANT, "inst-test", "seller-p", "test")?;
    Ok(Ledger {
        ctx: context(&scope)?,
        store,
        at: "2026-12-01T00:00:00Z".parse()?,
    })
}

fn exporting(store: &PgStore) -> TestResult<Ledger> {
    let ledger = ledger(store.clone())?;
    let tax = json!({"taxabilityClass":"STANDARD_TAXABLE","priceIncludesVat":true});
    let store = ledger
        .store
        .with_accounting_export(ledger.ctx.scope.clone(), JsonObject::encode(&tax)?)?;
    Ok(Ledger { store, ..ledger })
}

fn with_cash(mut ledger: Ledger) -> Ledger {
    ledger.store = ledger.store.with_observed_payment_cash();
    ledger
}

/// Invoice `name` for 600 + 400, settled by `intent-<name>`.
async fn invoice(ledger: &Ledger, n: u64, name: &str) -> TestResult {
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
    .await
}

fn pay(name: &str, line: &str, reference: &str, minor: i64) -> TestResult<Allocate> {
    Ok(Allocate {
        billing_account_ref: ACCOUNT.into(),
        allocation_ref: reference.into(),
        obligation_ref: format!("{name}-{line}"),
        money: Money::new(minor, "RUB".parse()?),
        source: AllocationSource::Payment {
            source_authority: AUTHORITY.into(),
            operation_ref: format!("pay-{name}"),
        },
        cause: "manual".into(),
    })
}

type Fact = (String, i64, i64, i64);

/// `(type, movement, open receivable, unapplied cash)` after `cursor`.
async fn facts(ledger: &Ledger, cursor: i64) -> TestResult<Vec<Fact>> {
    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let rows = sqlx::query_as(
        "SELECT f.fact_type,abs(CASE WHEN c.ar_delta<>0 THEN c.ar_delta ELSE c.cash_delta END)::bigint,
                c.open_ar::bigint,c.unapplied_cash::bigint
         FROM billium_accounting_fact f JOIN billium_balance_checkpoint c USING (cursor_seq)
         WHERE f.cursor_seq>$1 ORDER BY f.cursor_seq",
    )
    .bind(cursor)
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(rows)
}

fn expected(list: &[(&str, i64, i64, i64)]) -> Vec<Fact> {
    list.iter()
        .map(|(kind, minor, ar, cash)| ((*kind).to_owned(), *minor, *ar, *cash))
        .collect()
}

async fn events(ledger: &Ledger, topics: &[&str]) -> TestResult<Vec<PrefixedUlid>> {
    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM billium_outbox_event WHERE type=ANY($1) ORDER BY tx_id,ordinal",
    )
    .bind(topics)
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(ids
        .iter()
        .map(|id| PrefixedUlid::parse(id))
        .collect::<Result<_, _>>()?)
}

async fn backfill(ledger: &Ledger, event: &PrefixedUlid) -> Result<(), ProblemCode> {
    ledger
        .store
        .dispatch(
            &ledger.ctx.scope,
            event.as_str(),
            BackfillAccountingEvent(event.clone()),
        )
        .await
        .map_err(|p| p.code())
}

#[tokio::test]
async fn observed_cash_and_earlier_history_reach_accounting() -> TestResult {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let scope = ledger(store.clone())?.ctx.scope;
    active_session::install_active_session(pg, &store, &scope).await?;
    cumulative_totals_become_separate_movements(&store).await?;
    cash_precedes_the_allocation_that_spends_it(&store).await?;
    history_before_export_is_backfilled(pg, &store).await
}

async fn cumulative_totals_become_separate_movements(store: &PgStore) -> TestResult {
    let silent = exporting(store)?;
    invoice(&silent, 100, "inv").await?;
    let issued = facts(&silent, 0).await?;
    assert_eq!(issued, expected(&[("invoice.issued", 1000, 1000, 0)]));
    // Without the switch an observation stays out of accounting, as before.
    observe_totals(&silent, 1, "intent-inv", "pay-inv", 1, ("4.00", "0.00")).await?;
    assert_eq!(facts(&silent, 1).await?, vec![]);

    // The next revision also publishes the movement observed before the switch.
    let ledger = with_cash(silent);
    observe_totals(&ledger, 2, "intent-inv", "pay-inv", 2, ("10.00", "3.00")).await?;
    let moved = expected(&[
        ("payment.captured", 400, 1000, 400),
        ("payment.captured", 600, 1000, 1000),
        ("refund.succeeded", 300, 1000, 700),
    ]);
    assert_eq!(facts(&ledger, 1).await?, moved);
    // A revision without new money adds nothing.
    observe_totals(&ledger, 3, "intent-inv", "pay-inv", 3, ("10.00", "3.00")).await?;
    assert_eq!(facts(&ledger, 1).await?, moved);

    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let linked: bool = sqlx::query_scalar(
        "SELECT r.original_fact_ref=c.source_fact_ref AND r.envelope_buyer=c.envelope_buyer
         FROM (SELECT *,convert_from(envelope,'UTF8')::jsonb->>'buyerPartyRef' AS envelope_buyer
               FROM billium_accounting_fact) r,
              (SELECT *,convert_from(envelope,'UTF8')::jsonb->>'buyerPartyRef' AS envelope_buyer
               FROM billium_accounting_fact) c
         WHERE r.fact_type='refund.succeeded' AND c.cursor_seq=2",
    )
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert!(linked);

    accepted(
        &ledger
            .dispatch(110, "p1", &pay("inv", "a", "p1", 600)?)
            .await?,
    )?;
    assert_eq!(
        facts(&ledger, 4).await?,
        expected(&[("allocation.applied", 600, 400, 100)])
    );
    Ok(())
}

async fn cash_precedes_the_allocation_that_spends_it(store: &PgStore) -> TestResult {
    let ledger = with_cash(exporting(store)?);
    // No intent names a buyer yet, so this payment cannot be exported and cannot be spent.
    observe_payment(&ledger, 4, "intent-late", "pay-late", "6.00").await?;
    assert_eq!(facts(&ledger, 5).await?, vec![]);
    invoice(&ledger, 200, "late").await?;
    let spend = pay("late", "a", "late-p", 600)?;
    accepted(&ledger.dispatch(210, "late-p", &spend).await?)?;
    let settled = expected(&[
        ("invoice.issued", 1000, 1400, 100),
        ("payment.captured", 600, 1400, 700),
        ("allocation.applied", 600, 800, 100),
    ]);
    assert_eq!(facts(&ledger, 5).await?, settled);
    assert!(ledger.dispatch(211, "late-p", &spend).await?.replayed);
    assert_eq!(facts(&ledger, 5).await?, settled);
    Ok(())
}

/// Debt written off before export was enabled blocks its settlement until the history is
/// published. Nothing is lost: the same payment command succeeds afterwards.
async fn history_before_export_is_backfilled(pg: &TestPg19, store: &PgStore) -> TestResult {
    let before = ledger(store.clone())?;
    for (n, name) in [(300, "old"), (400, "back")] {
        invoice(&before, n, name).await?;
        let sequence = i64::try_from(n / 100 + 2)?;
        observe_payment(
            &before,
            sequence,
            &format!("intent-{name}"),
            &format!("pay-{name}"),
            "10.00",
        )
        .await?;
        let write_off = RecordWriteOff {
            billing_account_ref: ACCOUNT.into(),
            correction_ref: format!("{name}-wo"),
            invoice_ref: name.into(),
            money: Money::new(1000, "RUB".parse()?),
            reason: "bad_debt".into(),
        };
        accepted(
            &before
                .dispatch(n + 10, &format!("{name}-wo"), &write_off)
                .await?,
        )?;
    }
    // This write-off was even restored and settled while nobody exported.
    accepted(
        &before
            .dispatch(411, "back-p", &pay("back", "a", "back-p", 600)?)
            .await?,
    )?;

    let mut ledger = with_cash(exporting(store)?);
    ledger.store = ledger.store.with_write_off_reversals();
    let spend = pay("old", "a", "old-p", 600)?;
    let blocked = ledger.dispatch(311, "old-p", &spend).await;
    let problem = blocked.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        problem.contains(ProblemCode::RecoveryRequired.as_str()),
        "{problem}"
    );
    assert_eq!(facts(&ledger, 8).await?, vec![]);

    // Backfill needs a successor session in recovery, so no writer runs beside it.
    let history = events(
        &ledger,
        &[
            "invoice.issued.v1",
            "payment.outcome.v1",
            "write_off.recorded.v1",
            "write_off.reversed.v1",
            "allocation.applied.v1",
        ],
    )
    .await?;
    assert_eq!(
        backfill(&ledger, &history[0]).await,
        Err(ProblemCode::RecoveryRequired)
    );
    let mut owner = PgConnection::connect(&pg.admin_url()).await?;
    sqlx::query("UPDATE billing_test.billium_financial_session SET state='sealed',sealed_at=clock_timestamp()")
        .execute(&mut owner)
        .await?;
    sqlx::query(
        "INSERT INTO billing_test.billium_financial_session
         (id,tenant_id,installation_ref,epoch,external_owner_session_ref,deployment_generation,
          external_attachment_generation,authority_epoch,state)
         VALUES ('ses_01J00000000000000000000009',$1,'inst-test',2,'owner-2',1,1,2,'recovery')",
    )
    .bind(support::TENANT)
    .execute(&mut owner)
    .await?;

    // A consumer that cannot read reversals yet does not receive one through the back door.
    let unready = with_cash(exporting(store)?);
    let reversals = events(&ledger, &["write_off.reversed.v1"]).await?;
    assert_eq!(reversals.len(), 1);
    assert_eq!(
        backfill(&unready, &reversals[0]).await,
        Err(ProblemCode::CapabilityUnsupported)
    );
    assert_eq!(facts(&ledger, 8).await?, vec![]);

    for _ in 0..2 {
        for event in &history {
            backfill(&ledger, event)
                .await
                .map_err(|code| format!("{event}: {code:?}"))?;
        }
    }
    assert_eq!(
        facts(&ledger, 8).await?,
        expected(&[
            ("invoice.issued", 1000, 1800, 100),
            ("payment.captured", 1000, 1800, 1100),
            ("write_off.recorded", 1000, 800, 1100),
            ("invoice.issued", 1000, 1800, 1100),
            ("payment.captured", 1000, 1800, 2100),
            ("write_off.recorded", 1000, 800, 2100),
            ("write_off.reversed", 600, 1400, 2100),
            ("allocation.applied", 600, 800, 1500),
        ])
    );

    sqlx::query(
        "UPDATE billing_test.billium_financial_session
         SET state='active',activation_certificate_ref='certificate:2' WHERE epoch=2",
    )
    .execute(&mut owner)
    .await?;
    let session = ledger.ctx.session.as_mut().ok_or("missing session")?;
    session.owner_session_ref = "owner-2".into();
    session.authority_epoch = 2;
    session.epoch = 2;
    session.certificate = "certificate:2".into();
    accepted(&ledger.dispatch(311, "old-p", &spend).await?)?;
    assert_eq!(
        facts(&ledger, 16).await?,
        expected(&[
            ("write_off.reversed", 600, 1400, 1500),
            ("allocation.applied", 600, 800, 900),
        ])
    );
    Ok(())
}
