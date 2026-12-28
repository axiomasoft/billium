use super::*;
use billium_execution::{CorrectFiscal, FiscalIntent, FiscalPolicy};
use billium_platform::valid_reference;

pub(super) struct Prepared {
    pub revision: u32,
    pub existing: Option<FiscalIntent>,
}

pub(super) async fn prepare(
    tx: &mut TenantTx,
    namespace: &str,
    intent: &mut FiscalIntent,
    request: &CorrectFiscal,
) -> Result<Prepared, ProblemCode> {
    if request
        .correction_basis_ref
        .as_deref()
        .is_some_and(|basis| !valid_reference(basis))
        || (request.correction_basis_ref.is_some() && request.revision != 0)
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    if let Some(provenance) = &request.exposure_provenance {
        let body: serde_json::Value = provenance.decode()?;
        if !body["evidenceRef"].as_str().is_some_and(valid_reference) {
            return Err(ProblemCode::ValidationInvalid);
        }
        intent.effect.exceptional = true;
        intent.effect.exposure_provenance.push(provenance.clone());
    }
    let rows: Vec<String> = sqlx::query_scalar("SELECT body FROM billium_fiscal_intent
        WHERE namespace=$1 AND attempt_ref=$2 AND correction_revision>0 ORDER BY correction_revision")
        .bind(namespace).bind(intent.effect.attempt_ref.as_str()).fetch_all(tx.conn()).await.map_err(unavailable)?;
    let mut revision = 0;
    for body in rows {
        let existing: FiscalIntent = JsonObject::parse(body.as_bytes())?.decode()?;
        revision = revision.max(existing.correction_revision);
        if request.correction_basis_ref.is_some()
            && existing.correction_basis_ref == request.correction_basis_ref
        {
            if existing.money != request.money
                || existing.parent_ref.as_ref() != Some(&request.parent_ref)
                || existing.correction_reason.as_ref() != Some(&request.reason)
                || existing.effect.exposure_provenance != intent.effect.exposure_provenance
            {
                return Err(ProblemCode::IdempotencyConflict);
            }
            return Ok(Prepared {
                revision: existing.correction_revision,
                existing: Some(existing),
            });
        }
    }
    let policy: Option<String> = sqlx::query_scalar("SELECT body FROM billium_fiscal_policy
        WHERE namespace=$1 AND execution_profile=$2 AND operation_kind='correction' ORDER BY policy_version DESC LIMIT 1")
        .bind(namespace).bind(&intent.effect.execution_profile).fetch_optional(tx.conn()).await.map_err(unavailable)?;
    if let Some(policy) = policy {
        let policy: FiscalPolicy = JsonObject::parse(policy.as_bytes())?.decode()?;
        if policy.route.binding().is_some()
            && std::mem::discriminant(&policy.route) != std::mem::discriminant(&intent.policy.route)
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        intent.correction_policy = Some(policy);
    }
    intent.correction_basis_ref = request.correction_basis_ref.clone();
    Ok(Prepared {
        revision: if request.correction_basis_ref.is_some() {
            revision
                .checked_add(1)
                .ok_or(ProblemCode::RecoveryRequired)?
        } else {
            request.revision
        },
        existing: None,
    })
}
