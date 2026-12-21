use super::*;
use billium_store_pg::PgStore;
use std::sync::atomic::{AtomicBool, Ordering};

struct Takeover<'a> {
    scope: &'a TenantScope,
    competitor: Option<PgRelay>,
    deadline: UtcTimestamp,
    expired: AtomicBool,
}

impl EventPublisher for Takeover<'_> {
    async fn publish(&self, destination: &str, delivery: &Delivery) -> Result<(), ProblemCode> {
        assert_eq!(destination, "backlog");
        assert_eq!(delivery.attempt, 1);
        assert!(
            !self.expired.swap(true, Ordering::SeqCst),
            "expired worker sent the tail"
        );
        // While the first request is in flight a competing worker takes over
        // both messages at the inclusive reclaim boundary.
        let Some(competitor) = &self.competitor else {
            return Ok(());
        };
        let result = competitor
            .dispatch(
                self.scope,
                id("lse", 101)?.as_str(),
                DeliveryCommand::Claim {
                    lane: DeliveryLane::Event,
                    now: self.deadline,
                    limit: 2,
                },
            )
            .await
            .map_err(|p| p.code())?;
        let DeliveryResult::Claimed(claims) = result else {
            return Err(ProblemCode::LookupUnavailable);
        };
        assert_eq!(claims.len(), 2);
        assert_eq!(claims[0].id, delivery.id);
        assert!(claims.iter().all(|claim| claim.attempt == 2));
        Ok(())
    }
}

pub(super) async fn verify(
    fixture: &Fixture,
    store: &PgStore,
    scope: &TenantScope,
) -> Result<(), Box<dyn Error>> {
    let (_, other) = fixture.connect().await?;
    let worker = PgRelay::new(store.clone(), "backlog".into(), 1, 1, 3)?;
    let publisher = Takeover {
        scope,
        competitor: Some(PgRelay::new(other, "backlog".into(), 1, 1, 3)?),
        deadline: "2099-01-01T00:00:01.000001Z".parse()?,
        expired: AtomicBool::new(false),
    };
    let start = "2099-01-01T00:00:00.000001Z".parse()?;
    let clock = || {
        if publisher.expired.load(Ordering::SeqCst) {
            publisher.deadline
        } else {
            start
        }
    };
    let report = worker
        .relay(
            scope,
            &id("lse", 100)?,
            DeliveryLane::Event,
            2,
            clock,
            &publisher,
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        (
            report.claimed,
            report.stale,
            report.delivered,
            report.failed
        ),
        (2, 2, 0, 0)
    );
    // At the original time the competitor still owns both rows. Pick the
    // next pair and let only the first send consume the entire lease.
    let slow = Takeover {
        scope,
        competitor: None,
        deadline: publisher.deadline,
        expired: AtomicBool::new(false),
    };
    let strict = PgRelay::new(store.clone(), "backlog".into(), 1, 1, 1)?;
    let report = strict
        .relay(
            scope,
            &id("lse", 102)?,
            DeliveryLane::Event,
            2,
            || {
                if slow.expired.load(Ordering::SeqCst) {
                    slow.deadline
                } else {
                    start
                }
            },
            &slow,
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!((report.delivered, report.stale), (1, 1));
    let mut read = store.begin_read(scope).await?;
    let states: (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE claim_token=$1 AND status='in_flight' AND attempts=2),
                count(*) FILTER (WHERE status='pending' AND attempts=1 AND consecutive_failures=0)
         FROM billium_outbox_delivery WHERE destination_ref='backlog'",
    )
    .bind(id("lse", 101)?.as_str())
    .fetch_one(read.conn())
    .await?;
    read.commit().await?;
    assert_eq!(states, (2, 1));
    let retry = strict
        .dispatch(
            scope,
            id("lse", 103)?.as_str(),
            DeliveryCommand::Claim {
                lane: DeliveryLane::Event,
                now: slow.deadline,
                limit: 1,
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert!(matches!(retry, DeliveryResult::Claimed(rows) if rows.len()==1 && rows[0].attempt==2));
    Ok(())
}
