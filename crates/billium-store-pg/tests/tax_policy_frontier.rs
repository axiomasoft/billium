//! Host policy frontier publication, recovery and seller isolation.
#[path = "support/isolation.rs"]
mod isolation;
#[path = "support/publication.rs"]
mod publication;
mod support;

use billium_core::{DecimalId, PrefixedUlid, ProblemCode};
use billium_platform::ReceiptResult;
use billium_ports::{CommandBus, SemanticQuery};
use billium_rating::{
    PublishTaxPolicy, PublishTaxPolicyInput, ReadTaxPolicy, TaxCorrectionPolicy, TaxPolicyHead,
};
use billium_store_pg::{PgPricing, TenantScope};
use billium_testkit::TestPg19;
use std::error::Error;

fn command(
    number: u64,
    expected: Option<DecimalId>,
    version: &str,
) -> Result<PublishTaxPolicy, Box<dyn Error>> {
    Ok(PublishTaxPolicy {
        id: PrefixedUlid::from_parts("cmd", 0, 0, number)?,
        received_at: "2026-12-01T00:00:00Z".parse()?,
        input: PublishTaxPolicyInput {
            expected_revision: expected,
            policy: TaxCorrectionPolicy {
                policy_ref: "billing-tax".into(),
                policy_version: version.into(),
                effective_from: "2026-01-01".parse()?,
                effective_to: Some("2026-12-31".parse()?),
            },
        },
    })
}

#[tokio::test]
async fn policy_publication_is_atomic_replayable_immutable_and_scoped() -> Result<(), Box<dyn Error>>
{
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store) = fixture.connect().await?;
    let scope = TenantScope::new(support::TENANT, "tax-policy", "seller-1", "test")?;
    let mut setup = store.begin_write(&scope).await?;
    sqlx::query("INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
        VALUES ('mod_01J00000000000000000000000',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'platform','accepting',1,1,1),
        ('mod_01J00000000000000000000001',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'rating','accepting',1,2,1)")
        .execute(setup.conn()).await?;
    setup.commit().await?;
    let pricing = PgPricing::new(store.clone()).with_event_destinations(vec!["billing".into()])?;
    publication::interrupt(
        pg,
        pricing.dispatch(&scope, "publish", command(1, None, "v1")?),
    )
    .await?;
    assert!(
        pricing
            .execute(&scope, ReadTaxPolicy("billing-tax".into()))
            .await
            .map_err(|problem| problem.title)?
            .is_none()
    );
    let first = pricing
        .dispatch(&scope, "publish", command(2, None, "v1")?)
        .await
        .map_err(|problem| problem.title)?;
    let ReceiptResult::Accepted { body, .. } = &first.result else {
        return Err("publication refused".into());
    };
    let head: TaxPolicyHead = body.decode()?;
    assert_eq!(head.pin.revision.get(), 1);
    let (_, restarted) = fixture.connect().await?;
    let peer = PgPricing::new(restarted).with_event_destinations(vec!["billing".into()])?;
    let replay = peer
        .dispatch(&scope, "publish", command(3, None, "v1")?)
        .await
        .map_err(|problem| problem.title)?;
    assert!(replay.replayed);
    assert_eq!(replay.result, first.result);
    assert_eq!(
        peer.execute(&scope, ReadTaxPolicy("billing-tax".into()))
            .await
            .map_err(|problem| problem.title)?,
        Some(head.clone())
    );
    let duplicate = peer
        .dispatch(&scope, "same-version", command(4, None, "v1")?)
        .await
        .map_err(|problem| problem.title)?;
    assert_eq!(duplicate.result, first.result);
    assert_eq!(
        peer.dispatch(&scope, "publish", command(5, None, "v2")?)
            .await
            .err(),
        Some(ProblemCode::IdempotencyConflict.into())
    );
    let (left, right) = tokio::join!(
        pricing.dispatch(
            &scope,
            "edition-two",
            command(6, Some(head.pin.revision), "v2")?
        ),
        peer.dispatch(
            &scope,
            "edition-three",
            command(7, Some(head.pin.revision), "v3")?
        ),
    );
    assert_eq!(usize::from(left.is_ok()) + usize::from(right.is_ok()), 1);
    assert_eq!(
        left.err().or(right.err()),
        Some(ProblemCode::IdempotencyConflict.into())
    );
    let latest = pricing
        .execute(&scope, ReadTaxPolicy("billing-tax".into()))
        .await
        .map_err(|problem| problem.title)?
        .ok_or("missing head")?;
    assert_eq!(latest.pin.revision.get(), 2);
    assert_ne!(latest.pin.digest, head.pin.digest);
    assert_eq!(
        pricing
            .dispatch(
                &scope,
                "roll-back-version",
                command(8, Some(latest.pin.revision), "v1")?
            )
            .await
            .err(),
        Some(ProblemCode::IdempotencyConflict.into())
    );
    let mut invalid = command(9, Some(latest.pin.revision), "bad-date")?;
    invalid.input.policy.effective_to = Some("2025-12-31".parse()?);
    assert_eq!(
        pricing.dispatch(&scope, "bad-date", invalid).await.err(),
        Some(ProblemCode::ValidationInvalid.into())
    );
    isolation::assert_isolated(
        &store,
        &scope,
        isolation::tables!("billium_rating_tax_policy"),
    )
    .await?;
    let other = TenantScope::new(support::TENANT, "tax-policy", "other", "test")?;
    assert!(
        peer.execute(&other, ReadTaxPolicy("billing-tax".into()))
            .await
            .map_err(|problem| problem.title)?
            .is_none()
    );
    let mut read = store.begin_read(&scope).await?;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM billium_rating_tax_policy")
        .fetch_one(read.conn())
        .await?;
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM billium_outbox_event WHERE type='rating.tax_policy.published.v1'",
    )
    .fetch_one(read.conn())
    .await?;
    assert_eq!((rows, events), (2, 2));
    read.commit().await?;
    Ok(())
}
