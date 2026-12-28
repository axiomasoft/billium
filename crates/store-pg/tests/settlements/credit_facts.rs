use super::*;
use billium_finbridge::ReadFacts;

pub(super) async fn issue(
    ledger: &Ledger,
    n: u64,
    invoice: &str,
    obligation: &str,
    snapshot: Option<JsonObject>,
) -> Result<(), Box<dyn Error>> {
    let draft = CreateInvoice {
        billing_account_ref: ACCOUNT.into(),
        invoice_ref: invoice.into(),
        customer_ref: "buyer".into(),
        snapshot,
        lines: vec![InvoiceLineInput {
            obligation_ref: obligation.into(),
            tax_minor: 0,
            snapshot: None,
        }],
    };
    accepted(
        &ledger
            .dispatch(n, &format!("create-{invoice}"), &draft)
            .await?,
    )?;
    let issue = IssueInvoice {
        billing_account_ref: ACCOUNT.into(),
        invoice_ref: invoice.into(),
        expected_revision: Some(1),
    };
    accepted(
        &ledger
            .dispatch(n + 1, &format!("issue-{invoice}"), &issue)
            .await?,
    )?;
    Ok(())
}

pub(super) async fn batch(
    mut ledger: Ledger,
    first: &str,
    second: &str,
) -> Result<(), Box<dyn Error>> {
    let scope = &ledger.ctx.scope;
    ledger.store = ledger.store.with_accounting_export(
        scope.clone(),
        JsonObject::encode(&json!({"taxabilityClass":"STANDARD_TAXABLE","priceIncludesVat":true}))?,
    )?;
    let snapshot = JsonObject::encode(&json!({
        "taxContext":{"taxabilityClass":"STANDARD_TAXABLE","priceIncludesVat":false},
        "contractRef":"issued-contract"
    }))?;
    issue(&ledger, 56, "inv-b", first, Some(snapshot)).await?;
    issue(&ledger, 58, "inv-c", second, None).await?;
    observe(&ledger, 6, "pay-c", 1, "0.00").await?;
    let rub = "RUB".parse()?;
    let post = |op, n, obligation: &str, minor| Allocate {
        billing_account_ref: ACCOUNT.into(),
        allocation_ref: format!("batch-{n}"),
        obligation_ref: obligation.into(),
        money: Money::new(minor, rub),
        source: source(op),
        cause: "manual".into(),
    };
    for (n, obligation, minor) in [(60, first, 101), (61, second, 202), (62, first, 303)] {
        let input = post("pay-c", n, obligation, minor);
        accepted(&ledger.dispatch(n, &input.allocation_ref, &input).await?)?;
    }
    observe(&ledger, 7, "pay-c", 2, "100.00").await?;
    let refund = ReallocatePayment {
        refunded_minor: 10_000,
        mode: ReallocationMode::CreditNote,
        source_authority: AUTHORITY.into(),
        payment_ref: "pay-c".into(),
        policy_version: "refund/1".into(),
    };
    let receipt = ledger.dispatch(63, "batch-refund", &refund).await?;
    accepted(&receipt)?;
    let replay = ledger.dispatch(64, "batch-refund", &refund).await?;
    assert!(replay.replayed);
    assert_eq!(receipt.id, replay.id);
    verify_facts(&ledger).await?;
    isolation::assert_isolated(
        &ledger.store,
        scope,
        isolation::tables![
            "billium_accounting_fact",
            "billium_invoice_line",
            "billium_balance_checkpoint"
        ],
    )
    .await?;

    // DEBT was issued before export was enabled. Its missing original must
    // roll back the other note, reversals, checkpoints, outbox and receipt.
    observe(&ledger, 8, "pay-d", 1, "0.00").await?;
    for (n, obligation) in [(65, DEBT), (66, second)] {
        let input = post("pay-d", n, obligation, 100);
        accepted(&ledger.dispatch(n, &input.allocation_ref, &input).await?)?;
    }
    observe(&ledger, 9, "pay-d", 2, "100.00").await?;
    let missing = ReallocatePayment {
        payment_ref: "pay-d".into(),
        ..refund
    };
    let runner = billium_store_pg::PgFinancialRunner::new(
        ledger.store.clone(),
        billium_store_pg::ReceivableHandler::<ReallocatePayment>::new(ledger.at),
    );
    let id = ledger_fixture::id(67)?;
    let result = runner
        .dispatch(
            &ledger.ctx,
            "missing-original",
            prepare_command(id.clone(), &missing)?,
        )
        .await;
    assert_eq!(
        result.err().map(|p| p.code()),
        Some(ProblemCode::RecoveryRequired)
    );
    let mut tx = ledger.store.begin_read(scope).await?;
    let counts: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_idempotency_receipt WHERE id=$1),
                (SELECT count(*) FROM billium_outbox_event WHERE receipt_id=$1),
                (SELECT count(*) FROM billium_allocation WHERE receipt_id=$1),
                (SELECT count(*) FROM billium_accounting_fact),
                (SELECT count(*) FROM billium_balance_checkpoint)",
    )
    .bind(id.as_str())
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(counts, (0, 0, 0, 13, 13));
    tx.commit().await?;
    Ok(())
}

