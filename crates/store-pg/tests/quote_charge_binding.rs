//! PG19 integration checks for E43a (Z48/Z49): bind exactly one booked charge
//! to an accepted quote revision, enforce expiry before booking, verify persisted
//! charge and receipt on booked reads/retries, reject payer drift, and serialize
//! concurrent booking attempts with distinct command keys.

#[path = "support/isolation.rs"]
mod isolation;
#[path = "support/quotes.rs"]
mod quotes;
mod support;

use billium_core::{ProblemCode, UtcTimestamp};
use billium_platform::ReceiptResult;
use billium_ports::{CommandBus, SemanticQuery};
use billium_rating::{QuoteCommand, QuoteOp, QuoteSnapshot, QuoteState, ReadQuote};
use billium_store_pg::{PgPricing, TenantScope};
use billium_testkit::TestPg19;
use quotes::{Res, draft_and_accept_q8, q8_input, quote_cmd_id, seed_rating_modules};
use sqlx::{Connection, PgConnection, postgres::PgConnectOptions};

#[tokio::test]
async fn booking_enforces_state_expiry_payer_concurrency_and_charge_parity_pg19() -> Res {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect_with_limit(2).await?;
    let scope = TenantScope::new(support::TENANT, "inst-e43a", "seller-1", "test")?;
    let other_seller = TenantScope::new(support::TENANT, "inst-e43a", "seller-2", "test")?;
    seed_rating_modules(&store, &scope).await?;
    let pricing = PgPricing::new(store.clone());
    let t0: UtcTimestamp = "2026-12-01T00:00:00Z".parse()?;
    let t_exp: UtcTimestamp = "2026-12-01T00:01:00Z".parse()?;
    let t_late: UtcTimestamp = "2026-12-01T00:01:01Z".parse()?;

    let book_cmd = |seq, qid, dig, at| -> Res<QuoteCommand> {
        Ok(QuoteCommand {
            id: quote_cmd_id(seq)?,
            received_at: at,
            op: QuoteOp::Book(qid, Some(dig)),
        })
    };

    // 1. Z48: Draft q8 -> Book before Accept must fail without creating charge or booked event.
    let draft_rcpt = pricing
        .dispatch(
            &scope,
            "k8-draft",
            QuoteCommand {
                id: quote_cmd_id(1)?,
                received_at: t0,
                op: QuoteOp::Draft(q8_input("payer-p", "order-k8-rev-1", 60)?),
            },
        )
        .await
        .map_err(|p| p.title)?;
    let ReceiptResult::Accepted { body, .. } = draft_rcpt.result else {
        return Err("expected draft receipt".into());
    };
    let drafted: QuoteSnapshot = body.decode()?;
    assert_eq!(drafted.total_amount.minor, 31_500);

    let err_draft = pricing
        .dispatch(
            &scope,
            "k8-book-before-accept",
            book_cmd(
                2,
                drafted.quote_id.clone(),
                drafted.revision_digest.clone(),
                t0,
            )?,
        )
        .await
        .err();
    assert_eq!(
        err_draft,
        Some(ProblemCode::InvoiceTransitionInvalid.into())
    );

    // 2. Accept q8, then verify expired Book and payer-changed digest are rejected.
    let acc_rcpt = pricing
        .dispatch(
            &scope,
            "k8-accept",
            QuoteCommand {
                id: quote_cmd_id(3)?,
                received_at: t0,
                op: QuoteOp::Accept(
                    drafted.quote_id.clone(),
                    drafted.revision_digest.clone(),
                    Some("order-k8-rev-1".into()),
                ),
            },
        )
        .await
        .map_err(|p| p.title)?;
    let ReceiptResult::Accepted { body, .. } = acc_rcpt.result else {
        return Err("expected accept receipt".into());
    };
    let accepted: QuoteSnapshot = body.decode()?;
    assert_eq!(accepted.state, QuoteState::Accepted);

    let payer_swap = pricing
        .dispatch(
            &scope,
            "payer-f-draft",
            QuoteCommand {
                id: quote_cmd_id(4)?,
                received_at: t0,
                op: QuoteOp::Draft(q8_input("payer-f", "order-k8-rev-1", 60)?),
            },
        )
        .await
        .map_err(|p| p.title)?;
    let ReceiptResult::Accepted {
        body: swap_body, ..
    } = payer_swap.result
    else {
        return Err("expected payer-f draft".into());
    };
    let swapped: QuoteSnapshot = swap_body.decode()?;
    assert_ne!(swapped.revision_digest, accepted.revision_digest);

    for (seq, key, digest, at) in [
        (
            5,
            "k8-book-expired",
            accepted.revision_digest.clone(),
            t_late,
        ),
        (6, "k8-book-payer-swap", swapped.revision_digest, t0),
    ] {
        let cmd = book_cmd(seq, accepted.quote_id.clone(), digest, at)?;
        let err = pricing.dispatch(&scope, key, cmd).await.err();
        assert_eq!(err, Some(ProblemCode::QuoteStale.into()), "case {key}");
    }

    // Cross-seller cannot read or book accepted q8.
    assert!(
        pricing
            .execute(&other_seller, ReadQuote(accepted.quote_id.clone()))
            .await
            .map_err(|p| p.title)?
            .is_none()
    );
    let err_cross = pricing
        .dispatch(
            &other_seller,
            "k8-book-other-seller",
            book_cmd(
                7,
                accepted.quote_id.clone(),
                accepted.revision_digest.clone(),
                t0,
            )?,
        )
        .await
        .err();
    assert_eq!(err_cross, Some(ProblemCode::ReferenceUnknown.into()));

    // 3. Z48/Z49: Concurrent Book at exact expiry boundary with two distinct command keys.
    let (_, store_b) = fixture.connect().await?;
    let pricing_b = PgPricing::new(store_b);
    let c1 = book_cmd(
        10,
        accepted.quote_id.clone(),
        accepted.revision_digest.clone(),
        t_exp,
    )?;
    let c2 = book_cmd(
        11,
        accepted.quote_id.clone(),
        accepted.revision_digest.clone(),
        t_exp,
    )?;
    let (r1, r2) = tokio::join!(
        pricing.dispatch(&scope, "k8-book-tab-1", c1),
        pricing_b.dispatch(&scope, "k8-book-tab-2", c2),
    );
    let (r1, r2) = (r1.map_err(|p| p.title)?, r2.map_err(|p| p.title)?);
    let (ReceiptResult::Accepted { body: b1, .. }, ReceiptResult::Accepted { body: b2, .. }) =
        (&r1.result, &r2.result)
    else {
        return Err("expected accepted concurrent bookings".into());
    };
    let (s1, s2): (QuoteSnapshot, QuoteSnapshot) = (b1.decode()?, b2.decode()?);
    let charge_id = s1.charge_id.clone().ok_or("missing charge id")?;
    assert_eq!(
        (s1.state, s2.state),
        (QuoteState::Booked, QuoteState::Booked)
    );
    assert_eq!(s2.charge_id.as_ref(), Some(&charge_id));
    assert_eq!(
        (s1.total_amount.minor, s2.total_amount.minor),
        (31_500, 31_500)
    );

    // 4. Recovery after expiry: booked quote still returns verified charge on same & new keys.
    let c_rep = book_cmd(
        12,
        accepted.quote_id.clone(),
        accepted.revision_digest.clone(),
        t_late,
    )?;
    assert!(
        pricing
            .dispatch(&scope, "k8-book-tab-1", c_rep)
            .await
            .map_err(|p| p.title)?
            .replayed
    );
    let c_new = book_cmd(
        13,
        accepted.quote_id.clone(),
        accepted.revision_digest.clone(),
        t_late,
    )?;
    let after_exp = pricing
        .dispatch(&scope, "k8-book-after-expiry-check", c_new)
        .await
        .map_err(|p| p.title)?;
    let ReceiptResult::Accepted { body: b3, .. } = after_exp.result else {
        return Err("expected booked verification after expiry".into());
    };
    assert_eq!(
        b3.decode::<QuoteSnapshot>()?.charge_id.as_ref(),
        Some(&charge_id)
    );

    let mut read = store.begin_read(&scope).await?;
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_rating_booked_charge),
                (SELECT total_minor FROM billium_rating_booked_charge WHERE id=$1),
                (SELECT count(*) FROM billium_outbox_event WHERE type='rating.quote.booked.v1')",
    )
    .bind(charge_id.as_str())
    .fetch_one(read.conn())
    .await?;
    read.commit().await?;
    assert_eq!(counts, (1, 31_500, 1));

    // 5. Tampered or missing booked charge row must fail verification on Booked path.
    let q_t = draft_and_accept_q8(&pricing, &scope, "tamper", 20, "payer-p", 60, t0).await?;
    let bt = pricing
        .dispatch(
            &scope,
            "tamper-book-1",
            book_cmd(22, q_t.quote_id.clone(), q_t.revision_digest.clone(), t0)?,
        )
        .await
        .map_err(|p| p.title)?;
    let ReceiptResult::Accepted { body: tb, .. } = bt.result else {
        return Err("expected tamper quote booking".into());
    };
    let tamper_chg = tb
        .decode::<QuoteSnapshot>()?
        .charge_id
        .ok_or("missing tamper charge")?;

    let owner_opts: PgConnectOptions = pg.admin_url().parse()?;
    let mut owner = PgConnection::connect_with(&owner_opts).await?;
    for sql in [
        "ALTER TABLE billing_test.billium_rating_booked_charge DISABLE TRIGGER append_only",
        "UPDATE billing_test.billium_rating_booked_charge SET total_minor = 31499 WHERE id = $1",
        "ALTER TABLE billing_test.billium_rating_booked_charge ENABLE TRIGGER append_only",
    ] {
        let q = sqlx::query(sql);
        if sql.contains("$1") {
            q.bind(tamper_chg.as_str()).execute(&mut owner).await?;
        } else {
            q.execute(&mut owner).await?;
        }
    }
    let err_tamper = pricing
        .dispatch(
            &scope,
            "tamper-book-verify",
            book_cmd(23, q_t.quote_id.clone(), q_t.revision_digest.clone(), t0)?,
        )
        .await
        .err();
    assert_eq!(err_tamper, Some(ProblemCode::IdempotencyConflict.into()));

    for sql in [
        "ALTER TABLE billing_test.billium_rating_booked_charge DISABLE TRIGGER append_only",
        "DELETE FROM billing_test.billium_rating_booked_charge WHERE id = $1",
        "ALTER TABLE billing_test.billium_rating_booked_charge ENABLE TRIGGER append_only",
    ] {
        let q = sqlx::query(sql);
        if sql.contains("$1") {
            q.bind(tamper_chg.as_str()).execute(&mut owner).await?;
        } else {
            q.execute(&mut owner).await?;
        }
    }
    let err_missing = pricing
        .dispatch(
            &scope,
            "tamper-book-missing",
            book_cmd(24, q_t.quote_id, q_t.revision_digest, t0)?,
        )
        .await
        .err();
    assert_eq!(err_missing, Some(ProblemCode::LookupUnavailable.into()));

    let tbls = isolation::tables!("billium_rating_quote", "billium_rating_booked_charge");
    isolation::assert_isolated(&store, &scope, tbls).await?;
    Ok(())
}
