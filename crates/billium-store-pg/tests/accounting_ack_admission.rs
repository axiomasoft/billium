//! PG19 tests for ACK admission state, expected-version transitions, J27/J28 races,
//! abort-before-commit vs post-commit crash recovery, and legacy compatible reading.
use billium_core::{DecimalId, ProblemCode};
use billium_finbridge::AckFacts;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{
    AckAdmissionAction, AckAdmissionState, PgStore, ReadAckAttempt, ReadAckState,
    ReadAckTransition, TenantScope,
};
use billium_testkit::TestPg19;
use sqlx::{Connection, PgConnection};

#[path = "support/accounting_ack.rs"]
mod helpers;
mod support;
use helpers::{
    Result, admitted_ack, reach_active_generation, seed_fact, transition,
    upgrade_from_47_preserves_legacy_ack, wait_blocked,
};

async fn legacy_ack(
    store: &PgStore,
    scope: &TenantScope,
    through: i64,
) -> std::result::Result<i64, ProblemCode> {
    store
        .dispatch(
            scope,
            &through.to_string(),
            AckFacts {
                subscriber: "books".into(),
                through: DecimalId::new(through).map_err(|_| ProblemCode::ValidationInvalid)?,
            },
        )
        .await
        .map(|d| d.get())
        .map_err(|p| p.code())
}

async fn read_state(
    store: &PgStore,
    scope: &TenantScope,
    subscriber: &str,
) -> Result<Option<billium_store_pg::AckState>> {
    Ok(store
        .execute(
            scope,
            ReadAckState {
                subscriber: subscriber.into(),
            },
        )
        .await
        .map_err(|p| p.title)?)
}

async fn read_attempt(
    store: &PgStore,
    scope: &TenantScope,
    subscriber: &str,
    attempt_ref: &str,
) -> Result<Option<billium_store_pg::AckReceipt>> {
    Ok(store
        .execute(
            scope,
            ReadAckAttempt {
                subscriber: subscriber.into(),
                attempt_ref: attempt_ref.into(),
            },
        )
        .await
        .map_err(|p| p.title)?)
}

