#![cfg(test)]

#[path = "../../../billium-store-pg/tests/support/receivables.rs"]
mod fixture;
#[path = "provider.rs"]
mod provider;

use billium_core::{Money, ProblemCode};
use billium_execution::{
    DispatchPayment, ExecutionCommand, PaymentAction, PaymentIntent, ProviderOperation,
    ReduceCallback, RegisterMerchant, Reservation,
};
use billium_finbridge::ReadBalance;
use billium_platform::JsonObject;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{ExecutionContext, PgExecution, PgStore, TenantScope};
use serde_json::{Value, json};
use std::{error::Error, sync::Arc};

pub(super) struct Cycle {
    store: PgStore,
    scope: TenantScope,
    provider: Arc<provider::Provider>,
    active_driver: String,
    reservation: Reservation,
    capture_work: Option<(ReduceCallback, JsonObject)>,
    refund_work: Option<(ReduceCallback, JsonObject)>,
}

fn command<Input>(number: u64, input: Input) -> ExecutionCommand<Input> {
    ExecutionCommand {
        id: fixture::id(number).unwrap(),
        at: "2026-12-09T00:00:00Z".parse().unwrap(),
        input,
    }
}

fn context(scope: &TenantScope, config: &Value) -> Result<ExecutionContext, Box<dyn Error>> {
    let mut financial = fixture::context(scope)?;
    let session = financial.session.as_mut().unwrap();
    session.owner_session_ref = config["owner_session_ref"].as_str().unwrap().into();
    session.deployment_generation = config["deployment_generation"].as_i64().unwrap();
    session.attachment_generation = config["attachment_generation"].as_i64().unwrap();
    session.authority_epoch = config["authority_epoch"].as_i64().unwrap();
    session.epoch = config["epoch"].as_i64().unwrap();
    session.certificate = config["certificate"].as_str().unwrap().into();
    Ok(ExecutionContext::new(financial, "checkout", true)?)
}

impl Cycle {
    fn service(&self) -> PgExecution {
        PgExecution::new(self.store.clone(), Some(self.provider.clone()))
            .with_active_driver(self.active_driver.clone())
            .with_driver(self.provider.clone())
            .with_callback_verifier(self.provider.clone())
    }

