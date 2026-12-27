//! PG19 integration checks for E44b (Z50): bind ledger invoice issuance to legal
//! document numbering through `IssueInvoiceDocument` with expected revision, reject
//! revision conflicts, line-order swaps, and 1-kopeck tax drift without consuming a
//! number, block standalone `IssueInvoice`, and survive lost responses plus price
//! updates with exactly one legal document and original prices.

#[path = "support/active_session.rs"]
mod active_session;
#[path = "support/invoice_docs.rs"]
mod invoice_docs;
#[path = "support/isolation.rs"]
mod isolation;
#[path = "support/publication.rs"]
mod publication;
#[path = "support/quotes.rs"]
mod quotes;
#[path = "support/receivables.rs"]
mod receivables;
mod support;

use billium_core::{
    CurrencyCode, DecimalId, Money, ProblemCode, RoundingMode, UtcTimestamp, WireMoney,
};
use billium_documents::{
    IssueInvoiceDocument, LegalDocument, ReadLegalDocument, ReadNumberJournal,
};
use billium_ledger::{
    CreateInvoice, InvoiceLineInput, IssueInvoice, ReadInvoice, RecordObligation,
    format_charge_line_basis, prepare_command,
};
use billium_platform::JsonObject;
use billium_ports::{CommandBus, SemanticQuery};
use billium_rating::{DraftQuoteInput, QuoteCommand, QuoteLine, QuoteOp, RevRecPolicy};
use billium_store_pg::{PgDocuments, PgFinancialRunner, PgPricing, ReceivableHandler, TenantScope};
use billium_testkit::TestPg19;
use invoice_docs::{
    ACCT, CUST, Res, approve_invoice, assert_unissued, dline, doc_cmd, entity, seed_draft,
    seed_profile_and_series,
};
use quotes::{book_q8, quote_cmd_id};
use receivables::{accepted, context, id};
use serde_json::json;

