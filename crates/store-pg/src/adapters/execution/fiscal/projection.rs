use super::*;
use billium_execution::{ExternalFiscalStatus, FiscalActualEffect, ProjectFiscal};
use billium_platform::{FinancialCommand, valid_reference};
use serde::{Deserialize, Serialize};

#[derive(Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Projection {
    effect: FiscalActualEffect,
    source_authority: String,
    outcome: ProjectFiscal,
}

pub(super) async fn record(
    tx: &mut TenantTx,
    namespace: &str,
    cmd: &FinancialCommand,
    effect: FiscalActualEffect,
    evidence: ProjectFiscal,
) -> Result<(JsonObject, bool), ProblemCode> {
    if effect.execution_profile != billium_platform::EMBEDDED_PROFILE
        || effect.money != evidence.money
        || !valid_reference(&evidence.evidence_ref)
        || (evidence.status == ExternalFiscalStatus::Registered
            && !valid_reference(&evidence.receipt_ref))
        || (!evidence.receipt_ref.is_empty() && !valid_reference(&evidence.receipt_ref))
    {
        return Err(ProblemCode::ObservationConflict);
    }
    let status = match evidence.status {
        ExternalFiscalStatus::Pending => "pending",
        ExternalFiscalStatus::Unknown => "unknown",
        ExternalFiscalStatus::Registered => "registered",
        ExternalFiscalStatus::RejectedTerminal => "rejected_terminal",
    };
    let projection = Projection {
        effect,
        source_authority: billium_platform::EMBEDDED_PROFILE.into(),
        outcome: evidence,
    };
    let body = JsonObject::encode(&projection)?;
    let changed = sqlx::query("INSERT INTO billium_fiscal_projection (id,namespace,attempt_ref,status,body)
        VALUES ($1,$2,$3,$4,$5) ON CONFLICT (tenant_id,installation_ref,seller_ref,environment,namespace,attempt_ref,status) DO NOTHING")
        .bind(with_prefix(cmd.id(),"fpr")?.as_str()).bind(namespace).bind(projection.outcome.attempt_ref.as_str())
        .bind(status).bind(body.canonical()?).execute(tx.conn()).await.map_err(unavailable)?.rows_affected()==1;
    if !changed {
        let prior: String = sqlx::query_scalar("SELECT body FROM billium_fiscal_projection WHERE namespace=$1 AND attempt_ref=$2 AND status=$3")
            .bind(namespace).bind(projection.outcome.attempt_ref.as_str()).bind(status).fetch_one(tx.conn()).await.map_err(unavailable)?;
        let prior = JsonObject::parse(prior.as_bytes())?;
        if prior.decode::<Projection>()? != projection {
            return Err(ProblemCode::ObservationConflict);
        }
        return Ok((prior, false));
    }
    Ok((body, true))
}
