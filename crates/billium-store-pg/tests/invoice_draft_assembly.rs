//! PG19 integration checks for E44a (Z49/Z50): assemble a single `CreateInvoice`
//! draft over the full E43 booked-charge obligation set in original order, enforce
//! seller/account/customer/currency unity, validate 1/2/500/501 line bounds and
//! duplicate references without splitting, and verify rollback and post-commit restart
//! recovery by re-reading under the same role.

#[path = "support/active_session.rs"]
mod active_session;
#[path = "support/isolation.rs"]
mod isolation;
#[path = "support/receivables.rs"]
mod ledger_fixture;
#[path = "support/quotes.rs"]
mod quotes;
mod support;

use billium_core::{CurrencyCode, Money, ProblemCode, UtcTimestamp};
use billium_ledger::{
    CreateInvoice, InvoiceLineInput, ReadInvoice, ReadObligation, RecordObligation,
    format_charge_line_basis, prepare_command,
};
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{PgFinancialRunner, PgPricing, ReceivableHandler, TenantScope};
use billium_testkit::TestPg19;
use ledger_fixture::{accepted, context, id};
use quotes::{Res, book_q8};
use sqlx::{Connection, PgConnection};

#[expect(clippy::too_many_arguments, reason = "compact test fixture builder")]
fn obl(
    account: &str,
    obligation_ref: &str,
    basis_ref: String,
    customer_ref: &str,
    component_ref: &str,
    minor: i64,
    currency: &str,
    terms_digest: &str,
) -> Res<RecordObligation> {
    Ok(RecordObligation {
        billing_account_ref: account.into(),
        obligation_ref: obligation_ref.into(),
        basis_ref,
        customer_ref: customer_ref.into(),
        component_ref: component_ref.into(),
        money: Money::new(minor, CurrencyCode::parse(currency)?),
        terms_digest: terms_digest.into(),
        price_version_ref: Some("price-q8-v1".into()),
        tax_snapshot_ref: Some("tax-q8-v1".into()),
        due_policy: None,
    })
}

fn draft_for(account: &str, inv: &str, cust: &str, refs: &[(&str, i64)]) -> CreateInvoice {
    CreateInvoice {
        billing_account_ref: account.into(),
        invoice_ref: inv.into(),
        customer_ref: cust.into(),
        snapshot: None,
        lines: refs
            .iter()
            .map(|(r, tax)| InvoiceLineInput {
                obligation_ref: (*r).into(),
                tax_minor: *tax,
                snapshot: None,
            })
            .collect(),
    }
}