#[tokio::test]
async fn issue_invoice_document_guards_order_tax_revision_and_price_updates() -> Res {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let scope = TenantScope::new(support::TENANT, "inst-e44b", "seller-1", "test")?;
    let other_seller = TenantScope::new(support::TENANT, "inst-e44b", "seller-2", "test")?;
    active_session::install_active_session(pg, &store, &scope).await?;
    let mut setup = store.begin_write(&scope).await?;
    sqlx::query(
        "INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
         VALUES ('mod_01J00000000000000000000002',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'documents','accepting',1,1,1),
                ('mod_01J00000000000000000000003',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'rating','accepting',1,2,1)",
    )
    .execute(setup.conn())
    .await?;
    setup.commit().await?;

    let at: UtcTimestamp = "2026-12-01T10:00:00Z".parse()?;
    let rub = CurrencyCode::parse("RUB")?;
    let ctx = context(&scope)?;
    let docs = PgDocuments::new(store.clone()).with_event_destinations(vec!["billing".into()])?;
    let pricing = PgPricing::new(store.clone());
    seed_profile_and_series(&docs, &ctx, at).await?;

    // Z50 negative cases: swapped line order & 1-kopeck tax mismatch consume no number.
    for (seq, inv_ref, obls, snap_lines, key) in [
        (
            10_u64,
            "inv-order-bad",
            [("ord-b", 19_500, 3_250), ("ord-a", 12_000, 2_000)],
            vec![
                dline("ord-a", 10_000, 2_000, rub),
                dline("ord-b", 16_250, 3_250, rub),
            ],
            "issue-order-bad",
        ),
        (
            30_u64,
            "inv-tax-bad",
            [("tax-a", 12_000, 2_001), ("tax-b", 19_500, 3_250)],
            vec![
                dline("tax-a", 10_000, 2_000, rub),
                dline("tax-b", 16_250, 3_250, rub),
            ],
            "issue-tax-bad",
        ),
    ] {
        seed_draft(&store, &ctx, at, rub, seq, inv_ref, obls).await?;
        let doc = approve_invoice(&docs, &ctx, at, seq + 10, inv_ref, snap_lines).await?;
        let cmd = IssueInvoiceDocument {
            document: doc,
            ledger: IssueInvoice {
                billing_account_ref: ACCT.into(),
                invoice_ref: inv_ref.into(),
                expected_revision: Some(1),
            },
        };
        let r = docs
            .dispatch(&ctx, key, doc_cmd(seq + 11, at, cmd)?)
            .await
            .map_err(|p| p.title)?;
        assert_eq!(accepted(&r), Err(ProblemCode::InvoiceFrozen), "{key}");
        assert_unissued(&store, &scope, inv_ref, 1).await?;
    }

    // Book q8 (A=12000, B=19500), record obligations, create draft in original order.
    let q8 = book_q8(&pricing, &scope, ACCT, "q8-e44b", 100, at).await?;
    let chg = q8.charge_id.clone().ok_or("missing charge id")?;
    let rec = PgFinancialRunner::new(
        store.clone(),
        ReceivableHandler::<RecordObligation>::new(at),
    );
    for (seq, r, comp, minor) in [
        (50, "obl-q8-a", "site-a-point-2", 12_000),
        (51, "obl-q8-b", "site-b-point-5", 19_500),
    ] {
        let item = RecordObligation {
            billing_account_ref: ACCT.into(),
            obligation_ref: r.into(),
            basis_ref: format_charge_line_basis(&chg, comp)?,
            customer_ref: CUST.into(),
            component_ref: comp.into(),
            money: Money::new(minor, rub),
            terms_digest: q8.revision_digest.clone(),
            price_version_ref: Some("price-q8-v1".into()),
            tax_snapshot_ref: Some("tax-q8-v1".into()),
            due_policy: None,
        };
        let res = rec
            .dispatch(&ctx, r, prepare_command(id(seq)?, &item)?)
            .await
            .map_err(|p| p.title)?;
        accepted(&res)?;
    }
    let create = PgFinancialRunner::new(store.clone(), ReceivableHandler::<CreateInvoice>::new(at));
    let draft = CreateInvoice {
        billing_account_ref: ACCT.into(),
        invoice_ref: "inv-q8-z50".into(),
        customer_ref: CUST.into(),
        snapshot: Some(JsonObject::encode(
            &json!({"buyer":"P","priceVersion":"v1"}),
        )?),
        lines: vec![
            InvoiceLineInput {
                obligation_ref: "obl-q8-a".into(),
                tax_minor: 2_000,
                snapshot: None,
            },
            InvoiceLineInput {
                obligation_ref: "obl-q8-b".into(),
                tax_minor: 3_250,
                snapshot: None,
            },
        ],
    };
    let cr = create
        .dispatch(&ctx, "create-q8", prepare_command(id(55)?, &draft)?)
        .await
        .map_err(|p| p.title)?;
    accepted(&cr)?;
    let valid_doc = approve_invoice(
        &docs,
        &ctx,
        at,
        60,
        "inv-q8-z50",
        vec![
            dline("obl-q8-a", 10_000, 2_000, rub),
            dline("obl-q8-b", 16_250, 3_250, rub),
        ],
    )
    .await?;
    let valid_json = JsonObject::encode(&IssueInvoiceDocument {
        document: valid_doc,
        ledger: IssueInvoice {
            billing_account_ref: ACCT.into(),
            invoice_ref: "inv-q8-z50".into(),
            expected_revision: Some(1),
        },
    })?;

    // Revision conflict leaves draft unissued and number untouched.
    let mut stale: IssueInvoiceDocument = valid_json.decode()?;
    stale.ledger.expected_revision = Some(2);
    let r = docs
        .dispatch(&ctx, "issue-stale-rev", doc_cmd(61, at, stale)?)
        .await
        .map_err(|p| p.title)?;
    assert_eq!(accepted(&r), Err(ProblemCode::InvoiceFrozen));
    assert_unissued(&store, &scope, "inv-q8-z50", 1).await?;

    // Pre-commit interruption on outbox lock leaves draft unissued and number untouched.
    let cmd_int = doc_cmd(70, at, valid_json.decode::<IssueInvoiceDocument>()?)?;
    publication::interrupt(pg, docs.dispatch(&ctx, "issue-q8-ok", cmd_int)).await?;
    assert_unissued(&store, &scope, "inv-q8-z50", 1).await?;

    // Commit valid IssueInvoiceDocument -> 1 number, 1 event carrying legal_document_ref.
    let cmd_ok = doc_cmd(70, at, valid_json.decode::<IssueInvoiceDocument>()?)?;
    let issued_rcpt = docs
        .dispatch(&ctx, "issue-q8-ok", cmd_ok)
        .await
        .map_err(|p| p.title)?;
    let doc: LegalDocument = accepted(&issued_rcpt)?.decode()?;
    assert_eq!(doc.number.legal_number, "INV-2026-000001");
    assert_eq!(
        (doc.subtotal.minor, doc.tax.minor, doc.total.minor),
        (26_250, 5_250, 31_500)
    );

    // Lost response after commit + price catalog update to a higher quote.
    pg.restart()?;
    let (_, store2) = fixture.connect().await?;
    let docs2 = PgDocuments::new(store2.clone());
    let pricing2 = PgPricing::new(store2.clone());
    let higher = DraftQuoteInput {
        billing_account_ref: ACCT.into(),
        source_revision: "q8-price-v2".into(),
        currency: rub,
        period_start: "2026-12-01T00:00:00Z".parse()?,
        period_end: "2027-01-01T00:00:00Z".parse()?,
        lines: vec![QuoteLine {
            line_ref: "site-a-point-2".into(),
            base_amount: WireMoney::new(15_000, rub),
            quantity: 1,
            numerator: 1,
            denominator: 1,
            rounding_mode: RoundingMode::HalfEven,
            amount: None,
            tax_regime: "STANDARD_TAXABLE".into(),
            tax_exemption_basis: None,
            revrec_policy: RevRecPolicy::PointInTime,
        }],
        ttl_seconds: Some(DecimalId::new(3600)?),
    };
    let pr = pricing2
        .dispatch(
            &scope,
            "price-v2-draft",
            QuoteCommand {
                id: quote_cmd_id(200)?,
                received_at: at,
                op: QuoteOp::Draft(higher),
            },
        )
        .await
        .map_err(|p| p.title)?;
    accepted(&pr)?;

    // Replay same key -> same legal document, original prices, same date, no new number.
    let replay = docs2
        .dispatch(
            &ctx,
            "issue-q8-ok",
            doc_cmd(71, at, valid_json.decode::<IssueInvoiceDocument>()?)?,
        )
        .await
        .map_err(|p| p.title)?;
    assert!(replay.replayed);
    assert_eq!(accepted(&replay)?.decode::<LegalDocument>()?, doc);

    // Retry under new key & standalone IssueInvoice -> both rejected with IdempotencyConflict.
    assert_eq!(
        docs2
            .dispatch(
                &ctx,
                "issue-q8-dup-key",
                doc_cmd(72, at, valid_json.decode::<IssueInvoiceDocument>()?)?
            )
            .await
            .err(),
        Some(ProblemCode::IdempotencyConflict.into())
    );
    let standalone =
        PgFinancialRunner::new(store2.clone(), ReceivableHandler::<IssueInvoice>::new(at));
    let raw_issue = valid_json.decode::<IssueInvoiceDocument>()?.ledger;
    assert_eq!(
        standalone
            .dispatch(
                &ctx,
                "standalone-issue",
                prepare_command(id(73)?, &raw_issue)?
            )
            .await
            .err(),
        Some(ProblemCode::IdempotencyConflict.into())
    );

    // Verify invoice, number journal, RLS, outbox event, and source projection.
    let inv = store2
        .execute(
            &scope,
            ReadInvoice {
                account: ACCT.into(),
                reference: "inv-q8-z50".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!((inv.status.as_str(), inv.revision), ("issued", 2));
    assert_eq!(
        inv.issued_at.map(UtcTimestamp::inner),
        Some(doc.number.issued_at.inner())
    );
    let lines: Vec<_> = inv
        .lines
        .iter()
        .map(|l| (l.obligation_ref.as_str(), l.amount.minor, l.tax.minor))
        .collect();
    assert_eq!(
        lines,
        [("obl-q8-a", 12_000, 2_000), ("obl-q8-b", 19_500, 3_250)]
    );
    let journal = docs2
        .execute(
            &scope,
            ReadNumberJournal {
                series_ref: entity("ser", 1)?,
                period_key: "2026".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0].number.legal_number, "INV-2026-000001");
    assert_eq!(
        docs2
            .execute(
                &other_seller,
                ReadLegalDocument(doc.legal_document_ref.clone())
            )
            .await
            .map_err(|p| p.title)?,
        None
    );

    let mut rd = store2.begin_read(&scope).await?;
    let event_body: String = sqlx::query_scalar(
        "SELECT payload FROM billium_outbox_event WHERE type='invoice.issued.v1'",
    )
    .fetch_one(rd.conn())
    .await?;
    let source_body: String = sqlx::query_scalar("SELECT body FROM billium_invoice_issue_source")
        .fetch_one(rd.conn())
        .await?;
    let ev: serde_json::Value = serde_json::from_str(&event_body)?;
    let src: serde_json::Value = serde_json::from_str(&source_body)?;
    assert_eq!(
        ev["legal_document_ref"].as_str(),
        Some(doc.legal_document_ref.as_str())
    );
    assert_eq!(
        src["legal_document_ref"].as_str(),
        Some(doc.legal_document_ref.as_str())
    );
    assert_eq!(ev["total_minor"].as_str(), Some("31500"));
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_document_legal),
                (SELECT count(*) FROM billium_outbox_event WHERE type='invoice.issued.v1'),
                (SELECT count(*) FROM billium_outbox_event WHERE type='documents.legal_document.issued.v1')",
    )
    .fetch_one(rd.conn()).await?;
    rd.commit().await?;
    assert_eq!(counts, (1, 1, 1));
    let tbls = isolation::tables!(
        "billium_document_legal",
        "billium_document_number_journal",
        "billium_invoice_issue_source"
    );
    isolation::assert_isolated(&store2, &scope, tbls).await?;
    Ok(())
}
