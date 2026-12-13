use billium_collection::{
    AuthorizeCollection, AuthorizeDunningCharge, CollectionAuthorization, ConsentPurpose,
    DunningAction, DunningCollection, DunningPolicyStep, DunningSignal, DunningStatus,
    ReconcileDunningCharge, RecurringOwner,
};
use billium_core::{PrefixedUlid, ProblemCode};
use billium_platform::{AppliedCommand, FinancialCommand, JsonObject};
use serde_json::json;

use super::{ResultCode, decode, lock_case, policy, save_case, unavailable};
use crate::{
    TenantTx,
    adapters::{
        collection::{Mutation, Operation, transaction_time},
        control_receipt::{applied, with_prefix},
    },
};

pub(super) async fn check_owner(
    tx: &mut TenantTx,
    namespace: &str,
    target: &DunningCollection,
) -> ResultCode<()> {
    let body: String = sqlx::query_scalar("SELECT body FROM billium_collection_recurring_owner WHERE namespace=$1 AND agreement_ref=$2 AND component_ref=$3 FOR SHARE")
        .bind(namespace).bind(&target.owner.agreement_ref).bind(&target.owner.component_ref)
        .fetch_optional(tx.conn()).await.map_err(unavailable)?.ok_or(ProblemCode::OperationFinancialHold)?;
    decode::<RecurringOwner>(body)?.permits(target)
}

pub(super) async fn register_owner(
    tx: &mut TenantTx,
    cmd: &FinancialCommand,
    op: &Operation<'_, DunningAction>,
    input: RecurringOwner,
) -> ResultCode<AppliedCommand> {
    input.validate()?;
    let previous: Option<String> = sqlx::query_scalar("SELECT body FROM billium_collection_recurring_owner WHERE namespace=$1 AND agreement_ref=$2 AND component_ref=$3 FOR UPDATE")
        .bind(&op.ctx.namespace).bind(&input.agreement_ref).bind(&input.component_ref).fetch_optional(tx.conn()).await.map_err(unavailable)?;
    if let Some(previous) = previous {
        let previous: RecurringOwner = decode(previous)?;
        if input.revision.get()
            != previous
                .revision
                .get()
                .checked_add(1)
                .ok_or(ProblemCode::ValidationInvalid)?
            || input.generation < previous.generation
            || ((input.owner_ref != previous.owner_ref
                || input.mode != previous.mode
                || (!previous.active && input.active))
                && input.generation <= previous.generation)
        {
            return Err(ProblemCode::IdempotencyConflict);
        }
        sqlx::query("UPDATE billium_collection_recurring_owner SET body=$4 WHERE namespace=$1 AND agreement_ref=$2 AND component_ref=$3")
            .bind(&op.ctx.namespace).bind(&input.agreement_ref).bind(&input.component_ref).bind(super::json(&input)?).execute(tx.conn()).await.map_err(unavailable)?;
    } else {
        if input.revision.get() != 1 {
            return Err(ProblemCode::IdempotencyConflict);
        }
        let inserted = sqlx::query("INSERT INTO billium_collection_recurring_owner (id,namespace,agreement_ref,component_ref,body) VALUES ($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING")
            .bind(with_prefix(cmd.id(), "rco")?.as_str()).bind(&op.ctx.namespace).bind(&input.agreement_ref).bind(&input.component_ref).bind(super::json(&input)?)
            .execute(tx.conn()).await.map_err(unavailable)?;
        if inserted.rows_affected() != 1 {
            return Err(ProblemCode::IdempotencyConflict);
        }
    }
    applied(
        cmd,
        "collection.recurring_owner.registered.v1",
        JsonObject::encode(&input)?,
        op.at,
        true,
    )
}