async fn verify_j28_races(
    pg: &TestPg19,
    store_a: &PgStore,
    store_b: &PgStore,
    scope: &TenantScope,
) -> Result {
    let mut admin = PgConnection::connect(&pg.admin_url()).await?;

    // Order 1: ACK 41 holds the admission lock ahead of freeze -> A=41, receipt survives.
    reach_active_generation(store_a, scope, "race-ack", "old", 7).await?;
    admitted_ack(store_a, scope, "race-ack", "r1-40", "old", 7, 40).await?;
    let mut ack_tx = store_a.begin_write(scope).await?;
    let ack_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(ack_tx.conn())
        .await?;
    sqlx::query(
        "SELECT state FROM billium_accounting_ack_admission WHERE subscriber='race-ack' FOR UPDATE",
    )
    .fetch_one(ack_tx.conn())
    .await?;
    sqlx::query("UPDATE billium_accounting_ack SET through_seq=41, owner_ref='old', generation=7 WHERE subscriber='race-ack'")
        .execute(ack_tx.conn())
        .await?;
    sqlx::query("INSERT INTO billium_accounting_ack_receipt (subscriber,attempt_ref,owner_ref,generation,requested_seq,accepted_seq) VALUES ('race-ack','r1-41','old',7,41,41)")
        .execute(ack_tx.conn())
        .await?;
    let mut probe = store_b.begin_read(scope).await?;
    let freeze_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(probe.conn())
        .await?;
    probe.commit().await?;
    let freeze_fut = transition(
        store_b,
        scope,
        "race-ack",
        "r1-freeze",
        AckAdmissionAction::Freeze,
        7,
        None,
    );
    let release_ack = async {
        wait_blocked(&mut admin, ack_pid, freeze_pid).await?;
        ack_tx.commit().await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (freeze_res, release_res) = tokio::join!(freeze_fut, release_ack);
    release_res?;
    assert_eq!(freeze_res?.resulting_state, AckAdmissionState::Frozen);
    let r1 = read_state(store_a, scope, "race-ack")
        .await?
        .ok_or("missing race-ack state")?;
    assert_eq!(r1.through_seq, Some(41));
    assert!(
        read_attempt(store_a, scope, "race-ack", "r1-41")
            .await?
            .is_some()
    );

    // Order 2: freeze holds the admission lock ahead of ACK 41 -> A=40, ACK denied, no receipt.
    reach_active_generation(store_a, scope, "race-freeze", "old", 7).await?;
    admitted_ack(store_a, scope, "race-freeze", "r2-40", "old", 7, 40).await?;
    let mut freeze_tx = store_a.begin_write(scope).await?;
    let freeze2_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(freeze_tx.conn())
        .await?;
    sqlx::query("UPDATE billium_accounting_ack_admission SET state='frozen',owner_ref=NULL,previous_owner_ref='old',last_operation_ref='r2-freeze' WHERE subscriber='race-freeze'")
        .execute(freeze_tx.conn())
        .await?;
    let mut probe2 = store_b.begin_read(scope).await?;
    let ack2_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(probe2.conn())
        .await?;
    probe2.commit().await?;
    let ack2_fut = admitted_ack(store_b, scope, "race-freeze", "r2-41", "old", 7, 41);
    let release_freeze = async {
        wait_blocked(&mut admin, freeze2_pid, ack2_pid).await?;
        freeze_tx.commit().await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (ack2_res, release2_res) = tokio::join!(ack2_fut, release_freeze);
    release2_res?;
    assert_eq!(ack2_res, Err(ProblemCode::AuthDenied));
    let r2 = read_state(store_a, scope, "race-freeze")
        .await?
        .ok_or("missing race-freeze state")?;
    assert_eq!(r2.through_seq, Some(40));
    assert_eq!(
        read_attempt(store_a, scope, "race-freeze", "r2-41").await?,
        None
    );
    Ok(())
}

#[tokio::test]
async fn admission_races_j27_j28_and_crash_recovery() -> Result {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    upgrade_from_47_preserves_legacy_ack(pg, support::TENANT).await?;

    let (_, store_a) = fixture.connect().await?;
    let (_, store_b) = fixture.connect().await?;
    let scope = TenantScope::new(support::TENANT, "inst", "seller-a", "test")?;
    let other_scope = TenantScope::new(support::TENANT, "inst", "seller-b", "test")?;
    for c in [40, 41, 42] {
        seed_fact(&store_a, &scope, c, "s").await?;
    }

    // Closed before OpenClosed: admitted ACK denied, legacy ACK works pre-onboarding.
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "pre-open", "old", 1, 40).await,
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(legacy_ack(&store_a, &scope, 40).await, Ok(40));
    let pre = read_state(&store_a, &scope, "books")
        .await?
        .ok_or("expected legacy ack state")?;
    assert_eq!(
        (
            pre.through_seq,
            pre.owner_ref,
            pre.generation,
            pre.admission
        ),
        (Some(40), None, None, None)
    );

    // Reach active generation 7 ("old"), commit ACK 41, reject legacy/wrong owner/wrong gen.
    reach_active_generation(&store_a, &scope, "books", "old", 7).await?;
    assert_eq!(
        legacy_ack(&store_a, &scope, 41).await,
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "bad-owner", "stranger", 7, 41).await,
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "bad-gen", "old", 6, 41).await,
        Err(ProblemCode::AuthDenied)
    );
    let ack41 = admitted_ack(&store_a, &scope, "books", "a41", "old", 7, 41).await?;
    assert_eq!(
        (ack41.requested_seq, ack41.accepted_seq, ack41.generation),
        (41, 41, 7)
    );

    // Freeze at 7, then race two assignments from 7 -> exactly one version 8.
    let frozen = transition(
        &store_a,
        &scope,
        "books",
        "op-freeze-7",
        AckAdmissionAction::Freeze,
        7,
        None,
    )
    .await?;
    assert_eq!(
        (
            frozen.expected_generation,
            frozen.next_generation,
            frozen.resulting_state
        ),
        (7, 7, AckAdmissionState::Frozen)
    );
    assert_eq!(frozen.previous_owner_ref.as_deref(), Some("old"));
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "while-frozen", "old", 7, 42).await,
        Err(ProblemCode::AuthDenied)
    );
    let (res_a, res_b) = tokio::join!(
        transition(
            &store_a,
            &scope,
            "books",
            "op-assign-8a",
            AckAdmissionAction::Assign,
            7,
            Some("new-a")
        ),
        transition(
            &store_b,
            &scope,
            "books",
            "op-assign-8b",
            AckAdmissionAction::Assign,
            7,
            Some("new-b")
        ),
    );
    let (winner, loser_op, loser_owner, loser_err) = match (res_a, res_b) {
        (Ok(w), Err(e)) => (w, "op-assign-8b", "new-b", e),
        (Err(e), Ok(w)) => (w, "op-assign-8a", "new-a", e),
        other => return Err(format!("expected exactly one winner, got {other:?}").into()),
    };
    assert_eq!(loser_err, ProblemCode::IdempotencyConflict);
    assert_eq!((winner.expected_generation, winner.next_generation), (7, 8));
    let winner_owner = winner.owner_ref.clone().ok_or("missing winner owner")?;

    // Replay winner -> same record (no v9); conflict on changed payload or loser op.
    assert_eq!(
        transition(
            &store_a,
            &scope,
            "books",
            &winner.operation_ref,
            AckAdmissionAction::Assign,
            7,
            Some(&winner_owner)
        )
        .await,
        Ok(winner.clone())
    );
    assert_eq!(
        transition(
            &store_a,
            &scope,
            "books",
            &winner.operation_ref,
            AckAdmissionAction::Assign,
            7,
            Some("tampered")
        )
        .await,
        Err(ProblemCode::IdempotencyConflict)
    );
    assert_eq!(
        transition(
            &store_a,
            &scope,
            "books",
            loser_op,
            AckAdmissionAction::Assign,
            7,
            Some(loser_owner)
        )
        .await,
        Err(ProblemCode::IdempotencyConflict)
    );
    assert_eq!(
        store_a
            .execute(
                &scope,
                ReadAckTransition {
                    subscriber: "books".into(),
                    operation_ref: winner.operation_ref.clone()
                }
            )
            .await
            .map_err(|p| p.title)?,
        Some(winner.clone())
    );
    assert_eq!(
        store_a
            .execute(
                &scope,
                ReadAckTransition {
                    subscriber: "books".into(),
                    operation_ref: loser_op.into()
                }
            )
            .await
            .map_err(|p| p.title)?,
        None
    );

    // Abort-before-commit leaves watermark and receipts untouched.
    let mut aborted = store_a.begin_write(&scope).await?;
    sqlx::query(
        "SELECT state FROM billium_accounting_ack_admission WHERE subscriber='books' FOR UPDATE",
    )
    .fetch_one(aborted.conn())
    .await?;
    sqlx::query("UPDATE billium_accounting_ack SET through_seq=42, owner_ref=$1, generation=8 WHERE subscriber='books'")
        .bind(&winner_owner)
        .execute(aborted.conn())
        .await?;
    sqlx::query("INSERT INTO billium_accounting_ack_receipt (subscriber,attempt_ref,owner_ref,generation,requested_seq,accepted_seq) VALUES ('books','a42-aborted',$1,8,42,42)")
        .bind(&winner_owner)
        .execute(aborted.conn())
        .await?;
    aborted.rollback().await?;

    // J27 after restart: aborted write absent, stale generation rejected on both 41 and 42.
    pg.restart()?;
    assert_eq!(
        read_attempt(&store_a, &scope, "books", "a42-aborted").await?,
        None
    );
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "a41", "old", 7, 41).await,
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "old-42", "old", 7, 42).await,
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        legacy_ack(&store_a, &scope, 42).await,
        Err(ProblemCode::AuthDenied)
    );
    let j27 = read_state(&store_a, &scope, "books")
        .await?
        .ok_or("missing ack state")?;
    assert_eq!(
        (j27.through_seq, j27.owner_ref.as_deref(), j27.generation),
        (Some(41), Some("old"), Some(7))
    );
    assert_eq!(
        j27.admission.as_ref().map(|a| (a.state, a.generation)),
        Some((AckAdmissionState::Active, 8))
    );

    // Post-commit crash recovery: committed 42 and its receipt survive immediate restart.
    let ack42 = admitted_ack(&store_a, &scope, "books", "a42-ok", &winner_owner, 8, 42).await?;
    pg.restart()?;
    assert_eq!(
        read_attempt(&store_a, &scope, "books", "a42-ok").await?,
        Some(ack42.clone())
    );
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "a42-ok", &winner_owner, 8, 42).await,
        Ok(ack42)
    );
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "a42-ok", &winner_owner, 8, 41).await,
        Err(ProblemCode::IdempotencyConflict)
    );

    verify_j28_races(pg, &store_a, &store_b, &scope).await?;

    // Cross-seller FORCE RLS isolation and append-only enforcement.
    assert_eq!(read_state(&store_a, &other_scope, "books").await?, None);
    assert_eq!(
        read_attempt(&store_a, &other_scope, "books", "a41").await?,
        None
    );
    for sql in [
        "DELETE FROM billium_accounting_ack_receipt WHERE attempt_ref='a41'",
        "DELETE FROM billium_accounting_ack_transition WHERE subscriber='books'",
    ] {
        let mut tamper = store_a.begin_write(&scope).await?;
        assert!(sqlx::query(sql).execute(tamper.conn()).await.is_err());
        tamper.rollback().await?;
    }
    Ok(())
}
