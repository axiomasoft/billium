use super::*;

/// One confirmed refund spans an issued invoice and a still unbilled obligation.
/// A failed credit must leave both allocations intact for an ordinary reversal.
pub(super) async fn refund(ledger: &Ledger, unbilled: &str) -> Result<(), Box<dyn Error>> {
    let rub = "RUB".parse()?;
    for (n, obligation, minor) in [(51, unbilled, 600), (52, DEBT, 500)] {
        let allocation = Allocate {
            billing_account_ref: ACCOUNT.into(),
            allocation_ref: format!("mixed-{n}"),
            obligation_ref: obligation.into(),
            money: Money::new(minor, rub),
            source: source("pay-b"),
            cause: "manual".into(),
        };
        accepted(
            &ledger
                .dispatch(n, &allocation.allocation_ref, &allocation)
                .await?,
        )?;
    }
    observe(ledger, 5, "pay-b", 2, "100.00").await?;
    let mut refund = ReallocatePayment {
        refunded_minor: 10_000,
        mode: ReallocationMode::CreditNote,
        source_authority: AUTHORITY.into(),
        payment_ref: "pay-b".into(),
        policy_version: "refund/1".into(),
    };
    let rejected = ledger.dispatch(53, "mixed-credit", &refund).await?;
    assert_eq!(
        accepted(&rejected),
        Err(ProblemCode::InvoiceTransitionInvalid)
    );
    let mut read = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let orphan_rows: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_allocation WHERE receipt_id=$1),
                (SELECT count(*) FROM billium_outbox_event WHERE receipt_id=$1)",
    )
    .bind(rejected.id.as_str())
    .fetch_one(read.conn())
    .await?;
    assert_eq!(orphan_rows, (0, 0));
    read.commit().await?;
    refund.mode = ReallocationMode::Reversal;
    let result = ledger.dispatch(54, "mixed-reversal", &refund).await?;
    let body: Value = accepted(&result)?.decode()?;
    assert_eq!(body["excess_minor"], "1100");
    assert_eq!(body["credit_notes"], json!([]));
    for (reference, open) in [(DEBT, 1999), (unbilled, 10_000)] {
        let debt = ledger
            .store
            .execute(
                &ledger.ctx.scope,
                ReadObligation {
                    account: ACCOUNT.into(),
                    reference: reference.into(),
                },
            )
            .await
            .map_err(|p| p.title)?;
        assert_eq!(debt.open, Money::new(open, rub));
    }
    Ok(())
}