pub(super) async fn active_charge(
    tx: &mut TenantTx,
    namespace: &str,
    case_ref: &PrefixedUlid,
) -> ResultCode<Option<CollectionAuthorization>> {
    let body: Option<String> = sqlx::query_scalar("SELECT a.body FROM billium_collection_charge c JOIN billium_collection_authorization a ON a.id=c.id WHERE c.case_id=$1 AND c.namespace=$2 AND NOT c.completed")
        .bind(case_ref.as_str()).bind(namespace).fetch_optional(tx.conn()).await.map_err(unavailable)?;
    body.map(decode).transpose()
}

pub(super) async fn authorize(
    tx: &mut TenantTx,
    cmd: &FinancialCommand,
    op: &Operation<'_, DunningAction>,
    input: AuthorizeDunningCharge,
) -> ResultCode<AppliedCommand> {
    let mut case = lock_case(tx, &op.ctx.namespace, &input.case_ref).await?;
    case.expect_revision(input.expected_revision)?;
    let now = transaction_time(tx).await?;
    let policy = policy(tx, &op.ctx.namespace, &case.policy_version_ref).await?;
    if case.status != DunningStatus::Open
        || case
            .next_attempt_at
            .is_none_or(|next| next.inner() > now.inner())
        || now.inner() > policy.deadline(case.eligible_at)?.inner()
        || !matches!(
            policy.step(case.step_no),
            Some(DunningPolicyStep::Charge { .. })
        )
        || active_charge(tx, &op.ctx.namespace, &case.case_ref)
            .await?
            .is_some()
    {
        return Err(ProblemCode::OperationFinancialHold);
    }
    let target = case
        .collection
        .as_ref()
        .ok_or(ProblemCode::OperationFinancialHold)?;
    let matches: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM billium_obligation WHERE obligation_ref=$1 AND billing_account_ref=$2 AND component_ref=$3)")
        .bind(&case.obligation_ref).bind(&target.key.billing_account_ref).bind(&target.owner.component_ref).fetch_one(tx.conn()).await.map_err(unavailable)?;
    if !matches {
        return Err(ProblemCode::AuthDenied);
    }
    check_owner(tx, &op.ctx.namespace, target).await?;
    super::super::authority::active_binding(
        tx,
        &op.ctx.namespace,
        &target.key,
        Some(op.host.as_ref().map_err(|problem| *problem)?),
    )
    .await?;
    let debt = super::commands::debt(tx, &case.obligation_ref, now).await?;
    if now.inner() < debt.eligible_at.inner() {
        return Err(ProblemCode::OperationFinancialHold);
    }
    policy.check_balance(debt.balance)?;
    let authorize = AuthorizeCollection {
        key: target.key.clone(),
        obligation_ref: case.obligation_ref.clone(),
        intent_ref: with_prefix(cmd.id(), "int")?.to_string(),
        operation_ref: with_prefix(cmd.id(), "opr")?.to_string(),
        requested: debt.balance,
        purpose: ConsentPurpose::DunningRetry,
    };
    let authority = Operation {
        ctx: op.ctx,
        at: op.at,
        host: op.host.clone(),
        input: std::marker::PhantomData,
    };
    let result = authorize.apply(tx, cmd, &authority).await?;
    let auth: CollectionAuthorization = result.body.decode()?;
    sqlx::query("INSERT INTO billium_collection_charge (id,namespace,case_id) VALUES ($1,$2,$3)")
        .bind(auth.id.as_str())
        .bind(&op.ctx.namespace)
        .bind(case.case_ref.as_str())
        .execute(tx.conn())
        .await
        .map_err(unavailable)?;
    save_case(tx, &mut case).await?;
    Ok(result)
}