    pub(super) async fn capture(
        store: &PgStore,
        scope: &TenantScope,
        config: &Value,
    ) -> Result<Self, Box<dyn Error>> {
        let mut setup = store.begin_write(scope).await?;
        sqlx::query("INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
            VALUES ('mod_01J00000000000000000000002',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'execution','accepting',1,1,1)")
            .execute(setup.conn()).await?;
        setup.commit().await?;
        let tax = JsonObject::encode(
            &json!({"taxabilityClass":"STANDARD_TAXABLE","priceIncludesVat":true}),
        )?;
        let store = store.clone().with_accounting_export(scope.clone(), tax)?;
        let provider = Arc::new(provider::Provider::new());
        let service = PgExecution::new(store.clone(), Some(provider.clone()))
            .with_driver(provider.clone())
            .with_callback_verifier(provider.clone());
        let ctx = context(scope, config)?;
        let money = Money::new(12_000, "RUB".parse()?);
        fixture::accepted(
            &service
                .dispatch(
                    &ctx,
                    "merchant-v1",
                    command(
                        1000,
                        RegisterMerchant {
                            previous_revision_ref: None,
                            merchant: provider::merchant("v1"),
                            capacity: money,
                        },
                    ),
                )
                .await
                .map_err(|problem| format!("register initial merchant: {}", problem.title))?,
        )?;
        let reservation = service
            .dispatch(
                &ctx,
                "reserve-cutover",
                command(
                    1001,
                    PaymentIntent {
                        source_context: "checkout".into(),
                        intent_ref: "cutover-intent".into(),
                        operation_ref: "payment-cutover".into(),
                        merchant_revision_ref: "v1".into(),
                        money,
                    },
                ),
            )
            .await
            .map_err(|problem| format!("reserve: {}", problem.title))?;
        let reservation: Reservation = fixture::accepted(&reservation)?.decode()?;
        let mut cycle = Self {
            store,
            scope: scope.clone(),
            provider,
            active_driver: "driver-v1".into(),
            reservation,
            capture_work: None,
            refund_work: None,
        };
        cycle.capture_work = Some(cycle.effect(config, false).await?);
        assert_eq!(cycle.balance(1).await?["unappliedCashMinor"], "12000");
        Ok(cycle)
    }

    fn operation(&self, refund: bool) -> ProviderOperation {
        ProviderOperation {
            reservation_ref: self.reservation.reservation_ref.clone(),
            operation_ref: if refund {
                "refund-cutover"
            } else {
                "payment-cutover"
            }
            .into(),
            action: if refund {
                PaymentAction::Refund
            } else {
                PaymentAction::Execute
            },
            money: Money::new(
                if refund { 3_000 } else { 12_000 },
                self.reservation.intent.money.currency,
            ),
        }
    }

    async fn effect(
        &self,
        config: &Value,
        refund: bool,
    ) -> Result<(ReduceCallback, JsonObject), Box<dyn Error>> {
        let service = self.service();
        let ctx = context(&self.scope, config)?;
        let number = if refund { 1020 } else { 1010 };
        let key = if refund {
            "refund-cutover"
        } else {
            "payment-cutover"
        };
        let dispatched = service
            .dispatch(
                &ctx,
                key,
                DispatchPayment {
                    command: command(number, self.operation(refund)),
                    outcome_id: fixture::id(number + 1)?,
                },
            )
            .await
            .map_err(|problem| format!("dispatch {key}: {}", problem.title))?;
        assert_eq!(
            fixture::accepted(&dispatched)?.decode::<Value>()?["outcome"],
            "confirmed"
        );
        let custody = service
            .dispatch(
                &ctx,
                key,
                command(number + 2, self.provider.evidence(refund)?),
            )
            .await
            .map_err(|problem| format!("custody {key}: {}", problem.title))?;
        let work: ReduceCallback = fixture::accepted(&custody)?.decode()?;
        let reduced = service
            .dispatch(&ctx, key, command(number + 3, work.clone()))
            .await
            .map_err(|problem| format!("reduce {key}: {}", problem.title))?;
        Ok((work, fixture::accepted(&reduced)?.clone()))
    }

    pub(super) async fn stale_writer(&self, config: &Value) -> Result<(), Box<dyn Error>> {
        let refused = self
            .service()
            .dispatch(
                &context(&self.scope, config)?,
                "stale-refund",
                DispatchPayment {
                    command: command(1030, self.operation(true)),
                    outcome_id: fixture::id(1031)?,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(refused.code(), ProblemCode::RecoveryRequired);
        assert_eq!(self.provider.calls.lock().unwrap().len(), 1);
        Ok(())
    }

    pub(super) async fn refund(&mut self, config: &Value) -> Result<Value, Box<dyn Error>> {
        self.active_driver = "driver-v2".into();
        fixture::accepted(
            &self
                .service()
                .dispatch(
                    &context(&self.scope, config)?,
                    "merchant-v2",
                    command(
                        1040,
                        RegisterMerchant {
                            previous_revision_ref: Some("v1".into()),
                            merchant: provider::merchant("v2"),
                            capacity: self.reservation.intent.money,
                        },
                    ),
                )
                .await
                .map_err(|problem| problem.title)?,
        )?;
        self.refund_work = Some(self.effect(config, true).await?);
        {
            let calls = self.provider.calls.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!((calls[0].0, calls[1].0), (1, 2));
            assert_eq!(calls[0].1.reservation, calls[1].1.reservation);
            assert_eq!(calls[1].1.operation.action, PaymentAction::Refund);
        }
        self.verify_money().await
    }

    pub(super) async fn balance(&self, cursor: i64) -> Result<Value, Box<dyn Error>> {
        let snapshot = self
            .store
            .execute(
                &self.scope,
                ReadBalance {
                    at_cursor_seq: cursor,
                    currency: "RUB".parse()?,
                },
            )
            .await
            .map_err(|problem| problem.title)?;
        Ok(serde_json::to_value(snapshot)?)
    }

    pub(super) async fn replay(
        &self,
        config: &Value,
        expected: &Value,
    ) -> Result<(), Box<dyn Error>> {
        let ctx = context(&self.scope, config)?;
        for (number, key, (work, original)) in [
            (1050, "capture-replay", self.capture_work.as_ref().unwrap()),
            (1060, "refund-replay", self.refund_work.as_ref().unwrap()),
        ] {
            let receipt = self
                .service()
                .dispatch(&ctx, key, command(number, work.clone()))
                .await
                .map_err(|problem| problem.title)?;
            assert_eq!(fixture::accepted(&receipt)?, original);
        }
        for (number, refund) in [(1070, false), (1080, true)] {
            let operation = self.operation(refund);
            let key = operation.operation_ref.clone();
            let receipt = self
                .service()
                .dispatch(
                    &ctx,
                    &key,
                    DispatchPayment {
                        command: command(number, operation),
                        outcome_id: fixture::id(number + 1)?,
                    },
                )
                .await
                .map_err(|problem| problem.title)?;
            assert_eq!(
                fixture::accepted(&receipt)?.decode::<Value>()?["outcome"],
                "confirmed"
            );
        }
        assert_eq!(self.verify_money().await?, *expected);
        assert_eq!(self.balance(1).await?["unappliedCashMinor"], "12000");
        assert_eq!(self.provider.calls.lock().unwrap().len(), 2);
        Ok(())
    }

    async fn verify_money(&self) -> Result<Value, Box<dyn Error>> {
        let mut tx = self.store.begin_read(&self.scope).await?;
        let facts: Vec<(String, String, Option<String>, Vec<u8>)> = sqlx::query_as(
            "SELECT fact_type,source_fact_ref,original_fact_ref,envelope FROM billium_accounting_fact ORDER BY cursor_seq"
        ).fetch_all(tx.conn()).await?;
        let cash_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM billium_execution_cash_effect")
                .fetch_one(tx.conn())
                .await?;
        let epochs: Vec<i64> = sqlx::query_scalar(
            "SELECT session_epoch FROM billium_money_commit_log WHERE receipt_id IN ($1,$2) ORDER BY commit_no",
        ).bind(fixture::id(1013)?.as_str()).bind(fixture::id(1023)?.as_str())
            .fetch_all(tx.conn()).await?;
        tx.commit().await?;
        assert_eq!(epochs, [1, 2]);
        assert_eq!(cash_count, 2);
        assert_eq!(facts.len(), 2);
        for (fact, kind, amount) in [
            (&facts[0], "payment.captured", "120.00"),
            (&facts[1], "refund.succeeded", "30.00"),
        ] {
            assert_eq!(fact.0, kind);
            let envelope: Value = serde_json::from_slice(&fact.3)?;
            assert_eq!(envelope["money"], json!({"amount":amount,"currency":"RUB"}));
            assert_eq!(envelope["buyerPartyRef"], "buyer-1");
        }
        assert_eq!(facts[1].2.as_deref(), Some(facts[0].1.as_str()));
        let snapshot = self.balance(2).await?;
        assert_eq!(snapshot["atCursorSeq"], "2");
        assert_eq!(snapshot["openReceivablesMinor"], "0");
        assert_eq!(snapshot["unappliedCashMinor"], "9000");
        assert_eq!(snapshot["openExposuresMinor"], "0");
        Ok(snapshot)
    }
}
