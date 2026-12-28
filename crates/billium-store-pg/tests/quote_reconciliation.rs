//! PG19 reconciliation checks for QuoteSnapshot Z27/Z28 invariants through
//! `PgPricing` (`CommandBus<QuoteCommand>` and `SemanticQuery<ReadQuote>`).

#[path = "support/isolation.rs"]
mod isolation;
mod support;

use std::error::Error;

use billium_core::{
    CurrencyCode, DecimalId, PrefixedUlid, ProblemCode, RoundingMode, WireMoney, scan_json_strict,
    sha256_digest,
};
use billium_platform::ReceiptResult;
use billium_ports::{CommandBus, SemanticQuery};
use billium_rating::{
    DraftQuoteInput, QuoteCommand, QuoteLine, QuoteOp, QuoteSnapshot, QuoteState, ReadQuote,
    RevRecPolicy,
};
use billium_store_pg::{PgPricing, TenantScope};
use billium_testkit::TestPg19;

fn cmd_id(seq: u64) -> Result<PrefixedUlid, Box<dyn Error>> {
    Ok(PrefixedUlid::from_parts("cmd", 1_700_000_000_000, 0, seq)?)
}

fn draft_input(source_revision: &str) -> Result<DraftQuoteInput, Box<dyn Error>> {
    let rub = CurrencyCode::parse("RUB")?;
    let mk_line = |line_ref: &str, minor: i64| QuoteLine {
        line_ref: line_ref.into(),
        base_amount: WireMoney::new(minor, rub),
        quantity: 1,
        numerator: 1,
        denominator: 2,
        rounding_mode: RoundingMode::HalfEven,
        amount: None,
        tax_regime: "STANDARD_TAXABLE".into(),
        tax_exemption_basis: None,
        revrec_policy: RevRecPolicy::PointInTime,
    };
    Ok(DraftQuoteInput {
        billing_account_ref: "acct-network-p".into(),
        source_revision: source_revision.into(),
        currency: rub,
        period_start: "2026-12-01T00:00:00Z".parse()?,
        period_end: "2027-01-01T00:00:00Z".parse()?,
        lines: vec![mk_line("half-five", 5), mk_line("half-seven", 7)],
        ttl_seconds: Some(DecimalId::new(60)?),
    })
}

