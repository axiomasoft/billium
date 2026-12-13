use super::*;
use billium_execution::{FiscalDriver, FiscalIntent, FiscalOutcome, FiscalRoute};

impl FiscalDriver<FinancialContext> for Provider {
    fn supports(&self, _: &FiscalRoute, _: bool) -> bool {
        true
    }
    fn register_receipt<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a FiscalIntent,
    ) -> PortFuture<'a, FiscalOutcome> {
        Box::pin(async { Ok(FiscalOutcome::Unknown) })
    }
    fn find_receipt<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        intent: &'a FiscalIntent,
    ) -> PortFuture<'a, FiscalOutcome> {
        self.register_receipt(ctx, intent)
    }
    fn verify_callback<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        intent: &'a FiscalIntent,
        _: &'a str,
    ) -> PortFuture<'a, FiscalOutcome> {
        self.register_receipt(ctx, intent)
    }
}

pub(super) async fn fiscal_provenance(
    store: billium_store_pg::PgStore,
    ctx: &ExecutionContext,
) -> Result<(), Box<dyn Error>> {
    use billium_execution::{FiscalCommand, FiscalDriverBinding, FiscalOperation, FiscalPolicy};
    let fiscal = billium_store_pg::PgFiscal::new(store, Arc::new(Provider::default()));
    fixture::accepted(
        &fiscal
            .dispatch(
                ctx,
                "exceptional-policy",
                command(
                    70,
                    FiscalCommand::Configure(FiscalPolicy {
                        execution_profile: "remote-billium".into(),
                        operation: FiscalOperation::Refund,
                        version: 1,
                        route: FiscalRoute::FiscalDriver(FiscalDriverBinding {
                            driver_id: "fiscal".into(),
                            contract_version: "1".into(),
                        }),
                    }),
                ),
            )
            .await
            .map_err(|problem| problem.title)?,
    )?;
    let attempt =
        billium_core::PrefixedUlid::parse(&fixture::id(30)?.as_str().replacen("cmd", "att", 1))?;
    let prepared = fiscal
        .dispatch(
            ctx,
            "exceptional-prepare",
            command(71, FiscalCommand::Prepare(attempt)),
        )
        .await
        .map_err(|problem| problem.title)?;
    let intent: FiscalIntent = fixture::accepted(&prepared)?.decode()?;
    assert!(intent.effect.exceptional);
    assert_eq!(intent.effect.money.minor, 70);
    assert_eq!(intent.money.minor, 70);
    assert_eq!(intent.effect.exposure_provenance.len(), 1);
    let proof: Value = intent.effect.exposure_provenance[0].decode()?;
    assert_eq!(proof["discrepancy"]["kind"], "over_refund");
    Ok(())
}

#[derive(Default)]
pub(super) struct Provider(Mutex<BTreeMap<String, VerifiedCharge>>);

impl Provider {
    pub(super) fn archive(&self, reference: String, evidence: VerifiedCharge) {
        self.0.lock().unwrap().insert(reference, evidence);
    }
}

impl PaymentDriver<FinancialContext> for Provider {
    fn perform<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        Box::pin(async { Err(ProblemCode::LookupUnavailable.into()) })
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

impl CallbackVerifier<FinancialContext> for Provider {
    fn verify_charge<'a>(
        &'a self,
        _: &'a FinancialContext,
        _: &'a str,
        _: &'a MerchantRevision,
        evidence: &'a ArchivedCallback,
    ) -> PortFuture<'a, VerifiedCharge> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .get(&evidence.secure_payload_ref)
                .cloned()
                .ok_or_else(|| ProblemCode::ReferenceUnknown.into())
        })
    }
}

pub(super) async fn start(
    execution: &PgExecution,
    ctx: &ExecutionContext,
    root: &Reservation,
    number: u64,
    operation: &str,
    action: PaymentAction,
    minor: i64,
) -> Result<(), Box<dyn Error>> {
    let result = execution
        .dispatch(
            ctx,
            operation,
            DispatchPayment {
                command: command(
                    number,
                    ProviderOperation {
                        reservation_ref: root.reservation_ref.clone(),
                        operation_ref: operation.into(),
                        action,
                        money: Money::new(minor, root.intent.money.currency),
                    },
                ),
                outcome_id: fixture::id(number + 1)?,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(result.code(), ProblemCode::LookupUnavailable);
    Ok(())
}

pub(super) struct Snapshot<'a> {
    pub(super) operation: &'a str,
    pub(super) state: &'a str,
    pub(super) revision: i64,
    pub(super) amount: i64,
    pub(super) captured: i64,
    pub(super) refunded: i64,
}

pub(super) async fn reduce(
    execution: &PgExecution,
    ctx: &ExecutionContext,
    provider: &Provider,
    number: u64,
    snapshot: Snapshot<'_>,
) -> Result<(Value, ReduceCallback), Box<dyn Error>> {
    let Snapshot {
        operation,
        state,
        revision,
        amount,
        captured,
        refunded,
    } = snapshot;
    let money = |minor: i64| json!({"minor":minor.to_string(),"currency":"RUB"});
    let event = format!("event-{number}");
    let evidence: VerifiedCharge = JsonObject::encode(&json!({"providerEventId":event,
        "stableEffectId":if amount>0 {format!("cash-{operation}")} else {String::new()},
        "operationRef":operation,"merchantAccountRef":"account-a","money":money(amount),
        "observedAt":"2026-11-17T00:00:00Z","material":{"action":if operation=="root-a" {"execute"} else {"refund"},
        "state":state,"providerRevision":revision.to_string(),"authorizedTotal":money(captured),
        "capturedTotal":money(captured),"refundedTotal":money(refunded),"voidedTotal":money(0)}}))?.decode()?;
    provider.archive(event.clone(), evidence);
    let receipt = execution
        .dispatch(
            ctx,
            &event,
            command(
                number,
                ArchivedCallback {
                    merchant_revision_ref: "merchant-a".into(),
                    secure_payload_ref: event.clone(),
                    payload_digest: format!("sha256:{}", "ab".repeat(32)),
                    provider_event_id: event.clone(),
                },
            ),
        )
        .await
        .map_err(|problem| problem.title)?;
    let work: ReduceCallback = fixture::accepted(&receipt)?.decode()?;
    let result = execution
        .dispatch(ctx, &event, command(number + 1, work.clone()))
        .await
        .map_err(|problem| problem.title)?;
    Ok((fixture::accepted(&result)?.decode()?, work))
}
