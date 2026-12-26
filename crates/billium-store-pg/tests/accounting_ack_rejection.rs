//! PG19 regression tests for stale ACK rejection before watermark mutation,
//! pre-commit backend termination vs post-commit crash recovery, atomic outcome
//! inspection (`ReadAckOutcome`), J27/J28 races, and generation rollback.
use billium_core::{DecimalId, ProblemCode};
use billium_finbridge::AckFacts;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{
    AckAdmissionAction, AckAdmissionState, AckOutcome, PgStore, ReadAckOutcome, TenantScope,
};
use billium_testkit::TestPg19;
use sqlx::{Connection, PgConnection};

#[path = "support/accounting_ack.rs"]
mod helpers;
mod support;
use helpers::{Result, admitted_ack, reach_active_generation, seed_fact, transition, wait_blocked};

async fn legacy_ack(
    store: &PgStore,
    scope: &TenantScope,
    subscriber: &str,
    through: i64,
) -> std::result::Result<i64, ProblemCode> {
    store
        .dispatch(
            scope,
            &through.to_string(),
            AckFacts {
                subscriber: subscriber.into(),
                through: DecimalId::new(through).map_err(|_| ProblemCode::ValidationInvalid)?,
            },
        )
        .await
        .map(|d| d.get())
        .map_err(|p| p.code())
}

async fn read_outcome(
    store: &PgStore,
    scope: &TenantScope,
    subscriber: &str,
    attempt_ref: &str,
) -> Result<AckOutcome> {
    Ok(store
        .execute(
            scope,
            ReadAckOutcome {
                subscriber: subscriber.into(),
                attempt_ref: attempt_ref.into(),
            },
        )
        .await
        .map_err(|p| p.title)?)
}

async fn count_receipts(store: &PgStore, scope: &TenantScope, subscriber: &str) -> Result<i64> {
    let mut tx = store.begin_read(scope).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM billium_accounting_ack_receipt WHERE subscriber = $1",
    )
    .bind(subscriber)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(count)
}

