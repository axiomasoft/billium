use std::error::Error;

use billium_core::{CurrencyCode, DecimalId, PrefixedUlid, RoundingMode, UtcTimestamp, WireMoney};
use billium_platform::ReceiptResult;
use billium_ports::CommandBus;
use billium_rating::{
    DraftQuoteInput, QuoteCommand, QuoteLine, QuoteOp, QuoteSnapshot, RevRecPolicy,
};
use billium_store_pg::{PgPricing, PgStore, TenantScope};

pub(super) type Res<T = ()> = Result<T, Box<dyn Error>>;

pub(super) fn quote_cmd_id(seq: u64) -> Res<PrefixedUlid> {
    Ok(PrefixedUlid::from_parts("cmd", 1_700_000_000_000, 0, seq)?)
}

pub(super) fn q8_input(
    account: &str,
    source_revision: &str,
    ttl_secs: i64,
) -> Res<DraftQuoteInput> {
    let rub = CurrencyCode::parse("RUB")?;
    let line = |line_ref: &str, minor: i64| QuoteLine {
        line_ref: line_ref.into(),
        base_amount: WireMoney::new(minor, rub),
        quantity: 1,
        numerator: 1,
        denominator: 1,
        rounding_mode: RoundingMode::HalfEven,
        amount: None,
        tax_regime: "STANDARD_TAXABLE".into(),
        tax_exemption_basis: None,
        revrec_policy: RevRecPolicy::PointInTime,
    };
    Ok(DraftQuoteInput {
        billing_account_ref: account.into(),
        source_revision: source_revision.into(),
        currency: rub,
        period_start: "2026-12-01T00:00:00Z".parse()?,
        period_end: "2027-01-01T00:00:00Z".parse()?,
        lines: vec![
            line("site-a-point-2", 12_000),
            line("site-b-point-5", 19_500),
        ],
        ttl_seconds: Some(DecimalId::new(ttl_secs)?),
    })
}

#[allow(dead_code)]
pub(super) async fn seed_rating_modules(store: &PgStore, scope: &TenantScope) -> Res {
    let mut setup = store.begin_write(scope).await?;
    sqlx::query(
        "INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
         VALUES ('mod_01J00000000000000000000000',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'platform','accepting',1,1,1),
                ('mod_01J00000000000000000000001',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'rating','accepting',1,2,1)",
    )
    .execute(setup.conn())
    .await?;
    setup.commit().await?;
    Ok(())
}

pub(super) async fn draft_and_accept_q8(
    pricing: &PgPricing,
    scope: &TenantScope,
    key_prefix: &str,
    seq_base: u64,
    account: &str,
    ttl_secs: i64,
    at: UtcTimestamp,
) -> Res<QuoteSnapshot> {
    let rev = format!("{key_prefix}-rev-1");
    let draft = pricing
        .dispatch(
            scope,
            &format!("{key_prefix}-draft"),
            QuoteCommand {
                id: quote_cmd_id(seq_base)?,
                received_at: at,
                op: QuoteOp::Draft(q8_input(account, &rev, ttl_secs)?),
            },
        )
        .await
        .map_err(|p| p.title)?;
    let ReceiptResult::Accepted { body, .. } = draft.result else {
        return Err("expected accepted draft".into());
    };
    let snap: QuoteSnapshot = body.decode()?;
    let accept = pricing
        .dispatch(
            scope,
            &format!("{key_prefix}-accept"),
            QuoteCommand {
                id: quote_cmd_id(seq_base + 1)?,
                received_at: at,
                op: QuoteOp::Accept(
                    snap.quote_id.clone(),
                    snap.revision_digest.clone(),
                    Some(rev),
                ),
            },
        )
        .await
        .map_err(|p| p.title)?;
    let ReceiptResult::Accepted { body, .. } = accept.result else {
        return Err("expected accepted quote".into());
    };
    Ok(body.decode()?)
}

#[allow(dead_code)]
pub(super) async fn book_q8(
    pricing: &PgPricing,
    scope: &TenantScope,
    account: &str,
    prefix: &str,
    seq_base: u64,
    at: UtcTimestamp,
) -> Res<QuoteSnapshot> {
    let snap = draft_and_accept_q8(pricing, scope, prefix, seq_base, account, 3600, at).await?;
    let booked = pricing
        .dispatch(
            scope,
            &format!("{prefix}-book"),
            QuoteCommand {
                id: quote_cmd_id(seq_base + 2)?,
                received_at: at,
                op: QuoteOp::Book(snap.quote_id, Some(snap.revision_digest)),
            },
        )
        .await
        .map_err(|p| p.title)?;
    let ReceiptResult::Accepted { body, .. } = booked.result else {
        return Err("expected booked charge".into());
    };
    Ok(body.decode()?)
}