pub(super) async fn reconcile(
    tx: &mut TenantTx,
    cmd: &FinancialCommand,
    op: &Operation<'_, DunningAction>,
    input: ReconcileDunningCharge,
) -> ResultCode<AppliedCommand> {
    let mut case = lock_case(tx, &op.ctx.namespace, &input.case_ref).await?;
    case.expect_revision(input.expected_revision)?;
    let auth = active_charge(tx, &op.ctx.namespace, &case.case_ref)
        .await?
        .ok_or(ProblemCode::ReferenceUnknown)?;
    let outcome: Option<String> = sqlx::query_scalar("SELECT outcome FROM billium_execution_attempt WHERE namespace=$1 AND operation_ref=$2 AND action='execute'")
        .bind(&op.ctx.namespace).bind(&auth.intent.operation_ref).fetch_optional(tx.conn()).await.map_err(unavailable)?.flatten();
    let now = transaction_time(tx).await?;
    let policy = policy(tx, &op.ctx.namespace, &case.policy_version_ref).await?;
    let Some(DunningPolicyStep::Charge { charge, .. }) = policy.step(case.step_no) else {
        return Err(ProblemCode::LookupUnavailable);
    };
    let signal = match outcome.as_deref() {
        Some("confirmed") => {
            if input.decline_category.is_some() {
                return Err(ProblemCode::ValidationInvalid);
            }
            let open: i64 = sqlx::query_scalar(
                "SELECT open_minor FROM billium_obligation WHERE obligation_ref=$1 FOR UPDATE",
            )
            .bind(&case.obligation_ref)
            .fetch_one(tx.conn())
            .await
            .map_err(unavailable)?;
            if open != 0 {
                return Err(ProblemCode::RecoveryRequired);
            }
            case.status = DunningStatus::Settled;
            case.next_attempt_at = None;
            DunningSignal::RenewalSucceeded
        }
        Some("declined") => {
            let category = input
                .decline_category
                .ok_or(ProblemCode::ValidationInvalid)?;
            case.business_declines = case
                .business_declines
                .checked_add(1)
                .ok_or(ProblemCode::LookupUnavailable)?;
            let next_step = case.step_no + 1;
            case.next_attempt_at = if let Some(next) = policy.step(next_step) {
                let retry = match next {
                    DunningPolicyStep::Charge { charge, .. } => charge,
                    _ => charge,
                };
                let deadline = policy.deadline(case.eligible_at)?;
                let base = retry.retry_at(
                    category,
                    case.business_declines,
                    next.delay_seconds(),
                    now,
                    deadline,
                )?;
                base.map(|base| {
                    retry.jittered_retry_at(
                        base,
                        now,
                        deadline,
                        (case.case_ref.as_str(), auth.id.as_str()),
                    )
                })
                .transpose()?
                .flatten()
            } else {
                None
            };
            if case.next_attempt_at.is_none() {
                case.status = DunningStatus::Exhausted;
            } else {
                case.step_no = next_step;
            }
            DunningSignal::RenewalFailed
        }
        _ => return Err(ProblemCode::RecoveryRequired),
    };
    sqlx::query("UPDATE billium_collection_charge SET completed=true WHERE id=$1")
        .bind(auth.id.as_str())
        .execute(tx.conn())
        .await
        .map_err(unavailable)?;
    save_case(tx, &mut case).await?;
    applied(
        cmd,
        "collection.charge.reconciled.v1",
        JsonObject::encode(
            &json!({"case":case,"authorizationRef":auth.id,"signalKind":signal,"signalOnly":true,"hostResourceMutationPermitted":false}),
        )?,
        now,
        true,
    )
}

pub(in crate::adapters::collection) async fn check_egress(
    tx: &mut TenantTx,
    namespace: &str,
    auth: &CollectionAuthorization,
) -> ResultCode<()> {
    let case: Option<String> = sqlx::query_scalar("SELECT d.body FROM billium_collection_charge c JOIN billium_collection_dunning_case d ON d.id=c.case_id WHERE c.id=$1 AND c.namespace=$2")
        .bind(auth.id.as_str()).bind(namespace).fetch_optional(tx.conn()).await.map_err(unavailable)?;
    if let Some(body) = case {
        let case: billium_collection::DunningCase = decode(body)?;
        if case.status != DunningStatus::Open {
            return Err(ProblemCode::OperationFinancialHold);
        }
        check_owner(
            tx,
            namespace,
            case.collection
                .as_ref()
                .ok_or(ProblemCode::OperationFinancialHold)?,
        )
        .await?;
    }
    Ok(())
}
