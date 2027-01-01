//! Write-offs against one invoice never exceed the receivable that is still open.
//! The invoice itself does not change, so only the correction journal can bound them.
use std::error::Error;

use billium_core::{Money, ProblemCode};
use billium_ledger::{CreateInvoice, InvoiceLineInput, IssueInvoice, RecordWriteOff};
use billium_testkit::TestPg19;
use sqlx::{Connection, PgConnection};

#[path = "support/active_session.rs"]
mod active_session;
#[path = "support/customer_credit.rs"]
mod customer_credit;
#[path = "support/ledger.rs"]
mod ledger;
#[path = "support/receivables.rs"]
mod ledger_fixture;
#[expect(dead_code, reason = "Only the counted barrier is needed here")]
#[path = "support/lock_wait.rs"]
mod lock_wait;
mod support;

use customer_credit::{client, debt, posting, seed};
use ledger::Ledger;
use ledger_fixture::accepted;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

async fn issue(ledger: &Ledger, first: u64, invoice: &str, obligation: &str) -> TestResult {
    let create = CreateInvoice {
        billing_account_ref: "account".into(),
        invoice_ref: invoice.into(),
        customer_ref: "buyer".into(),
        snapshot: None,
        lines: vec![InvoiceLineInput {
            obligation_ref: obligation.into(),
            tax_minor: 0,
            snapshot: None,
        }],
    };
    let issue = IssueInvoice {
        billing_account_ref: "account".into(),
        invoice_ref: invoice.into(),
        expected_revision: Some(1),
    };
    let key = |step: &str| format!("{step}-{invoice}");
    accepted(&ledger.dispatch(first, &key("create"), &create).await?)?;
    accepted(&ledger.dispatch(first + 1, &key("issue"), &issue).await?)?;
    Ok(())
}

fn write_off(invoice: &str, correction: &str, minor: i64) -> TestResult<RecordWriteOff> {
    Ok(RecordWriteOff {
        billing_account_ref: "account".into(),
        correction_ref: correction.into(),
        invoice_ref: invoice.into(),
        money: Money::new(minor, "RUB".parse()?),
        reason: "bad_debt".into(),
    })
}

/// Journal entries, published events and the total written off for one invoice.
async fn recorded(ledger: &Ledger, invoice: &str) -> TestResult<(i64, i64, i64)> {
    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let row = sqlx::query_as(
        "SELECT count(*), count(e.id), coalesce(sum((c.evidence::jsonb->>'amount_minor')::bigint),0)::bigint
         FROM billium_receivable_correction c JOIN billium_invoice i ON i.id=c.invoice_id
         LEFT JOIN billium_outbox_event e ON e.receipt_id=c.receipt_id
         WHERE i.invoice_ref=$1 AND c.kind='write_off.recorded.v1'",
    )
    .bind(invoice)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(row)
}

#[tokio::test]
async fn write_offs_share_the_open_receivable() -> TestResult {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let ledger = client(store, support::TENANT, 1)?;
    active_session::install_active_session(pg, &ledger.store, &ledger.ctx.scope).await?;
    seed(&ledger, 1, 1000).await?;
    issue(&ledger, 3, "partly-paid", "bill").await?;
    accepted(&ledger.dispatch(5, "pay", &posting("pay", 300)?).await?)?;

    // 1000 issued less 300 paid leaves 700. Only the journal remembers each write-off.
    let first = write_off("partly-paid", "wo-1", 400)?;
    let original = ledger.dispatch(6, "wo-1", &first).await?;
    accepted(&original)?;
    for (n, reference, minor, expected) in [
        (7, "wo-over", 301, Err(ProblemCode::AllocationExceedsOpen)),
        (8, "wo-max", 1000, Err(ProblemCode::AllocationExceedsOpen)),
        (10, "wo-rest", 300, Ok(())),
        (11, "wo-extra", 1, Err(ProblemCode::AllocationExceedsOpen)),
    ] {
        let input = write_off("partly-paid", reference, minor)?;
        let receipt = ledger.dispatch(n, reference, &input).await?;
        assert_eq!(accepted(&receipt).map(|_| ()), expected, "{reference}");
    }
    // The same correction still replays after the receivable is exhausted.
    let twin = ledger.dispatch(12, "wo-1-again", &first).await?;
    assert_eq!(accepted(&twin)?, accepted(&original)?);
    assert_eq!(recorded(&ledger, "partly-paid").await?, (2, 2, 700));

    // Two writers that each fit alone wait for the same invoice. Only one may win.
    // One barrier plus two concurrent write-offs on distinct connections.
    let (_, store) = fixture.connect_with_limit(3).await?;
    let ledger = client(store, support::TENANT, 1)?;
    let money = Money::new(1000, "RUB".parse()?);
    accepted(
        &ledger
            .dispatch(20, "debt-2", &debt("bill-2", "contract-2", money))
            .await?,
    )?;
    issue(&ledger, 21, "contended", "bill-2").await?;
    let mut observer = PgConnection::connect(&pg.admin_url()).await?;
    let mut barrier = ledger.store.begin_write(&ledger.ctx.scope).await?;
    sqlx::query("SELECT id FROM billium_invoice WHERE invoice_ref='contended' FOR UPDATE")
        .fetch_one(barrier.conn())
        .await?;
    let left = write_off("contended", "race-a", 600)?;
    let right = write_off("contended", "race-b", 600)?;
    let release = async {
        lock_wait::blocked_writers(&mut observer, 2).await?;
        barrier.rollback().await?;
        Ok::<_, Box<dyn Error>>(())
    };
    let (left, right, released) = tokio::join!(
        ledger.dispatch(30, "race-a", &left),
        ledger.dispatch(31, "race-b", &right),
        release
    );
    released?;
    let results = [left?, right?].map(|receipt| accepted(&receipt).map(|_| ()));
    assert!(
        results.contains(&Ok(())) && results.contains(&Err(ProblemCode::AllocationExceedsOpen)),
        "{results:?}"
    );
    assert_eq!(recorded(&ledger, "contended").await?, (1, 1, 600));
    Ok(())
}