async fn verify_facts(ledger: &Ledger) -> Result<(), Box<dyn Error>> {
    let scope = &ledger.ctx.scope;
    let facts = ledger
        .store
        .execute(
            scope,
            ReadFacts {
                after_cursor: 0,
                limit: 20,
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(facts.through, 11);
    let envelopes: Vec<Value> = facts
        .envelopes
        .iter()
        .map(|bytes| serde_json::from_slice(bytes))
        .collect::<Result<_, _>>()?;
    assert_eq!(envelopes.len(), 11);
    // Golden receipt from the per-note lookup. Multiple placements on one
    // obligation share an invoice but must produce distinct notes in LIFO order.
    let expected = [
        (
            0,
            "3.03",
            "sha256:b2614cbe358cc71eac975e00b4ccb0b4b99df25f9fb2bcf78b52760eab78422e",
            "sha256:e4d22dfd3aff4f5a243f43bf7e6f5e6ded19632042f215d4d840868d47adc5b3",
        ),
        (
            1,
            "2.02",
            "sha256:009a79f5bd1993d69e1dd7c6d3e894c404e51d345e11a623bec7177c1b091f0d",
            "sha256:578eb716b30dced0be44c065f641a6fb811050a2354dcffeae345e3762560b07",
        ),
        (
            0,
            "1.01",
            "sha256:249616832f3160e628aecee5e36d9f1280994001ffb9c9cd95192aeb555c88b3",
            "sha256:1bda63089395e4cb8e79e7f98c8dfc5ffebea8e3704503b95b91d9e81d1dd869",
        ),
    ];
    for (offset, (invoice, amount, source, digest)) in expected.into_iter().enumerate() {
        let reversal = &envelopes[5 + offset];
        assert_eq!(reversal["factType"], "allocation.reversed");
        assert_eq!(
            reversal["originalFactRef"],
            envelopes[4 - offset]["sourceFactRef"]
        );
        assert_eq!(reversal["money"]["amount"], amount);
        let note = &envelopes[8 + offset];
        assert_eq!(note["factType"], "credit_note.issued");
        assert_eq!(note["cursorSeq"], (9 + offset).to_string());
        assert_eq!(note["money"], json!({"amount":amount,"currency":"RUB"}));
        assert_eq!(note["originalFactRef"], envelopes[invoice]["sourceFactRef"]);
        assert_eq!(note["sourceFactRef"], source);
        assert_eq!(note["digest"], digest);
        assert_eq!(note["taxContext"]["priceIncludesVat"], invoice == 1);
        assert!(note.get("contractRef").is_none());
    }
    let mut tx = ledger.store.begin_read(scope).await?;
    let economic: Vec<String> = sqlx::query_scalar(
        "SELECT economic_sha256 FROM billium_accounting_fact
         WHERE fact_type='credit_note.issued' ORDER BY cursor_seq",
    )
    .fetch_all(tx.conn())
    .await?;
    assert_eq!(
        economic,
        [
            "sha256:024c04329c5b99e5833b0f74ea432f258efe71214f634b4025e0c71acdbab5d1",
            "sha256:4f94b244bc3588ca4d1b5a798099d3fcd7310b85bd3161f7484ab8565500fc89",
            "sha256:dac02e6c20b7448cf30b9b26147d7d71c3fd0ac25c73098cacf7d4add4292b69",
        ]
    );
    tx.commit().await?;
    Ok(())
}
