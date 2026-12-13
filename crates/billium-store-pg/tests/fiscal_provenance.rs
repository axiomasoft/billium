#![cfg(test)]
//! Independent correction policies and external fiscal lifecycle evidence.

use billium_core::Money;
use billium_execution::*;
use billium_platform::JsonObject;
use billium_ports::{CommandBus, PortFuture};
use billium_store_pg::{FinancialContext, PgExecution, PgFiscal};
use execution_fixture::{QualifiedHost, command, installation};
use serde_json::json;
use std::{
    error::Error,
    sync::{Arc, Mutex},
};

#[path = "support/active_session.rs"]
mod active_session;
#[path = "support/execution.rs"]
mod execution_fixture;
#[path = "support/receivables.rs"]
mod fixture;
mod support;

#[derive(Default)]
struct Driver(Mutex<Vec<FiscalIntent>>);
impl PaymentDriver<FinancialContext> for Driver {
    fn perform<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        Box::pin(async { Ok(ProviderOutcome::Confirmed) })
    }
    fn find<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        namespace: &'a str,
        attempt: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        self.perform(ctx, namespace, attempt)
    }
}
impl FiscalDriver<FinancialContext> for Driver {
    fn supports(&self, _: &FiscalRoute, _: bool) -> bool {
        true
    }
    fn register_receipt<'a>(
        &'a self,
        _: &'a FinancialContext,
        intent: &'a FiscalIntent,
    ) -> PortFuture<'a, FiscalOutcome> {
        Box::pin(async move {
            self.0.lock().unwrap().push(intent.clone());
            Ok(FiscalOutcome::Registered {
                receipt_ref: format!("receipt:{}", intent.external_id),
            })
        })
    }
    fn find_receipt<'a>(
        &'a self,
        _: &'a FinancialContext,
        intent: &'a FiscalIntent,
    ) -> PortFuture<'a, FiscalOutcome> {
        Box::pin(async move {
            Ok(FiscalOutcome::Registered {
                receipt_ref: format!("receipt:{}", intent.external_id),
            })
        })
    }
    fn verify_callback<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        intent: &'a FiscalIntent,
        _: &'a str,
    ) -> PortFuture<'a, FiscalOutcome> {
        self.find_receipt(ctx, intent)
    }
}

