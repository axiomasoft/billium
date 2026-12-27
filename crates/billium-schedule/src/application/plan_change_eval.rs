use billium_core::{DecimalId, ProblemCode, UtcTimestamp};
use billium_platform::valid_reference;
use billium_usage::digest;
use serde::Serialize;

use crate::{
    NormalizedTariffTerms, PlanChangeError, PlanChangeRecord, SeatUsageSnapshot, ServiceTermRecord,
    ServiceTermStatus, SnapshotComparison, SnapshotVersionAnchor, TariffSelection,
    TarifflerSnapshotBasis,
};

#[derive(Clone, Debug)]
pub(super) struct SubscriptionPlanState {
    pub(super) tenant_ref: String,
    pub(super) contract_ref: String,
    pub(super) subscription_ref: String,
    pub(super) revision: DecimalId,
    pub(super) active_selection: TariffSelection,
    pub(super) active_terms: NormalizedTariffTerms,
    pub(super) active_snapshot: SnapshotVersionAnchor,
    pub(super) paid_right_through: UtcTimestamp,
    pub(super) pending_downgrade: Option<PlanChangeRecord>,
    pub(super) e33_transition_key: String,
}

impl SubscriptionPlanState {
    pub(super) fn seat_usage(&self, occupied_seats: u32) -> SeatUsageSnapshot {
        let limit = self.active_terms.max_concurrent_seats;
        SeatUsageSnapshot {
            occupied_seats,
            effective_limit: limit,
            entitled_remaining: limit.saturating_sub(occupied_seats),
            excess_seats: occupied_seats.saturating_sub(limit),
            new_seat_allowed: occupied_seats < limit,
            paid_right_through: self.paid_right_through,
            active_edition: self.active_terms.edition,
            pending_limit: self
                .pending_downgrade
                .as_ref()
                .and_then(|p| p.target_selection.validate().ok())
                .map(|t| t.max_concurrent_seats),
            pending_effective_at: self.pending_downgrade.as_ref().map(|p| p.effective_from),
        }
    }
}

pub(super) fn bump_revision(current: DecimalId) -> Result<DecimalId, PlanChangeError> {
    let next = current.get().checked_add(1).ok_or_else(|| {
        PlanChangeError::new(
            ProblemCode::ValidationInvalid,
            "revision_overflow",
            "plan change revision overflow",
        )
    })?;
    DecimalId::new(next)
        .map_err(|d| PlanChangeError::new(ProblemCode::ValidationInvalid, "invalid_revision", d))
}

pub(super) fn derive_key(
    prefix: &str,
    a: &str,
    b: &str,
    c: &str,
) -> Result<String, PlanChangeError> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Material<'a> {
        a: &'a str,
        b: &'a str,
        c: &'a str,
    }
    let d = digest(&Material { a, b, c }, "digest")
        .map_err(|p| PlanChangeError::new(p, "key_derivation_failed", "failed to derive key"))?;
    Ok(format!("{prefix}_{}", &d[7..39]))
}

pub(super) fn build_basis(
    state: &SubscriptionPlanState,
    change: &PlanChangeRecord,
    terms: &NormalizedTariffTerms,
    valid_from: UtcTimestamp,
) -> Result<TarifflerSnapshotBasis, PlanChangeError> {
    let next_epoch = state
        .active_snapshot
        .policy_epoch
        .checked_add(1)
        .ok_or_else(|| {
            PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "policy_epoch_overflow",
                "policy epoch overflow",
            )
        })?;
    let basis_ref = derive_key(
        "bsn",
        &change.change_key,
        &state.active_snapshot.snapshot_rev_ref,
        &next_epoch.to_string(),
    )?;
    let mut basis = TarifflerSnapshotBasis {
        basis_ref,
        tenant_ref: state.tenant_ref.clone(),
        contract_ref: state.contract_ref.clone(),
        subscription_ref: state.subscription_ref.clone(),
        source_change_key: change.change_key.clone(),
        source_command_id: change.command_id.clone(),
        prior_snapshot_rev_ref: state.active_snapshot.snapshot_rev_ref.clone(),
        prior_policy_epoch: state.active_snapshot.policy_epoch,
        expected_new_policy_epoch: next_epoch,
        terms: terms.clone(),
        valid_from,
        preserved_period_end: state.paid_right_through,
        digest: String::new(),
    };
    basis.digest = digest(&basis, "digest").map_err(|p| {
        PlanChangeError::new(p, "basis_digest_failed", "failed to compute basis digest")
    })?;
    Ok(basis)
}