#[tokio::test]
async fn create_invoice_assembles_full_set_enforces_unity_bounds_and_recovers() -> Res {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect_with_limit(2).await?;
    let scope = TenantScope::new(support::TENANT, "inst-e44a", "seller-1", "test")?;
    let other_seller = TenantScope::new(support::TENANT, "inst-e44a", "seller-2", "test")?;
    active_session::install_active_session(pg, &store, &scope).await?;
    let mut setup = store.begin_write(&scope).await?;
    sqlx::query(
        "INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
         VALUES ('mod_01J00000000000000000000002',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'rating','accepting',1,2,1)",
    )
    .execute(setup.conn())
    .await?;
    setup.commit().await?;

    let at: UtcTimestamp = "2026-12-01T00:00:00Z".parse()?;
    let digest = format!("sha256:{}", "a".repeat(64));
    let ctx = context(&scope)?;
    let pricing = PgPricing::new(store.clone());
    let record = PgFinancialRunner::new(
        store.clone(),
        ReceivableHandler::<RecordObligation>::new(at),
    );
    let create = PgFinancialRunner::new(store.clone(), ReceivableHandler::<CreateInvoice>::new(at));

    // Z49: book q8 (A=12000, B=19500), record A, verify incomplete draft is blocked.
    let q8 = book_q8(&pricing, &scope, "acct-p", "q8-e44a", 1, at).await?;
    let chg = q8.charge_id.clone().ok_or("missing charge id")?;
    let basis_a = format_charge_line_basis(&chg, "site-a-point-2")?;
    let basis_b = format_charge_line_basis(&chg, "site-b-point-5")?;
    let obl_a = obl(
        "acct-p",
        "obl-q8-a",
        basis_a,
        "payer-p",
        "site-a-point-2",
        12_000,
        "RUB",
        &q8.revision_digest,
    )?;
    let r_a = record
        .dispatch(&ctx, "e44a-a", prepare_command(id(10)?, &obl_a)?)
        .await
        .map_err(|p| p.title)?;
    accepted(&r_a)?;
    let partial = draft_for("acct-p", "inv-partial", "payer-p", &[("obl-q8-a", 0)]);
    assert_eq!(
        create
            .dispatch(&ctx, "e44a-partial-a", prepare_command(id(11)?, &partial)?)
            .await
            .err(),
        Some(ProblemCode::ValidationInvalid.into())
    );
    // Reject B->3 substitution at same amount (19500).
    let b3 = obl(
        "acct-p",
        "obl-q8-b3",
        format_charge_line_basis(&chg, "site-b-point-3")?,
        "payer-p",
        "site-b-point-3",
        19_500,
        "RUB",
        &q8.revision_digest,
    )?;
    assert_eq!(
        record
            .dispatch(&ctx, "e44a-b3", prepare_command(id(12)?, &b3)?)
            .await
            .err(),
        Some(ProblemCode::ValidationInvalid.into())
    );
    // Record B concurrently under two keys -> exactly 2 obligations summing to 31500.
    let obl_b = obl(
        "acct-p",
        "obl-q8-b",
        basis_b,
        "payer-p",
        "site-b-point-5",
        19_500,
        "RUB",
        &q8.revision_digest,
    )?;
    let (_, store_peer) = fixture.connect().await?;
    let rec_peer =
        PgFinancialRunner::new(store_peer, ReceivableHandler::<RecordObligation>::new(at));
    let (rb1, rb2) = tokio::join!(
        record.dispatch(&ctx, "e44a-b-1", prepare_command(id(13)?, &obl_b)?),
        rec_peer.dispatch(&ctx, "e44a-b-2", prepare_command(id(14)?, &obl_b)?),
    );
    assert_eq!(
        accepted(&rb1.map_err(|p| p.title)?)?,
        accepted(&rb2.map_err(|p| p.title)?)?
    );

    // Pre-commit fault on billium_invoice_line INSERT leaves 0 drafts.
    let mut admin = PgConnection::connect(&pg.admin_url()).await?;
    sqlx::raw_sql(
        "CREATE FUNCTION billing_test.fail_draft_line() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'injected draft line failure'; END $$;
         CREATE TRIGGER fail_draft_line BEFORE INSERT ON billing_test.billium_invoice_line
         FOR EACH ROW EXECUTE FUNCTION billing_test.fail_draft_line();",
    )
    .execute(&mut admin)
    .await?;
    let q8_draft = draft_for(
        "acct-p",
        "inv-q8-full",
        "payer-p",
        &[("obl-q8-a", 0), ("obl-q8-b", 0)],
    );
    assert!(
        create
            .dispatch(&ctx, "e44a-draft-1", prepare_command(id(20)?, &q8_draft)?)
            .await
            .is_err()
    );
    sqlx::raw_sql(
        "DROP TRIGGER fail_draft_line ON billing_test.billium_invoice_line;
         DROP FUNCTION billing_test.fail_draft_line();",
    )
    .execute(&mut admin)
    .await?;
    assert_eq!(
        store
            .execute(
                &scope,
                ReadInvoice {
                    account: "acct-p".into(),
                    reference: "inv-q8-full".into(),
                },
            )
            .await
            .err()
            .map(|p| p.title),
        Some(ProblemCode::ReferenceUnknown.as_str().into())
    );

    // Create full two-line draft in original order.
    let saved = create
        .dispatch(&ctx, "e44a-draft-1", prepare_command(id(20)?, &q8_draft)?)
        .await
        .map_err(|p| p.title)?;
    let saved_body: serde_json::Value = accepted(&saved)?.decode()?;
    assert_eq!(saved_body["invoice_ref"].as_str(), Some("inv-q8-full"));
    assert_eq!(saved_body["status"].as_str(), Some("draft"));
    assert_eq!(saved_body["revision"].as_i64(), Some(1));
    assert_eq!(saved_body["total_minor"].as_str(), Some("31500"));

    // Duplicate invoice_ref with altered order -> IdempotencyConflict; duplicate line -> ValidationInvalid.
    let altered = draft_for(
        "acct-p",
        "inv-q8-full",
        "payer-p",
        &[("obl-q8-b", 0), ("obl-q8-a", 0)],
    );
    assert_eq!(
        create
            .dispatch(&ctx, "e44a-draft-alt", prepare_command(id(21)?, &altered)?)
            .await
            .err(),
        Some(ProblemCode::IdempotencyConflict.into())
    );
    let dup = draft_for(
        "acct-p",
        "inv-dup-line",
        "payer-p",
        &[("obl-q8-a", 0), ("obl-q8-a", 0)],
    );
    assert_eq!(
        create
            .dispatch(&ctx, "e44a-dup-line", prepare_command(id(22)?, &dup)?)
            .await
            .err(),
        Some(ProblemCode::ValidationInvalid.into())
    );

    // Restart PG19 to simulate lost response after commit; replay and re-read under same role.
    pg.restart()?;
    let (_, store_after) = fixture.connect().await?;
    let create_after = PgFinancialRunner::new(
        store_after.clone(),
        ReceivableHandler::<CreateInvoice>::new(at),
    );
    let replay_same = create_after
        .dispatch(&ctx, "e44a-draft-1", prepare_command(id(20)?, &q8_draft)?)
        .await
        .map_err(|p| p.title)?;
    assert!(replay_same.replayed);
    assert_eq!(replay_same.result, saved.result);
    let replay_new_key = create_after
        .dispatch(&ctx, "e44a-draft-2", prepare_command(id(23)?, &q8_draft)?)
        .await
        .map_err(|p| p.title)?;
    assert_eq!(replay_new_key.result, saved.result);
    let read_back = store_after
        .execute(
            &scope,
            ReadInvoice {
                account: "acct-p".into(),
                reference: "inv-q8-full".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        (read_back.status.as_str(), read_back.revision),
        ("draft", 1)
    );
    assert_eq!((read_back.total.minor, read_back.tax.minor), (31_500, 0));
    assert!(read_back.issued_at.is_none());
    let ordered: Vec<_> = read_back
        .lines
        .iter()
        .map(|l| (l.obligation_ref.as_str(), l.amount.minor))
        .collect();
    assert_eq!(ordered, [("obl-q8-a", 12_000), ("obl-q8-b", 19_500)]);

    // Attaching already-drafted obligations to another invoice_ref -> InvoiceFrozen.
    let steal = draft_for(
        "acct-p",
        "inv-steal",
        "payer-p",
        &[("obl-q8-a", 0), ("obl-q8-b", 0)],
    );
    let steal_res = create_after
        .dispatch(&ctx, "e44a-steal", prepare_command(id(24)?, &steal)?)
        .await
        .map_err(|p| p.title)?;
    assert_eq!(accepted(&steal_res), Err(ProblemCode::InvoiceFrozen));

    // Unity checks: cross-account, cross-customer, cross-currency, cross-seller.
    let rec_after = PgFinancialRunner::new(
        store_after.clone(),
        ReceivableHandler::<RecordObligation>::new(at),
    );
    for (seq, acct, r, cust, cur) in [
        (30, "acct-p", "u-base", "payer-p", "RUB"),
        (31, "acct-other", "u-acct", "payer-p", "RUB"),
        (32, "acct-p", "u-cust", "payer-f", "RUB"),
        (33, "acct-p", "u-cur", "payer-p", "EUR"),
    ] {
        let item = obl(
            acct,
            r,
            format!("basis-{r}"),
            cust,
            "svc",
            100,
            cur,
            &digest,
        )?;
        let res = rec_after
            .dispatch(&ctx, r, prepare_command(id(seq)?, &item)?)
            .await
            .map_err(|p| p.title)?;
        accepted(&res)?;
    }
    for (seq, name, other_ref, expected) in [
        (40, "x-acct", "u-acct", ProblemCode::ReferenceUnknown),
        (41, "x-cust", "u-cust", ProblemCode::ValidationInvalid),
        (42, "x-cur", "u-cur", ProblemCode::MoneyCurrencyMismatch),
    ] {
        let cmd = draft_for("acct-p", name, "payer-p", &[("u-base", 0), (other_ref, 0)]);
        assert_eq!(
            create_after
                .dispatch(&ctx, name, prepare_command(id(seq)?, &cmd)?)
                .await
                .err(),
            Some(expected.into()),
            "{name}"
        );
    }
    for (what, err) in [
        (
            "inv",
            store_after
                .execute(
                    &other_seller,
                    ReadInvoice {
                        account: "acct-p".into(),
                        reference: "inv-q8-full".into(),
                    },
                )
                .await
                .err()
                .map(|p| p.title),
        ),
        (
            "obl",
            store_after
                .execute(
                    &other_seller,
                    ReadObligation {
                        account: "acct-p".into(),
                        reference: "obl-q8-a".into(),
                    },
                )
                .await
                .err()
                .map(|p| p.title),
        ),
    ] {
        assert_eq!(
            err,
            Some(ProblemCode::ReferenceUnknown.as_str().into()),
            "{what}"
        );
    }

    // Bounds: 1 line, 500 lines succeed in exact order; 501 lines rejected without draft/split.
    let one_cmd = draft_for("acct-p", "inv-1-line", "payer-p", &[("u-base", 0)]);
    let one_res = create_after
        .dispatch(&ctx, "e44a-1-line", prepare_command(id(45)?, &one_cmd)?)
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        accepted(&one_res)?.decode::<serde_json::Value>()?["total_minor"].as_str(),
        Some("100")
    );

    let mut seed = store_after.begin_write(&scope).await?;
    let ids: Vec<String> = (1000..1501_u64)
        .map(|n| format!("obl_01J0000000000000000000{n:04}"))
        .collect();
    let refs: Vec<String> = (0..501).map(|i| format!("bulk-{i:03}")).collect();
    let bases: Vec<String> = (0..501).map(|i| format!("basis-bulk-{i:03}")).collect();
    sqlx::query(
        "INSERT INTO billium_obligation
         (id,billing_account_ref,obligation_ref,basis_ref,customer_ref,component_ref,terms_digest,currency,amount_due_minor)
         SELECT id,'acct-p',oref,bref,'payer-p','svc',$4,'RUB',10
         FROM unnest($1::text[],$2::text[],$3::text[]) AS t(id,oref,bref)",
    )
    .bind(&ids)
    .bind(&refs)
    .bind(&bases)
    .bind(&digest)
    .execute(seed.conn())
    .await?;
    seed.commit().await?;

    let refs_501: Vec<(&str, i64)> = refs.iter().map(|r| (r.as_str(), 0)).collect();
    let cmd_501 = draft_for("acct-p", "inv-501", "payer-p", &refs_501);
    assert_eq!(
        create_after
            .dispatch(&ctx, "e44a-501", prepare_command(id(50)?, &cmd_501)?)
            .await
            .err(),
        Some(ProblemCode::ValidationInvalid.into())
    );
    let cmd_500 = draft_for("acct-p", "inv-500", "payer-p", &refs_501[..500]);
    let res_500 = create_after
        .dispatch(&ctx, "e44a-500", prepare_command(id(51)?, &cmd_500)?)
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        accepted(&res_500)?.decode::<serde_json::Value>()?["total_minor"].as_str(),
        Some("5000")
    );
    let read_500 = store_after
        .execute(
            &scope,
            ReadInvoice {
                account: "acct-p".into(),
                reference: "inv-500".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(read_500.lines.len(), 500);
    assert_eq!(read_500.lines[0].obligation_ref, "bulk-000");
    assert_eq!(read_500.lines[499].obligation_ref, "bulk-499");

    // Exact effect counts: 3 drafts (q8, 1-line, 500-line), 0 issued invoices, 0 issued events.
    let mut rd = store_after.begin_read(&scope).await?;
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_invoice),
                (SELECT count(*) FROM billium_invoice WHERE status='issued'),
                (SELECT count(*) FROM billium_outbox_event WHERE type='invoice.issued.v1')",
    )
    .fetch_one(rd.conn())
    .await?;
    let q8_obls: (i64, i64) = sqlx::query_as(
        "SELECT count(*), coalesce(sum(amount_due_minor),0)::bigint FROM billium_obligation
         WHERE left(basis_ref, length($1)) = $1 OR basis_ref = $2",
    )
    .bind(format!("charge:{chg}:"))
    .bind(format!("charge:{chg}"))
    .fetch_one(rd.conn())
    .await?;
    rd.commit().await?;
    assert_eq!(counts, (3, 0, 0));
    assert_eq!(q8_obls, (2, 31_500));

    let tbls = isolation::tables!(
        "billium_invoice",
        "billium_invoice_line",
        "billium_obligation",
        "billium_ledger_origin"
    );
    isolation::assert_isolated(&store_after, &scope, tbls).await?;
    Ok(())
}
