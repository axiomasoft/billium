use super::{ResultCode, lock_case, policy, unavailable};
use crate::{
    TenantTx,
    adapters::{
        collection::{Operation, transaction_time},
        control_receipt::applied,
    },
};
use billium_collection::{
    DunningAction, DunningSignal, DunningStatus, EvaluateDunningSignals, add_seconds,
};
use billium_core::ProblemCode;
use billium_platform::{AppliedCommand, FinancialCommand, JsonObject};
use serde_json::json;

pub(super) async fn evaluate(
    tx: &mut TenantTx,
    cmd: &FinancialCommand,
    op: &Operation<'_, DunningAction>,
    input: EvaluateDunningSignals,
) -> ResultCode<AppliedCommand> {
    let case = lock_case(tx, &op.ctx.namespace, &input.case_ref).await?;
    let now = transaction_time(tx).await?;
    if input.as_of.inner() > now.inner() {
        return Err(ProblemCode::ValidationInvalid);
    }
    let policy = policy(tx, &op.ctx.namespace, &case.policy_version_ref).await?;
    let debt = super::commands::debt(tx, &case.obligation_ref, now).await?;
    let mut signals = Vec::new();
    if !matches!(
        case.status,
        DunningStatus::Settled | DunningStatus::Cancelled
    ) && debt.balance.minor > 0
    {
        for (delay, signal, name) in [
            (
                policy.grace_signal_after_seconds,
                DunningSignal::Grace,
                "grace",
            ),
            (
                policy.read_only_signal_after_seconds,
                DunningSignal::ReadOnly,
                "read_only",
            ),
        ] {
            if let Some(delay) = delay
                && input.as_of.inner()
                    >= add_seconds(case.opened_at.unwrap_or(case.eligible_at), delay)?.inner()
            {
                let key = format!("{}:{name}", case.policy_version_ref);
                let updated = sqlx::query("UPDATE billium_collection_dunning_case SET emitted_signals=array_append(emitted_signals,$2) WHERE id=$1 AND NOT ($2=ANY(emitted_signals))")
                    .bind(case.case_ref.as_str()).bind(key).execute(tx.conn()).await.map_err(unavailable)?;
                if updated.rows_affected() == 1 {
                    signals.push(signal);
                }
            }
        }
    }
    applied(
        cmd,
        "collection.host_signals.evaluated.v1",
        JsonObject::encode(
            &json!({"caseRef":case.case_ref,"signalKinds":signals,"signalOnly":true,"hostResourceMutationPermitted":false}),
        )?,
        now,
        !signals.is_empty(),
    )
}