#[tokio::test]
async fn stable_correction_basis_and_external_confirmations_are_immutable()
-> Result<(), Box<dyn Error>> {
    let pg = billium_testkit::TestPg19::shared()?;
    let (fixture, store, scope, operator, writer, mut intent, mut lease) = installation(pg).await?;
    let driver = Arc::new(Driver::default());
    let fiscal = PgFiscal::new(store.clone(), driver.clone());
    let binding = FiscalDriverBinding {
        driver_id: "fiscal-original".into(),
        contract_version: "1".into(),
    };
    let mut policy = FiscalPolicy {
        execution_profile: "remote-billium".into(),
        operation: FiscalOperation::Charge,
        version: 1,
        route: FiscalRoute::FiscalDriver(binding.clone()),
    };
    fixture::accepted(
        &fiscal
            .dispatch(
                &operator,
                "policy",
                command(1, FiscalCommand::Configure(policy.clone())),
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    let execution = PgExecution::new(store.clone(), Some(Arc::new(QualifiedHost(lease.clone()))))
        .with_driver(driver.clone());
    fixture::accepted(
        &execution
            .dispatch(
                &operator,
                "merchant",
                command(
                    2,
                    RegisterMerchant {
                        previous_revision_ref: None,
                        merchant: lease.merchant.clone(),
                        capacity: Money::new(200, intent.money.currency),
                    },
                ),
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    let receipt = execution
        .dispatch(&writer, "reserve", command(3, intent.clone()))
        .await
        .map_err(|problem| problem.title)?;
    let root: Reservation = fixture::accepted(&receipt)?.decode()?;
    fixture::accepted(
        &execution
            .dispatch(
                &writer,
                "charge",
                DispatchPayment {
                    command: command(
                        4,
                        ProviderOperation {
                            reservation_ref: root.reservation_ref,
                            operation_ref: intent.operation_ref.clone(),
                            action: PaymentAction::Execute,
                            money: intent.money,
                        },
                    ),
                    outcome_id: fixture::id(5)?,
                },
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    let attempt =
        billium_core::PrefixedUlid::parse(&fixture::id(4)?.as_str().replacen("cmd", "att", 1))?;
    let receipt = fiscal
        .dispatch(
            &writer,
            "prepare",
            command(6, FiscalCommand::Prepare(attempt.clone())),
        )
        .await
        .map_err(|problem| problem.title)?;
    let original: FiscalIntent = fixture::accepted(&receipt)?.decode()?;
    fixture::accepted(
        &fiscal
            .dispatch(
                &writer,
                "register",
                RunFiscal {
                    command: command(7, FiscalWork::Register(original.id.clone())),
                    outcome_id: fixture::id(8)?,
                },
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    policy.operation = FiscalOperation::Correction;
    policy.route = FiscalRoute::PspPassthrough(binding.clone());
    fixture::accepted(
        &fiscal
            .dispatch(
                &operator,
                "wrong-route-policy",
                command(9, FiscalCommand::Configure(policy.clone())),
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    let mut request = CorrectFiscal {
        parent_ref: original.id.clone(),
        revision: 0,
        correction_basis_ref: Some("basis-one".into()),
        money: Money::new(7, intent.money.currency),
        reason: "receipt-repair".into(),
        exposure_provenance: Some(JsonObject::encode(
            &json!({"evidenceRef":"operator-proof","reason":"exceptional-correction"}),
        )?),
    };
    let refused = fiscal
        .dispatch(
            &operator,
            "wrong-route",
            command(10, FiscalCommand::Correct(request.clone())),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), billium_core::ProblemCode::ValidationInvalid);
    policy.version = 2;
    policy.route = FiscalRoute::FiscalDriver(FiscalDriverBinding {
        driver_id: "new-driver-not-used".into(),
        contract_version: "2".into(),
    });
    fixture::accepted(
        &fiscal
            .dispatch(
                &operator,
                "correction-policy",
                command(11, FiscalCommand::Configure(policy.clone())),
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    let receipt = fiscal
        .dispatch(
            &operator,
            "correct",
            command(12, FiscalCommand::Correct(request.clone())),
        )
        .await
        .map_err(|problem| problem.title)?;
    let corrected: FiscalIntent = fixture::accepted(&receipt)?.decode()?;
    assert_eq!(corrected.correction_revision, 1);
    assert_eq!(corrected.correction_policy, Some(policy));
    assert_eq!(corrected.policy, original.policy);
    assert!(corrected.effect.exceptional);
    assert_eq!(
        corrected.effect.exposure_provenance,
        vec![request.exposure_provenance.clone().unwrap()]
    );
    drop(fiscal);
    let (_, restarted) = fixture.connect().await?;
    let fiscal = PgFiscal::new(restarted.clone(), driver.clone());
    let replay = fiscal
        .dispatch(
            &operator,
            "replay-after-restart",
            command(13, FiscalCommand::Correct(request.clone())),
        )
        .await
        .map_err(|problem| problem.title)?;
    assert_eq!(
        fixture::accepted(&replay)?.decode::<FiscalIntent>()?,
        corrected
    );
    request.money.minor = 8;
    let conflict = fiscal
        .dispatch(
            &operator,
            "basis-conflict",
            command(14, FiscalCommand::Correct(request.clone())),
        )
        .await
        .unwrap_err();
    assert_eq!(
        conflict.code(),
        billium_core::ProblemCode::IdempotencyConflict
    );
    request.correction_basis_ref = Some("basis-two".into());
    let second = fiscal
        .dispatch(
            &operator,
            "second-basis",
            command(15, FiscalCommand::Correct(request)),
        )
        .await
        .map_err(|problem| problem.title)?;
    assert_eq!(
        fixture::accepted(&second)?
            .decode::<FiscalIntent>()?
            .correction_revision,
        2
    );
    fixture::accepted(
        &fiscal
            .dispatch(
                &writer,
                "register-correction",
                RunFiscal {
                    command: command(16, FiscalWork::Register(corrected.id.clone())),
                    outcome_id: fixture::id(17)?,
                },
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    assert_eq!(driver.0.lock().unwrap().as_slice(), [original, corrected]);

    lease.merchant.revision_ref = "merchant-embedded".into();
    lease.merchant.route.executor_ref = "embedded-commerz".into();
    intent.merchant_revision_ref = lease.merchant.revision_ref.clone();
    intent.intent_ref = "intent-embedded".into();
    intent.operation_ref = "root-embedded".into();
    let execution = PgExecution::new(
        restarted.clone(),
        Some(Arc::new(QualifiedHost(lease.clone()))),
    )
    .with_driver(driver);
    fixture::accepted(
        &execution
            .dispatch(
                &operator,
                "rotate",
                command(
                    20,
                    RegisterMerchant {
                        previous_revision_ref: Some("merchant-a".into()),
                        merchant: lease.merchant,
                        capacity: Money::new(200, intent.money.currency),
                    },
                ),
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    let receipt = execution
        .dispatch(&writer, "embedded-reserve", command(21, intent.clone()))
        .await
        .map_err(|problem| problem.title)?;
    let root: Reservation = fixture::accepted(&receipt)?.decode()?;
    fixture::accepted(
        &execution
            .dispatch(
                &writer,
                "embedded-charge",
                DispatchPayment {
                    command: command(
                        22,
                        ProviderOperation {
                            reservation_ref: root.reservation_ref,
                            operation_ref: intent.operation_ref,
                            action: PaymentAction::Execute,
                            money: intent.money,
                        },
                    ),
                    outcome_id: fixture::id(23)?,
                },
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    fixture::accepted(
        &fiscal
            .dispatch(
                &operator,
                "external-policy",
                command(
                    24,
                    FiscalCommand::Configure(FiscalPolicy {
                        execution_profile: "embedded-commerz".into(),
                        operation: FiscalOperation::Charge,
                        version: 1,
                        route: FiscalRoute::ProjectionOnly,
                    }),
                ),
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    let mut projection = ProjectFiscal {
        status: ExternalFiscalStatus::Unknown,
        attempt_ref: billium_core::PrefixedUlid::parse(
            &fixture::id(22)?.as_str().replacen("cmd", "att", 1),
        )?,
        money: intent.money,
        receipt_ref: String::new(),
        evidence_ref: "external-proof-unknown".into(),
    };
    fixture::accepted(
        &fiscal
            .dispatch(
                &operator,
                "external-unknown",
                command(25, FiscalCommand::Project(projection.clone())),
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    projection.status = ExternalFiscalStatus::Registered;
    projection.receipt_ref = "external-receipt".into();
    projection.evidence_ref = "external-proof-registered".into();
    let registered = fiscal
        .dispatch(
            &operator,
            "external-registered",
            command(26, FiscalCommand::Project(projection.clone())),
        )
        .await
        .map_err(|problem| problem.title)?;
    fixture::accepted(&registered)?;
    let replay = fiscal
        .dispatch(
            &operator,
            "external-replay",
            command(27, FiscalCommand::Project(projection.clone())),
        )
        .await
        .map_err(|problem| problem.title)?;
    assert_eq!(fixture::accepted(&registered)?, fixture::accepted(&replay)?);
    projection.receipt_ref = "conflicting-receipt".into();
    let conflict = fiscal
        .dispatch(
            &operator,
            "external-conflict",
            command(28, FiscalCommand::Project(projection)),
        )
        .await
        .map_err(|problem| problem.title)?;
    assert!(matches!(
        conflict.result,
        billium_platform::ReceiptResult::Refused(_)
    ));
    let mut tx = restarted.begin_read(&scope).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM billium_fiscal_projection")
            .fetch_one(tx.conn())
            .await?,
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM billium_fiscal_intent")
            .fetch_one(tx.conn())
            .await?,
        3
    );
    tx.commit().await?;
    Ok(())
}
