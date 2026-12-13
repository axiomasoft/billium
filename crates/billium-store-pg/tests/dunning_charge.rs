//! Persisted collection authority, decline recovery, signals and generation fencing.
use billium_collection::*;
use billium_core::{DecimalId, Money, PrefixedUlid, ProblemCode};
use billium_execution::{
    DispatchPayment, PaymentAction, PaymentAttempt, PaymentDriver, ProviderOperation,
    ProviderOutcome, RegisterMerchant, Reservation,
};
use billium_ledger::{DuePolicy, RecordObligation, prepare_command};
use billium_ports::{CommandBus, PortFuture, SemanticQuery};
use billium_store_pg::{
    FinancialContext, PgCollection, PgDunning, PgExecution, PgFinancialRunner, ReceivableHandler,
};
use billium_testkit::TestPg19;
use std::{error::Error, sync::Arc};
#[path = "support/active_session.rs"]
mod active_session;
#[path = "support/execution.rs"]
mod execution_fixture;
#[path = "support/receivables.rs"]
mod fixture;
#[path = "support/foreign_scopes.rs"]
mod isolation;
mod support;
use execution_fixture::{QualifiedHost, command};
use fixture::{accepted, context, id};

struct Host;
impl CollectionConsentGuard<FinancialContext> for Host {
    fn current_authority<'a>(
        &'a self,
        _: &'a FinancialContext,
        key: &'a ConsentKey,
    ) -> PortFuture<'a, HostConsentAuthority> {
        Box::pin(async move {
            Ok(HostConsentAuthority {
                key: key.clone(),
                fence: ConsentFence {
                    source_revision: 1,
                    cancellation_generation: 0,
                },
                active: true,
            })
        })
    }
}
impl CollectionNotificationPort<FinancialContext> for Host {
    fn deliver<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a CollectionNotification,
    ) -> PortFuture<'a, ()> {
        Box::pin(async { Err(ProblemCode::CapabilityUnsupported.into()) })
    }
}
impl PaymentDriver<FinancialContext> for Host {
    fn perform<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        Box::pin(async { Ok(ProviderOutcome::Declined) })
    }
    fn find<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        Box::pin(async { Ok(ProviderOutcome::Declined) })
    }
}

