use std::error::Error;

use billium_core::{DecimalId, ProblemCode};
use billium_ports::{CommandBus, SemanticQuery};
use billium_rating::{
    PublishTaxPolicy, PublishTaxPolicyInput, ReadTaxPolicy, TaxCorrectionPolicy, TaxPolicyHead,
    TaxPolicyPin, TaxSnapshot,
};
use billium_schedule::{CorrectOccurrenceUsage, ScheduleCommand};
use billium_store_pg::{PgPricing, PgSchedule, TenantScope};

use super::{financial, ledger};

pub(super) async fn publish(
    pricing: &PgPricing,
    scope: &TenantScope,
    number: u64,
    tax: Option<&TaxSnapshot>,
) -> Result<Option<TaxPolicyPin>, Box<dyn Error>> {
    let Some(tax) = tax else {
        return Ok(None);
    };
    let previous = pricing
        .execute(scope, ReadTaxPolicy("correction-tax".into()))
        .await
        .map_err(|problem| problem.title)?;
    let receipt = pricing
        .dispatch(
            scope,
            &format!("tax-policy-{number}"),
            PublishTaxPolicy {
                id: ledger::id(number + 1000)?,
                received_at: super::NOW.parse()?,
                input: PublishTaxPolicyInput {
                    expected_revision: previous.map(|head| head.pin.revision),
                    policy: TaxCorrectionPolicy {
                        policy_ref: "correction-tax".into(),
                        policy_version: number.to_string(),
                        effective_from: tax.effective_date,
                        effective_to: Some(tax.effective_date),
                    },
                },
            },
        )
        .await
        .map_err(|problem| problem.title)?;
    let head: TaxPolicyHead = ledger::accepted(&receipt)?.decode()?;
    Ok(Some(head.pin))
}

pub(super) async fn reject_invalid_authority(
    schedule: &PgSchedule,
    finance: &financial::Ledger,
    input: &CorrectOccurrenceUsage,
    number: u64,
) -> Result<(), Box<dyn Error>> {
    if input.tax.is_none() {
        return Ok(());
    }
    let mut variants = Vec::new();
    let mut missing = input.clone();
    missing.tax_policy = None;
    variants.push((missing, ProblemCode::ValidationInvalid));
    let mut stale = input.clone();
    stale.tax_policy.as_mut().ok_or("missing pin")?.revision = DecimalId::new(999)?;
    variants.push((stale, ProblemCode::IdempotencyConflict));
    let mut digest = input.clone();
    digest.tax_policy.as_mut().ok_or("missing pin")?.digest = "f".repeat(64);
    variants.push((digest, ProblemCode::IdempotencyConflict));
    let mut unknown = input.clone();
    unknown.tax_policy.as_mut().ok_or("missing pin")?.policy_ref = "unknown-policy".into();
    variants.push((unknown, ProblemCode::ReferenceUnknown));
    let mut expired = input.clone();
    expired.tax.as_mut().ok_or("missing tax")?.effective_date = "2000-01-01".parse()?;
    variants.push((expired, ProblemCode::OperationFinancialHold));
    let mut foreign = input.clone();
    foreign.tax.as_mut().ok_or("missing tax")?.jurisdiction = "foreign-jurisdiction".into();
    variants.push((foreign, ProblemCode::ValidationInvalid));
    for (index, (input, expected)) in variants.into_iter().enumerate() {
        let result = schedule
            .dispatch(
                &finance.ctx,
                &format!("invalid-policy-{number}-{index}"),
                ScheduleCommand {
                    id: ledger::id(2000 + number * 10 + u64::try_from(index)?)?,
                    received_at: super::NOW.parse()?,
                    input,
                },
            )
            .await;
        match result {
            Ok(receipt) => assert_eq!(ledger::accepted(&receipt).err(), Some(expected)),
            Err(problem) => assert_eq!(problem, expected.into()),
        }
    }
    Ok(())
}
