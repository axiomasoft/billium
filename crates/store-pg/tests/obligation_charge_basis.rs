//! PG19 integration checks for E43b (Z49): protect the economic basis of each
//! line on a booked charge (`charge:<id>:line:<ref>`), verify seller and billing
//! account uniqueness, reject component/terms/price drift and B->3 substitution,
//! block unresolved general debts and third aggregate debts, and forbid standalone
//! invoices covering only one line of a two-line booked charge.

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
    CreateInvoice, InvoiceLineInput, ReadObligation, RecordObligation, format_charge_line_basis,
    prepare_command,
};
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{PgFinancialRunner, PgPricing, ReceivableHandler, TenantScope};
use billium_testkit::TestPg19;
use ledger_fixture::{accepted, context, id};
use quotes::{Res, book_q8};

fn line_obl(
    account: &str,
    obligation_ref: &str,
    basis_ref: String,
    customer_ref: &str,
    component_ref: &str,
    minor: i64,
    terms_digest: &str,
) -> Res<RecordObligation> {
    Ok(RecordObligation {
        billing_account_ref: account.into(),
        obligation_ref: obligation_ref.into(),
        basis_ref,
        customer_ref: customer_ref.into(),
        component_ref: component_ref.into(),
        money: Money::new(minor, CurrencyCode::parse("RUB")?),
        terms_digest: terms_digest.into(),
        price_version_ref: Some("price-q8-v1".into()),
        tax_snapshot_ref: Some("tax-q8-v1".into()),
        due_policy: None,
    })
}

fn invoice_for(invoice_ref: &str, refs: &[&str]) -> CreateInvoice {
    CreateInvoice {
        billing_account_ref: "acct-p".into(),
        invoice_ref: invoice_ref.into(),
        customer_ref: "payer-p".into(),
        snapshot: None,
        lines: refs
            .iter()
            .map(|r| InvoiceLineInput {
                obligation_ref: (*r).into(),
                tax_minor: 0,
                snapshot: None,
            })
            .collect(),
    }
}

