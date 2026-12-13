use billium_core::{DecimalId, ProblemCode};
use billium_platform::{CommandReceipt, JsonObject, OperationClass};
use billium_ports::{CommandBus, PortFuture, SemanticQuery};
use billium_rating::{PublishTaxPolicy, ReadTaxPolicy, TaxPolicyHead, TaxPolicyPin, TaxSnapshot};
use sha2::{Digest, Sha256};

use super::super::{
    control_receipt::{prepare, record, with_prefix},
    financial_runner::admit_modules,
    module_lifecycle::module_barrier,
    query::problem,
    receipt::{claim, unavailable},
    schedule::lock,
    usage::decode,
};
use crate::{PgPricing, TenantScope, TenantTx};

async fn load(tx: &mut TenantTx, reference: &str) -> Result<Option<TaxPolicyHead>, ProblemCode> {
    let body: Option<String> = sqlx::query_scalar(
        "SELECT body FROM billium_rating_tax_policy WHERE policy_ref=$1 ORDER BY revision DESC LIMIT 1",
    ).bind(reference).fetch_optional(tx.conn()).await.map_err(unavailable)?;
    body.as_deref().map(decode).transpose()
}

impl CommandBus<PublishTaxPolicy> for PgPricing {
    type Context = TenantScope;
    type Receipt = CommandReceipt;

    fn dispatch<'a>(
        &'a self,
        scope: &'a TenantScope,
        key: &'a str,
        command: PublishTaxPolicy,
    ) -> PortFuture<'a, CommandReceipt> {
        Box::pin(async move {
            let (claimant, key) = prepare(command.id, &[&scope.installation], key, &command.input)?;
            let mut tx = self.store.begin_write(scope).await.map_err(problem)?;
            if let Some(receipt) =
                claim(&mut tx, "rating.tax_policy.publish.v1", &key, &claimant).await?
            {
                tx.commit().await.map_err(problem)?;
                return Ok(receipt);
            }
            module_barrier(&mut tx, false).await?;
            admit_modules(&mut tx, &["platform", "rating"], OperationClass::NewIntent).await?;
            let input = command.input;
            input.policy.validate()?;
            lock(&mut tx, scope, "tax-policy", &input.policy.policy_ref).await?;
            let previous = load(&mut tx, &input.policy.policy_ref).await?;
            let digest = format!(
                "{:x}",
                Sha256::digest(JsonObject::encode(&input.policy)?.canonical()?)
            );
            let unchanged = previous
                .as_ref()
                .is_some_and(|head| head.pin.digest == digest);
            let head = if unchanged {
                previous.ok_or(ProblemCode::LookupUnavailable)?
            } else {
                if previous.as_ref().map(|head| head.pin.revision) != input.expected_revision {
                    return Err(ProblemCode::IdempotencyConflict.into());
                }
                let revision = previous
                    .as_ref()
                    .map_or(0, |head| head.pin.revision.get())
                    .checked_add(1)
                    .ok_or(ProblemCode::ValidationInvalid)?;
                let head = TaxPolicyHead {
                    pin: TaxPolicyPin {
                        policy_ref: input.policy.policy_ref.clone(),
                        revision: DecimalId::new(revision)
                            .map_err(|_| ProblemCode::ValidationInvalid)?,
                        digest,
                    },
                    policy: input.policy,
                };
                let inserted = sqlx::query("INSERT INTO billium_rating_tax_policy (id,policy_ref,policy_version,revision,body) VALUES ($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING")
                    .bind(with_prefix(claimant.id(), "txp")?.as_str()).bind(&head.policy.policy_ref)
                    .bind(&head.policy.policy_version).bind(revision)
                    .bind(JsonObject::encode(&head)?.canonical()?).execute(tx.conn()).await.map_err(unavailable)?;
                if inserted.rows_affected() != 1 {
                    return Err(ProblemCode::IdempotencyConflict.into());
                }
                head
            };
            tx.event_destinations.clone_from(&self.event_destinations);
            let receipt = record(
                &mut tx,
                &claimant,
                "rating.tax_policy.published",
                JsonObject::encode(&head)?,
                (!unchanged).then_some(("rating.tax_policy.published.v1", command.received_at)),
            )
            .await?;
            tx.commit().await.map_err(problem)?;
            Ok(receipt)
        })
    }
}

impl SemanticQuery<ReadTaxPolicy> for PgPricing {
    type Context = TenantScope;
    type Output = Option<TaxPolicyHead>;

    fn execute<'a>(
        &'a self,
        scope: &'a TenantScope,
        query: ReadTaxPolicy,
    ) -> PortFuture<'a, Self::Output> {
        Box::pin(async move {
            let mut tx = self.store.begin_read(scope).await.map_err(problem)?;
            let head = load(&mut tx, &query.0).await?;
            tx.commit().await.map_err(problem)?;
            Ok(head)
        })
    }
}

pub(in crate::adapters) async fn check(
    tx: &mut TenantTx,
    scope: &TenantScope,
    tax: Option<&TaxSnapshot>,
    pin: Option<&TaxPolicyPin>,
) -> Result<(), ProblemCode> {
    match (tax, pin) {
        (None, None) => Ok(()),
        (Some(tax), Some(pin)) => {
            lock(tx, scope, "tax-policy", &pin.policy_ref).await?;
            let head = load(tx, &pin.policy_ref)
                .await?
                .ok_or(ProblemCode::ReferenceUnknown)?;
            if &head.pin != pin {
                return Err(ProblemCode::IdempotencyConflict);
            }
            head.policy.permits(tax.effective_date)
        }
        _ => Err(ProblemCode::ValidationInvalid),
    }
}