pub(super) fn compare_snapshot(
    basis: &TarifflerSnapshotBasis,
    returned: &SnapshotVersionAnchor,
) -> SnapshotComparison {
    let mut mismatches = Vec::new();
    if returned.snapshot_rev_ref == basis.prior_snapshot_rev_ref {
        mismatches.push("snapshot_rev_ref_did_not_advance".into());
    }
    if returned.policy_epoch != basis.expected_new_policy_epoch {
        mismatches.push(format!(
            "policy_epoch {} != expected {}",
            returned.policy_epoch, basis.expected_new_policy_epoch
        ));
    }
    if returned.edition != basis.terms.edition {
        mismatches.push(format!(
            "edition {} != expected {}",
            returned.edition.as_str(),
            basis.terms.edition.as_str()
        ));
    }
    if returned.max_concurrent_seats != basis.terms.max_concurrent_seats {
        mismatches.push(format!(
            "max_concurrent_seats {} != expected {}",
            returned.max_concurrent_seats, basis.terms.max_concurrent_seats
        ));
    }
    SnapshotComparison {
        basis_ref: basis.basis_ref.clone(),
        prior_snapshot_rev_ref: basis.prior_snapshot_rev_ref.clone(),
        returned_snapshot_rev_ref: returned.snapshot_rev_ref.clone(),
        matches: mismatches.is_empty(),
        mismatches,
    }
}

pub(super) fn validate_init(
    tenant_ref: &str,
    contract_ref: &str,
    subscription_ref: &str,
    selection: &TariffSelection,
    e33_term: &ServiceTermRecord,
    snapshot: &SnapshotVersionAnchor,
) -> Result<(NormalizedTariffTerms, UtcTimestamp), PlanChangeError> {
    if ![tenant_ref, contract_ref, subscription_ref]
        .into_iter()
        .all(valid_reference)
    {
        return Err(PlanChangeError::new(
            ProblemCode::ValidationInvalid,
            "invalid_subscription_reference",
            "tenant, contract, and subscription references must be valid",
        ));
    }
    if e33_term.status != ServiceTermStatus::Started {
        return Err(PlanChangeError::new(
            ProblemCode::IdempotencyConflict,
            "e33_not_started",
            "E33 service term must be started before activating plan changes",
        ));
    }
    let period = e33_term.service_period.as_ref().ok_or_else(|| {
        PlanChangeError::new(
            ProblemCode::ValidationInvalid,
            "e33_period_missing",
            "started E33 record is missing resolved service period",
        )
    })?;
    if e33_term.order_line.tenant_ref != tenant_ref
        || e33_term.order_line.contract_ref != contract_ref
        || e33_term.order_line.subscription_ref != subscription_ref
    {
        return Err(PlanChangeError::new(
            ProblemCode::ValidationInvalid,
            "e33_binding_mismatch",
            "E33 term does not match tenant, contract, or subscription",
        ));
    }
    let terms = selection.validate()?;
    snapshot.validate()?;
    if snapshot.edition != terms.edition
        || snapshot.max_concurrent_seats != terms.max_concurrent_seats
    {
        return Err(PlanChangeError::new(
            ProblemCode::IdempotencyConflict,
            "snapshot_terms_mismatch",
            "S04 snapshot edition or seat limit does not match tariff selection",
        ));
    }
    Ok((terms, period.service_period.end))
}