#[tokio::test]
async fn charge_line_obligations_guard_uniqueness_drift_substitution_and_legacy_debt() -> Res {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect_with_limit(2).await?;
    let scope = TenantScope::new(support::TENANT, "inst-e43b", "seller-1", "test")?;
    let other_seller = TenantScope::new(support::TENANT, "inst-e43b", "seller-2", "test")?;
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
    let pricing = PgPricing::new(store.clone());
    let q8 = book_q8(&pricing, &scope, "acct-p", "q8", 1, at).await?;
    let chg = q8.charge_id.clone().ok_or("missing charge id")?;
    let (a, b) = (
        format_charge_line_basis(&chg, "site-a-point-2")?,
        format_charge_line_basis(&chg, "site-b-point-5")?,
    );
    let basis_b3 = format_charge_line_basis(&chg, "site-b-point-3")?;
    let bad_digest = format!("sha256:{}", "f".repeat(64));
    let ctx = context(&scope)?;
    let record = PgFinancialRunner::new(
        store.clone(),
        ReceivableHandler::<RecordObligation>::new(at),
    );

    // 1. Record A (12000), simulate restart with fresh pool, replay A with new command key.
    let obl_a = line_obl(
        "acct-p",
        "obl-q8-a",
        a.clone(),
        "payer-p",
        "site-a-point-2",
        12_000,
        &q8.revision_digest,
    )?;
    let r_a1 = record
        .dispatch(&ctx, "key-a-1", prepare_command(id(1)?, &obl_a)?)
        .await
        .map_err(|p| p.title)?;
    accepted(&r_a1)?;
    let (_, store_2) = fixture.connect().await?;
    let rec2 = PgFinancialRunner::new(store_2, ReceivableHandler::<RecordObligation>::new(at));
    let r_a2 = rec2
        .dispatch(&ctx, "key-a-2", prepare_command(id(2)?, &obl_a)?)
        .await
        .map_err(|p| p.title)?;
    assert_eq!(accepted(&r_a1)?, accepted(&r_a2)?);

    // Reject replay of A with drifted account, customer, component, terms, price, or ref.
    let d = q8.revision_digest.as_str();
    let drifts = [
        (
            "a-acct",
            line_obl(
                "acct-other",
                "obl-q8-a",
                a.clone(),
                "payer-p",
                "site-a-point-2",
                12_000,
                d,
            )?,
        ),
        (
            "a-cust",
            line_obl(
                "acct-p",
                "obl-q8-a",
                a.clone(),
                "payer-f",
                "site-a-point-2",
                12_000,
                d,
            )?,
        ),
        (
            "a-comp",
            line_obl(
                "acct-p",
                "obl-q8-a",
                a.clone(),
                "payer-p",
                "site-a-point-9",
                12_000,
                d,
            )?,
        ),
        (
            "a-terms",
            line_obl(
                "acct-p",
                "obl-q8-a",
                a.clone(),
                "payer-p",
                "site-a-point-2",
                12_000,
                &bad_digest,
            )?,
        ),
        (
            "a-amt",
            line_obl(
                "acct-p",
                "obl-q8-a",
                a.clone(),
                "payer-p",
                "site-a-point-2",
                12_001,
                d,
            )?,
        ),
        (
            "a-ref",
            line_obl(
                "acct-p",
                "obl-q8-a-dup",
                a,
                "payer-p",
                "site-a-point-2",
                12_000,
                d,
            )?,
        ),
    ];
    for (idx, (name, bad)) in drifts.into_iter().enumerate() {
        let cmd = prepare_command(id(10 + idx as u64)?, &bad)?;
        assert_eq!(
            rec2.dispatch(&ctx, name, cmd).await.err(),
            Some(ProblemCode::IdempotencyConflict.into()),
            "{name}"
        );
    }

    // 2. Z49: Reject B -> 3 substitution at same amount (19500) and wrong account/terms.
    let bad_b = [
        (
            "sub-b3-basis",
            line_obl(
                "acct-p",
                "obl-b3",
                basis_b3,
                "payer-p",
                "site-b-point-3",
                19_500,
                d,
            )?,
            ProblemCode::ValidationInvalid,
        ),
        (
            "sub-b3-comp",
            line_obl(
                "acct-p",
                "obl-b-c",
                b.clone(),
                "payer-p",
                "site-b-point-3",
                19_500,
                d,
            )?,
            ProblemCode::IdempotencyConflict,
        ),
        (
            "b-wrong-acct",
            line_obl(
                "acct-f",
                "obl-b-a",
                b.clone(),
                "payer-f",
                "site-b-point-5",
                19_500,
                d,
            )?,
            ProblemCode::IdempotencyConflict,
        ),
        (
            "b-wrong-terms",
            line_obl(
                "acct-p",
                "obl-b-t",
                b.clone(),
                "payer-p",
                "site-b-point-5",
                19_500,
                &bad_digest,
            )?,
            ProblemCode::IdempotencyConflict,
        ),
    ];
    for (idx, (name, bad, code)) in bad_b.into_iter().enumerate() {
        let cmd = prepare_command(id(20 + idx as u64)?, &bad)?;
        assert_eq!(
            rec2.dispatch(&ctx, name, cmd).await.err(),
            Some(code.into()),
            "{name}"
        );
    }

    // 3. Reject standalone invoice on A alone before B exists.
    let create_inv =
        PgFinancialRunner::new(store.clone(), ReceivableHandler::<CreateInvoice>::new(at));
    let inv_a = invoice_for("inv-a-only", &["obl-q8-a"]);
    assert_eq!(
        create_inv
            .dispatch(&ctx, "inv-a-only", prepare_command(id(25)?, &inv_a)?)
            .await
            .err(),
        Some(ProblemCode::ValidationInvalid.into())
    );

    // 4. Record B concurrently under two distinct keys -> exactly 1 row for B, total 31500.
    let obl_b = line_obl(
        "acct-p",
        "obl-q8-b",
        b,
        "payer-p",
        "site-b-point-5",
        19_500,
        d,
    )?;
    let (rb1, rb2) = tokio::join!(
        record.dispatch(&ctx, "key-b-tab-1", prepare_command(id(30)?, &obl_b)?),
        rec2.dispatch(&ctx, "key-b-tab-2", prepare_command(id(31)?, &obl_b)?),
    );
    assert_eq!(
        accepted(&rb1.map_err(|p| p.title)?)?,
        accepted(&rb2.map_err(|p| p.title)?)?
    );

    // 5. Reject a third aggregate/total obligation for the same charge.
    for (seq, key, basis) in [
        (32, "third-exact", format!("charge:{chg}")),
        (33, "third-total", format!("charge:{chg}:total")),
    ] {
        let third = line_obl(
            "acct-p",
            &format!("obl-{key}"),
            basis,
            "payer-p",
            "total",
            31_500,
            d,
        )?;
        assert_eq!(
            record
                .dispatch(&ctx, key, prepare_command(id(seq)?, &third)?)
                .await
                .err(),
            Some(ProblemCode::IdempotencyConflict.into()),
            "{key}"
        );
    }

    // 6. Full two-line invoice on A + B succeeds with total 31500.
    let inv_rcpt = create_inv
        .dispatch(
            &ctx,
            "inv-q8-full",
            prepare_command(
                id(35)?,
                &invoice_for("inv-q8-full", &["obl-q8-a", "obl-q8-b"]),
            )?,
        )
        .await
        .map_err(|p| p.title)?;
    let inv_body: serde_json::Value = accepted(&inv_rcpt)?.decode()?;
    assert_eq!(inv_body["total_minor"].as_str(), Some("31500"));

    // Cross-seller RLS isolation and exact counts for q8.
    let cross = store
        .execute(
            &other_seller,
            ReadObligation {
                account: "acct-p".into(),
                reference: "obl-q8-a".into(),
            },
        )
        .await
        .err()
        .map(|p| p.title);
    assert_eq!(cross, Some(ProblemCode::ReferenceUnknown.as_str().into()));
    let mut read = store.begin_read(&scope).await?;
    let q8_totals: (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*), coalesce(sum(amount_due_minor),0)::bigint,
                (SELECT count(*) FROM billium_outbox_event WHERE type='obligation.created.v1')
         FROM billium_obligation WHERE left(basis_ref, length($1)) = $1 OR basis_ref = $2",
    )
    .bind(format!("charge:{chg}:"))
    .bind(format!("charge:{chg}"))
    .fetch_one(read.conn())
    .await?;
    read.commit().await?;
    assert_eq!(q8_totals, (2, 31_500, 2));

    // 7. Unresolved legacy general debt blocks automatic line supplementation and invoicing.
    let q_legacy = book_q8(&pricing, &scope, "acct-p", "legacy", 40, at).await?;
    let chg_legacy = q_legacy.charge_id.ok_or("missing legacy charge")?;
    let mut seed = store.begin_write(&scope).await?;
    sqlx::query(
        "INSERT INTO billium_obligation
         (id, billing_account_ref, obligation_ref, basis_ref, customer_ref, component_ref,
          terms_digest, currency, amount_due_minor)
         VALUES ('obl_01J00000000000000000000999', 'acct-p', 'obl-legacy-total', $1, 'payer-p',
                 'legacy-bundle', $2, 'RUB', 31500)",
    )
    .bind(format!("charge:{chg_legacy}"))
    .bind(&q_legacy.revision_digest)
    .execute(seed.conn())
    .await?;
    seed.commit().await?;

    let legacy_a = line_obl(
        "acct-p",
        "obl-legacy-a",
        format_charge_line_basis(&chg_legacy, "site-a-point-2")?,
        "payer-p",
        "site-a-point-2",
        12_000,
        &q_legacy.revision_digest,
    )?;
    assert_eq!(
        record
            .dispatch(&ctx, "legacy-add-a", prepare_command(id(45)?, &legacy_a)?)
            .await
            .err(),
        Some(ProblemCode::IdempotencyConflict.into())
    );
    assert_eq!(
        create_inv
            .dispatch(
                &ctx,
                "inv-legacy",
                prepare_command(id(46)?, &invoice_for("inv-legacy", &["obl-legacy-total"]))?
            )
            .await
            .err(),
        Some(ProblemCode::ValidationInvalid.into())
    );

    let tbls = isolation::tables!("billium_obligation", "billium_ledger_origin");
    isolation::assert_isolated(&store, &scope, tbls).await?;
    Ok(())
}