async fn verify_pre_commit_abort_and_post_commit_crash(
    pg: &TestPg19,
    store_a: &PgStore,
    store_b: &PgStore,
    scope: &TenantScope,
) -> Result {
    let mut admin = PgConnection::connect(&pg.admin_url()).await?;
    // Pre-commit crash on real AdmittedAckFacts::dispatch:
    // hold admission row lock on store_a, run dispatch(42) on store_b, wait until blocked,
    // then hard-terminate store_b's backend before commit.
    let mut blocker = store_a.begin_write(scope).await?;
    let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(blocker.conn())
        .await?;
    sqlx::query(
        "SELECT state FROM billium_accounting_ack_admission WHERE subscriber = 'books' FOR UPDATE",
    )
    .fetch_one(blocker.conn())
    .await?;

    let mut probe = store_b.begin_read(scope).await?;
    let ack_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(probe.conn())
        .await?;
    probe.commit().await?;

    let ack_fut = admitted_ack(store_b, scope, "books", "a42-pre-crash", "new", 8, 42);
    let kill_waiter = async {
        wait_blocked(&mut admin, blocker_pid, ack_pid).await?;
        let killed: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
            .bind(ack_pid)
            .fetch_one(&mut admin)
            .await?;
        assert!(killed, "expected backend termination before commit");
        blocker.rollback().await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (ack_res, kill_res) = tokio::join!(ack_fut, kill_waiter);
    kill_res?;
    assert_eq!(ack_res, Err(ProblemCode::LookupUnavailable));

    // Neither watermark nor receipt changed after pre-commit termination.
    let after_abort = read_outcome(store_a, scope, "books", "a42-pre-crash").await?;
    assert_eq!(after_abort.receipt, None);
    assert_eq!(after_abort.current_through_seq, Some(41));

    // Retry with the same attempt_ref now commits cleanly.
    let ack42 = admitted_ack(store_a, scope, "books", "a42-pre-crash", "new", 8, 42).await?;
    assert_eq!(
        (
            ack42.requested_seq,
            ack42.accepted_seq,
            ack42.owner_ref.as_str(),
            ack42.generation
        ),
        (42, 42, "new", 8)
    );

    // Post-commit crash: commit 43, immediately crash & restart PG19 (lost response).
    let ack43 = admitted_ack(store_a, scope, "books", "a43-post-crash", "new", 8, 43).await?;
    pg.restart()?;

    let recovered = read_outcome(store_a, scope, "books", "a43-post-crash").await?;
    assert_eq!(recovered.receipt, Some(ack43.clone()));
    assert_eq!(recovered.current_through_seq, Some(43));

    // Replaying the committed attempt returns the exact same receipt without a duplicate row.
    let before_replay = count_receipts(store_a, scope, "books").await?;
    assert_eq!(
        admitted_ack(store_a, scope, "books", "a43-post-crash", "new", 8, 43).await,
        Ok(ack43)
    );
    assert_eq!(
        count_receipts(store_a, scope, "books").await?,
        before_replay
    );
    assert_eq!(
        admitted_ack(store_a, scope, "books", "a43-post-crash", "new", 8, 42).await,
        Err(ProblemCode::IdempotencyConflict)
    );
    Ok(())
}

async fn verify_j28_both_lock_orders(
    pg: &TestPg19,
    store_a: &PgStore,
    store_b: &PgStore,
    scope: &TenantScope,
) -> Result {
    let mut admin = PgConnection::connect(&pg.admin_url()).await?;
    // Order 1: ACK 41 commits before freeze -> A=41 while C=40, receipt found by attempt_ref.
    reach_active_generation(store_a, scope, "j28-ack-first", "old", 7).await?;
    admitted_ack(store_a, scope, "j28-ack-first", "j28-a40", "old", 7, 40).await?;
    let ack41 = admitted_ack(store_a, scope, "j28-ack-first", "j28-a41", "old", 7, 41).await?;
    let frozen1 = transition(
        store_b,
        scope,
        "j28-ack-first",
        "j28-freeze-1",
        AckAdmissionAction::Freeze,
        7,
        None,
    )
    .await?;
    assert_eq!(frozen1.resulting_state, AckAdmissionState::Frozen);
    let out1 = read_outcome(store_a, scope, "j28-ack-first", "j28-a41").await?;
    assert_eq!(out1.receipt, Some(ack41));
    assert_eq!(out1.current_through_seq, Some(41));
    assert_eq!(
        out1.admission.as_ref().map(|a| (a.state, a.generation)),
        Some((AckAdmissionState::Frozen, 7))
    );

    // Order 2: freeze holds admission lock ahead of real AdmittedAckFacts(41) -> A=40, AuthDenied.
    reach_active_generation(store_a, scope, "j28-freeze-first", "old", 7).await?;
    admitted_ack(store_a, scope, "j28-freeze-first", "j28-b40", "old", 7, 40).await?;
    let mut freeze_tx = store_a.begin_write(scope).await?;
    let freeze_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(freeze_tx.conn())
        .await?;
    sqlx::query(
        "UPDATE billium_accounting_ack_admission
         SET state = 'frozen', owner_ref = NULL, previous_owner_ref = 'old',
             last_operation_ref = 'j28-freeze-2'
         WHERE subscriber = 'j28-freeze-first'",
    )
    .execute(freeze_tx.conn())
    .await?;
    let mut probe = store_b.begin_read(scope).await?;
    let ack_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(probe.conn())
        .await?;
    probe.commit().await?;
    let ack_fut = admitted_ack(store_b, scope, "j28-freeze-first", "j28-b41", "old", 7, 41);
    let release_freeze = async {
        wait_blocked(&mut admin, freeze_pid, ack_pid).await?;
        freeze_tx.commit().await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (ack_res, rel_res) = tokio::join!(ack_fut, release_freeze);
    rel_res?;
    assert_eq!(ack_res, Err(ProblemCode::AuthDenied));
    let out2 = read_outcome(store_a, scope, "j28-freeze-first", "j28-b41").await?;
    assert_eq!(out2.receipt, None);
    assert_eq!(out2.current_through_seq, Some(40));
    assert_eq!(
        out2.admission.as_ref().map(|a| (a.state, a.generation)),
        Some((AckAdmissionState::Frozen, 7))
    );
    Ok(())
}

#[tokio::test]
async fn rejects_stale_ack_before_mutation_and_recovers_crash_outcomes() -> Result {
    let pg = TestPg19::shared()?;
    let fixture = support::Fixture::install(pg).await?;
    let (_, store_a) = fixture.connect().await?;
    let (_, store_b) = fixture.connect().await?;

    let scope = TenantScope::new(support::TENANT, "inst", "seller-a", "test")?;
    let other_scope = TenantScope::new(support::TENANT, "inst", "seller-b", "test")?;
    for c in [40, 41, 42, 43, 44] {
        seed_fact(&store_a, &scope, c, "x").await?;
    }

    // Empty subscriber outcome and legacy pre-admission preservation.
    let empty = read_outcome(&store_a, &scope, "unregistered", "a1").await?;
    assert_eq!(
        (empty.receipt, empty.current_through_seq, empty.admission),
        (None, None, None)
    );
    assert_eq!(
        legacy_ack(&store_a, &scope, "legacy-books", 40).await,
        Ok(40)
    );

    // Gen 7 ("old") commits ACK 41, then handover freezes gen 7 and assigns gen 8 ("new").
    reach_active_generation(&store_a, &scope, "books", "old", 7).await?;
    let ack41 = admitted_ack(&store_a, &scope, "books", "a41", "old", 7, 41).await?;
    assert_eq!(
        (ack41.requested_seq, ack41.accepted_seq, ack41.generation),
        (41, 41, 7)
    );

    transition(
        &store_a,
        &scope,
        "books",
        "freeze-7",
        AckAdmissionAction::Freeze,
        7,
        None,
    )
    .await?;
    transition(
        &store_a,
        &scope,
        "books",
        "assign-8",
        AckAdmissionAction::Assign,
        7,
        Some("new"),
    )
    .await?;

    // J27 after restart: old owner cannot replay accepted 41 or advance to existing 42.
    pg.restart()?;
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "a41", "old", 7, 41).await,
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "old-42", "old", 7, 42).await,
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "stranger-42", "stranger", 8, 42).await,
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        legacy_ack(&store_a, &scope, "books", 41).await,
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        legacy_ack(&store_a, &scope, "books", 42).await,
        Err(ProblemCode::AuthDenied)
    );
    // Boundary validation: generation=0 and non-existent cursor rejected without mutation.
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "zero-gen", "new", 0, 42).await,
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "missing-cursor", "new", 8, 999).await,
        Err(ProblemCode::ValidationInvalid)
    );
    let after_reject = read_outcome(&store_a, &scope, "books", "old-42").await?;
    assert_eq!(after_reject.receipt, None);
    assert_eq!(after_reject.current_through_seq, Some(41));

    // Pre-commit crash/abort and post-commit crash recovery on real AdmittedAckFacts::dispatch.
    verify_pre_commit_abort_and_post_commit_crash(pg, &store_a, &store_b, &scope).await?;

    // Outcome read for X02d: reading a41 at A=43 returns exact outcome 41 separately from A=43.
    let hist = read_outcome(&store_a, &scope, "books", "a41").await?;
    assert_eq!(hist.receipt, Some(ack41.clone()));
    assert_eq!(hist.current_through_seq, Some(43));
    let missing = read_outcome(&store_a, &scope, "books", "never-sent").await?;
    assert_eq!(missing.receipt, None);
    assert_eq!(missing.current_through_seq, Some(43));

    // Cross-seller FORCE RLS isolation on ReadAckOutcome.
    let cross = read_outcome(&store_a, &other_scope, "books", "a41").await?;
    assert_eq!(
        (cross.receipt, cross.current_through_seq, cross.admission),
        (None, None, None)
    );

    // J28 both lock orders.
    verify_j28_both_lock_orders(pg, &store_a, &store_b, &scope).await?;

    // Rollback check: freeze gen 8 at A=43, preserve history, return to old at gen 9 -> commit 44.
    transition(
        &store_a,
        &scope,
        "books",
        "freeze-8",
        AckAdmissionAction::Freeze,
        8,
        None,
    )
    .await?;
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "frozen-44", "new", 8, 44).await,
        Err(ProblemCode::AuthDenied)
    );
    transition(
        &store_a,
        &scope,
        "books",
        "assign-9",
        AckAdmissionAction::Assign,
        8,
        Some("old"),
    )
    .await?;
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "g7-44", "old", 7, 44).await,
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        admitted_ack(&store_a, &scope, "books", "g8-44", "new", 8, 44).await,
        Err(ProblemCode::AuthDenied)
    );
    let ack44 = admitted_ack(&store_a, &scope, "books", "g9-44", "old", 9, 44).await?;
    assert_eq!(
        (ack44.requested_seq, ack44.accepted_seq, ack44.generation),
        (44, 44, 9)
    );
    let final_hist = read_outcome(&store_a, &scope, "books", "a41").await?;
    assert_eq!(final_hist.receipt, Some(ack41));
    assert_eq!(final_hist.current_through_seq, Some(44));
    Ok(())
}