#[tokio::test]
async fn draft_accept_revision_invariance_and_purpose_drift_pg19() -> Result<(), Box<dyn Error>> {
    let fixture = support::Fixture::install(TestPg19::shared()?).await?;
    let (_, store) = fixture.connect().await?;
    let scope = TenantScope::new(support::TENANT, "quote-recon-inst", "seller-1", "test")?;
    let other_seller = TenantScope::new(support::TENANT, "quote-recon-inst", "seller-2", "test")?;
    let mut setup = store.begin_write(&scope).await?;
    sqlx::query(
        "INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
         VALUES ('mod_01J00000000000000000000000',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'platform','accepting',1,1,1),
                ('mod_01J00000000000000000000001',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'rating','accepting',1,2,1)",
    )
    .execute(setup.conn())
    .await?;
    setup.commit().await?;

    let pricing = PgPricing::new(store.clone()).with_event_destinations(vec!["billing".into()])?;
    let t0 = "2026-12-01T00:00:00Z".parse()?;
    let t_exp = "2026-12-01T00:01:00.000000Z".parse()?;
    let t_late = "2026-12-01T00:01:01Z".parse()?;

    let drafted = pricing
        .dispatch(
            &scope,
            "draft-p7",
            QuoteCommand {
                id: cmd_id(1)?,
                received_at: t0,
                op: QuoteOp::Draft(draft_input("purpose-7")?),
            },
        )
        .await
        .map_err(|p| p.title)?;
    let ReceiptResult::Accepted { body, .. } = drafted.result else {
        return Err("expected accepted draft receipt".into());
    };
    let snap: QuoteSnapshot = body.decode()?;
    let rub = CurrencyCode::parse("RUB")?;
    assert_eq!(snap.state, QuoteState::Draft);
    assert_eq!(snap.lines[0].amount, Some(WireMoney::new(2, rub)));
    assert_eq!(snap.lines[1].amount, Some(WireMoney::new(4, rub)));
    assert_eq!(snap.total_amount, WireMoney::new(6, rub));
    assert_eq!(snap.expires_at, t_exp);

    // Reject full-document digest, purpose drift (7 -> 8), and past-expiry acceptance.
    let full_doc_digest =
        sha256_digest(&scan_json_strict(&serde_json::to_vec(&snap)?)?.canonical_bytes()?);
    assert_ne!(full_doc_digest, snap.revision_digest);
    for (seq, key, rev, src, at) in [
        (2, "acc-full-doc", full_doc_digest, Some("purpose-7"), t0),
        (
            3,
            "acc-purpose-8",
            snap.revision_digest.clone(),
            Some("purpose-8"),
            t0,
        ),
        (
            4,
            "acc-past-expiry",
            snap.revision_digest.clone(),
            Some("purpose-7"),
            t_late,
        ),
    ] {
        let err = pricing
            .dispatch(
                &scope,
                key,
                QuoteCommand {
                    id: cmd_id(seq)?,
                    received_at: at,
                    op: QuoteOp::Accept(snap.quote_id.clone(), rev, src.map(str::to_owned)),
                },
            )
            .await
            .err();
        assert_eq!(err, Some(ProblemCode::QuoteStale.into()), "case {key}");
    }

    // Quote must remain DRAFT with zero accepted events after rejected attempts.
    let still_draft = pricing
        .execute(&scope, ReadQuote(snap.quote_id.clone()))
        .await
        .map_err(|p| p.title)?
        .ok_or("missing draft quote")?;
    assert_eq!(still_draft.state, QuoteState::Draft);
    assert_eq!(still_draft.revision_digest, snap.revision_digest);

    // Accepting at exact expiry boundary (t == expires_at) with matching revision succeeds.
    let acc_cmd = |seq| QuoteCommand {
        id: cmd_id(seq).expect("cmd id"),
        received_at: t_exp,
        op: QuoteOp::Accept(
            snap.quote_id.clone(),
            snap.revision_digest.clone(),
            Some("purpose-7".into()),
        ),
    };
    let accepted_rcpt = pricing
        .dispatch(&scope, "acc-exact-exp", acc_cmd(5))
        .await
        .map_err(|p| p.title)?;
    assert!(!accepted_rcpt.replayed);
    let replay_rcpt = pricing
        .dispatch(&scope, "acc-exact-exp", acc_cmd(6))
        .await
        .map_err(|p| p.title)?;
    assert!(replay_rcpt.replayed);
    assert_eq!(accepted_rcpt.result, replay_rcpt.result);

    let accepted = pricing
        .execute(&scope, ReadQuote(snap.quote_id.clone()))
        .await
        .map_err(|p| p.title)?
        .ok_or("missing accepted quote")?;
    assert_eq!(accepted.state, QuoteState::Accepted);
    assert_eq!(accepted.accepted_at, Some(t_exp));
    assert_eq!(accepted.revision_digest, snap.revision_digest);
    assert_eq!(accepted.total_amount, snap.total_amount);
    assert_eq!(accepted.lines, snap.lines);
    assert_eq!(accepted.expires_at, snap.expires_at);

    // New purpose (8) requires a new quote; previous purpose-7 snapshot remains in history.
    let next_purpose_rcpt = pricing
        .dispatch(
            &scope,
            "draft-p8",
            QuoteCommand {
                id: cmd_id(7)?,
                received_at: t0,
                op: QuoteOp::Draft(draft_input("purpose-8")?),
            },
        )
        .await
        .map_err(|p| p.title)?;
    let ReceiptResult::Accepted {
        body: next_purpose_body,
        ..
    } = next_purpose_rcpt.result
    else {
        return Err("expected accepted purpose-8 draft".into());
    };
    let next_purpose: QuoteSnapshot = next_purpose_body.decode()?;
    assert_ne!(next_purpose.quote_id, snap.quote_id);
    assert_ne!(next_purpose.revision_digest, snap.revision_digest);
    assert_eq!(
        pricing
            .execute(&scope, ReadQuote(snap.quote_id.clone()))
            .await
            .map_err(|p| p.title)?
            .map(|q| (q.state, q.source_revision)),
        Some((QuoteState::Accepted, "purpose-7".into()))
    );

    // Cross-seller RLS isolation and exact effect counts.
    assert!(
        pricing
            .execute(&other_seller, ReadQuote(snap.quote_id))
            .await
            .map_err(|p| p.title)?
            .is_none()
    );
    let mut read = store.begin_read(&scope).await?;
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_rating_quote),
                (SELECT count(*) FROM billium_outbox_event WHERE type='rating.quote.accepted.v1')",
    )
    .fetch_one(read.conn())
    .await?;
    read.commit().await?;
    assert_eq!(counts, (2, 1));
    isolation::assert_isolated(&store, &scope, isolation::tables!["billium_rating_quote"]).await?;
    Ok(())
}