#[tokio::test]
async fn due_charge_survives_restart_and_owner_retirement_fences_egress()
-> Result<(), Box<dyn Error>> {
    let pg = TestPg19::shared()?;
    let (database, store, scope, operator, _, intent, lease) =
        execution_fixture::installation(pg).await?;
    let mut setup = store.begin_write(&scope).await?;
    sqlx::query("INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation) VALUES ('mod_01J00000000000000000000003',$1,'inst','collection','accepting',1,1,1)").bind(support::TENANT).execute(setup.conn()).await?;
    let due: String = sqlx::query_scalar("SELECT to_char((clock_timestamp()-interval '10 seconds') AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')").fetch_one(setup.conn()).await?;
    setup.commit().await?;
    let host = Arc::new(Host);
    let dunning = PgDunning::new(store.clone(), host.clone()).with_collection_guard(host.clone());
    let collection = PgCollection::new(store.clone(), host.clone());
    let execution = PgExecution::new(store.clone(), Some(Arc::new(QualifiedHost(lease.clone()))))
        .with_collection_guard(host.clone())
        .with_driver(host.clone());
    accepted(
        &execution
            .dispatch(
                &operator,
                "merchant",
                command(
                    1,
                    RegisterMerchant {
                        previous_revision_ref: None,
                        merchant: lease.merchant.clone(),
                        capacity: Money::new(1000, intent.money.currency),
                    },
                ),
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    let financial = context(&scope)?;
    let at = command(1, ()).at;
    let digest = format!("sha256:{}", "a".repeat(64));
    let obligation = RecordObligation {
        billing_account_ref: "account-a".into(),
        obligation_ref: "debt".into(),
        basis_ref: "basis".into(),
        customer_ref: "customer".into(),
        component_ref: "component".into(),
        money: intent.money,
        terms_digest: digest.clone(),
        price_version_ref: None,
        tax_snapshot_ref: None,
        due_policy: Some(DuePolicy {
            due_policy_version: "v1".into(),
            source_policy_ref: "terms".into(),
            source_policy_snapshot_digest: digest.clone(),
            due_at: Some(due.parse()?),
            collection_eligible_at: Some(due.parse()?),
        }),
    };
    accepted(
        &PgFinancialRunner::new(
            store.clone(),
            ReceivableHandler::<RecordObligation>::new(at),
        )
        .dispatch(&financial, "debt", prepare_command(id(2)?, &obligation)?)
        .await
        .map_err(|p| p.title)?,
    )?;
    let key = ConsentKey {
        consent_ref: "mandate".into(),
        billing_account_ref: "account-a".into(),
        consent_version: DecimalId::new(1)?,
    };
    let binding = ConsentBinding {
        key: key.clone(),
        customer_ref: "customer".into(),
        payment_method_ref: "saved-method".into(),
        merchant_account_ref: lease.merchant.account_ref.clone(),
        merchant_revision_ref: lease.merchant.revision_ref.clone(),
        evidence_ref: "mandate-proof".into(),
        evidence_digest: digest,
        fence: ConsentFence {
            source_revision: 1,
            cancellation_generation: 0,
        },
        supersedes_consent_version: None,
        allowed_purposes: vec![ConsentPurpose::DunningRetry],
        allowed_currencies: vec![intent.money.currency],
        per_charge_cap: None,
        per_period_cap: None,
        valid_from: "2000-01-01T00:00:00Z".parse()?,
        valid_until: None,
    };
    accepted(
        &collection
            .dispatch(
                &operator,
                "binding",
                command(3, CollectionAction::Bind(Box::new(binding))),
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    let owner = RecurringOwner {
        agreement_ref: "agreement".into(),
        component_ref: "component".into(),
        owner_ref: "scheduler".into(),
        revision: DecimalId::new(1)?,
        generation: DecimalId::new(1)?,
        mode: RecurringOwnerMode::BilliumScheduler,
        active: true,
    };
    let manage = async |seq, key: &str, action| {
        dunning
            .dispatch(&operator, key, command(seq, action))
            .await
            .map_err(|p| p.title)
    };
    accepted(&manage(4, "owner", DunningAction::RegisterOwner(owner.clone())).await?)?;
    let charge = DunningChargePolicy {
        jitter_max_seconds: 0,
        max_business_declines: 3,
        retryable_declines: vec![DeclineCategory::InsufficientFunds],
        backoff_multiplier_bps: 20_000,
        max_backoff_seconds: 60,
    };
    let policy = DunningPolicy {
        policy_ref: "retry".into(),
        version: DecimalId::new(1)?,
        minimum_outstanding: Money::new(1, intent.money.currency),
        recovery_horizon_seconds: 3600,
        steps: vec![
            DunningPolicyStep::Charge {
                delay_seconds: 0,
                charge: charge.clone(),
            },
            DunningPolicyStep::Charge {
                delay_seconds: 0,
                charge,
            },
        ],
        grace_signal_after_seconds: Some(0),
        read_only_signal_after_seconds: Some(0),
    };
    accepted(&manage(5, "policy", DunningAction::RegisterPolicy(policy)).await?)?;
    accepted(
        &manage(
            6,
            "case",
            DunningAction::OpenCase(OpenDunningCase {
                obligation_ref: "debt".into(),
                policy_version_ref: PrefixedUlid::from_parts("dpl", 0, 0, 5)?,
                collection: Some(DunningCollection {
                    key,
                    owner: owner.clone(),
                }),
            }),
        )
        .await?,
    )?;
    let case_ref = PrefixedUlid::from_parts("dnc", 0, 0, 6)?;
    let authorize = |revision| {
        DunningAction::AuthorizeCharge(AuthorizeDunningCharge {
            case_ref: case_ref.clone(),
            expected_revision: DecimalId::new(revision).unwrap(),
        })
    };
    let rival = PgDunning::new(database.connect().await?.1, host.clone())
        .with_collection_guard(host.clone());
    let (_, guard_store) = database.connect().await?;
    let (_, probe_store) = database.connect().await?;
    let mut guard_holder = guard_store.begin_write(&scope).await?;
    sqlx::query(
        "SELECT id FROM billium_collection_consent_guard WHERE consent_ref='mandate' FOR UPDATE",
    )
    .fetch_one(guard_holder.conn())
    .await?;
    let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(guard_holder.conn())
        .await?;
    let probe = async {
        let mut probe = probe_store.begin_write(&scope).await?;
        loop {
            sqlx::query("SELECT pg_stat_clear_snapshot()")
                .execute(probe.conn())
                .await?;
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))",
            )
            .bind(holder_pid)
            .fetch_one(probe.conn())
            .await?;
            if waiting {
                break;
            }
            tokio::task::yield_now().await;
        }
        sqlx::query(
            "SELECT id FROM billium_obligation WHERE obligation_ref='debt' FOR UPDATE NOWAIT",
        )
        .fetch_one(probe.conn())
        .await?;
        probe.commit().await?;
        guard_holder.commit().await?;
        Ok::<(), Box<dyn Error>>(())
    };
    let (left, right, order) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            manage(7, "authorize", authorize(1)),
            rival.dispatch(&operator, "competing", command(8, authorize(1))),
            probe
        )
    })
    .await?;
    order?;
    let receipts = [left.map_err(|p| p.to_string()), right.map_err(|p| p.title)];
    let authorized: CollectionAuthorization = receipts
        .iter()
        .find_map(|r| r.as_ref().ok().and_then(|r| accepted(r).ok()))
        .ok_or("no authorized charge")?
        .decode()?;
    assert_eq!(
        receipts
            .iter()
            .filter(|r| r.as_ref().ok().is_some_and(|r| accepted(r).is_ok()))
            .count(),
        1
    );
    assert_eq!(authorized.intent.money, intent.money);
    pg.restart()?;
    let restarted = PgDunning::new(database.connect().await?.1, host.clone())
        .with_collection_guard(host.clone());
    let view = restarted
        .execute(
            &operator,
            ReadDunningCase {
                case_ref: case_ref.clone(),
                step_no: None,
            },
        )
        .await
        .map_err(|p| p.title)?
        .ok_or("missing case")?;
    assert_eq!(
        view.charge.ok_or("missing persisted authorization")?.id,
        authorized.id
    );
    for foreign in isolation::foreign_scopes(&scope)? {
        let context =
            billium_store_pg::ExecutionContext::new(context(&foreign)?, "checkout", true)?;
        assert!(
            restarted
                .execute(
                    &context,
                    ReadDunningCase {
                        case_ref: case_ref.clone(),
                        step_no: None
                    }
                )
                .await
                .map_err(|p| p.title)?
                .is_none()
        );
    }
    let reconcile = |revision| {
        DunningAction::ReconcileCharge(ReconcileDunningCharge {
            case_ref: case_ref.clone(),
            expected_revision: DecimalId::new(revision).unwrap(),
            decline_category: Some(DeclineCategory::InsufficientFunds),
        })
    };
    let unknown = dunning
        .dispatch(&operator, "unknown", command(9, reconcile(2)))
        .await;
    assert_eq!(
        unknown
            .map_err(|problem| problem.code())
            .and_then(|receipt| accepted(&receipt).map(|_| ())),
        Err(ProblemCode::RecoveryRequired)
    );
    let root: Reservation = accepted(
        &execution
            .dispatch(&operator, "reserve", command(10, authorized.intent.clone()))
            .await
            .map_err(|p| p.title)?,
    )?
    .decode()?;
    let operation = ProviderOperation {
        reservation_ref: root.reservation_ref,
        operation_ref: authorized.intent.operation_ref,
        action: PaymentAction::Execute,
        money: intent.money,
    };
    accepted(
        &execution
            .dispatch(
                &operator,
                "decline",
                DispatchPayment {
                    command: command(11, operation),
                    outcome_id: id(12)?,
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;
    let outcome: serde_json::Value =
        accepted(&manage(13, "reconcile", reconcile(2)).await?)?.decode()?;
    assert_eq!(outcome["case"]["stepNo"], 2);
    assert_eq!(outcome["case"]["businessDeclines"], 1);
    assert_eq!(outcome["signalKind"], "renewal_failed");
    let mut now = store.begin_read(&scope).await?;
    let as_of: String = sqlx::query_scalar(
        "SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .fetch_one(now.conn())
    .await?;
    now.commit().await?;
    for (seq, key, expected) in [(14, "signals", 2), (15, "repeat-signals", 0)] {
        let evaluated: serde_json::Value = accepted(
            &manage(
                seq,
                key,
                DunningAction::EvaluateSignals(EvaluateDunningSignals {
                    case_ref: case_ref.clone(),
                    as_of: as_of.parse()?,
                }),
            )
            .await?,
        )?
        .decode()?;
        assert_eq!(
            evaluated["signalKinds"]
                .as_array()
                .ok_or("missing signals")?
                .len(),
            expected
        );
        assert_eq!(evaluated["hostResourceMutationPermitted"], false);
    }
    let second: CollectionAuthorization =
        accepted(&manage(16, "second", authorize(3)).await?)?.decode()?;
    accepted(
        &manage(
            17,
            "retire",
            DunningAction::RegisterOwner(RecurringOwner {
                revision: DecimalId::new(2)?,
                active: false,
                ..owner
            }),
        )
        .await?,
    )?;
    let blocked = execution
        .dispatch(&operator, "stale-owner", command(18, second.intent))
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        accepted(&blocked).err(),
        Some(ProblemCode::OperationFinancialHold)
    );
    let mut tx = store.begin_read(&scope).await?;
    let charges: i64 = sqlx::query_scalar("SELECT count(*) FROM billium_collection_charge")
        .fetch_one(tx.conn())
        .await?;
    let signals:i64 = sqlx::query_scalar("SELECT count(*) FROM billium_outbox_event WHERE type='collection.host_signals.evaluated.v1'").fetch_one(tx.conn()).await?;
    tx.commit().await?;
    assert_eq!((charges, signals), (2, 1));
    Ok(())
}
