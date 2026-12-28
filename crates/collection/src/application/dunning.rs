use crate::{DunningCase, DunningPolicy, ManualOverride, NotificationChannel};
use billium_core::{DecimalId, Money, PrefixedUlid, UtcTimestamp};
use serde::{Deserialize, Serialize};

/// Manage versioned dunning cases through the installed command bus.
#[derive(Serialize, Deserialize)]
#[serde(tag = "action", content = "input", rename_all = "snake_case")]
pub enum DunningAction {
    /// Publish an immutable policy version.
    RegisterPolicy(DunningPolicy),
    /// Open a case following the obligation's collection eligibility.
    OpenCase(OpenDunningCase),
    /// Migrate an idle case to a later version in the same family.
    MigratePolicy(MigrateDunningCasePolicy),
    /// Apply a privileged action and publish its audit signal.
    Intervene(ApplyManualIntervention),
    /// Register or retire the recurring scheduling authority.
    RegisterOwner(crate::RecurringOwner),
    /// Authorize the due charge against current debt and consent.
    AuthorizeCharge(AuthorizeDunningCharge),
    /// Reconcile a charge against persisted execution and ledger evidence.
    ReconcileCharge(ReconcileDunningCharge),
    /// Publish due advisory signals once per policy version.
    EvaluateSignals(EvaluateDunningSignals),
}

/// Start collection for an existing ledger obligation.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenDunningCase {
    /// Scoped ledger obligation.
    pub obligation_ref: String,
    /// Immutable policy identifier.
    pub policy_version_ref: PrefixedUlid,
    /// Saved-method mandate and scheduler authority for charge policies.
    #[serde(default)]
    pub collection: Option<crate::DunningCollection>,
}

/// Change the policy of an idle case.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MigrateDunningCasePolicy {
    /// Case identity.
    pub case_ref: PrefixedUlid,
    /// Required case revision.
    pub expected_revision: DecimalId,
    /// Target version in the current policy family.
    pub policy_version_ref: PrefixedUlid,
}

/// Audit evidence and compare-and-set input for an operator override.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApplyManualIntervention {
    /// Case identity.
    pub case_ref: PrefixedUlid,
    /// Required case revision.
    pub expected_revision: DecimalId,
    /// Requested scheduling change.
    pub action: ManualOverride,
    /// Host-defined reason code.
    pub reason: String,
    /// Reference to the host's approval evidence.
    pub evidence_ref: String,
}

/// Process the next due reminder for a case.
pub struct RunDunningStep {
    /// Unique command identifier for the claim transaction.
    pub claim_id: PrefixedUlid,
    /// Unique command identifier for the completion transaction.
    pub completion_id: PrefixedUlid,
    /// Case identity.
    pub case_ref: PrefixedUlid,
    /// Scheduler's as-of instant.
    pub at: UtcTimestamp,
}

/// Stable transport request. A delivery acknowledgement changes scheduling only.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionNotification {
    /// Idempotency identity shared by every attempt for the step.
    pub message_id: PrefixedUlid,
    /// Case identity.
    pub case_ref: PrefixedUlid,
    /// One-based step number.
    pub step_no: u32,
    /// Host template identifier.
    pub template_ref: String,
    /// Host template revision.
    pub template_revision: String,
    /// Transport channel.
    pub channel: NotificationChannel,
    /// Ledger-derived customer identity. The host resolves the address.
    pub recipient_ref: String,
    /// Collectible debt when the message was frozen.
    pub outstanding: Money,
}

/// Read a case and optionally the result of a specific step.
pub struct ReadDunningCase {
    /// Case identity.
    pub case_ref: PrefixedUlid,
    /// Optional step number.
    pub step_no: Option<u32>,
}

/// Scoped scheduling and delivery result.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DunningCaseView {
    /// Current scheduling snapshot.
    pub case: DunningCase,
    /// A step is present once its first lease commits.
    pub step: Option<DunningStep>,
    /// Pending saved-method authorization, retained through restarts.
    pub charge: Option<crate::CollectionAuthorization>,
}

/// Persisted step with the transport outcome, when acknowledged.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DunningStep {
    /// Frozen notification.
    pub message: CollectionNotification,
    /// Delivery acknowledgement time.
    pub delivered_at: Option<UtcTimestamp>,
}

/// Host signals emitted by the reminder lane.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DunningSignal {
    /// The customer receives an action reminder.
    CustomerActionRequired,
    /// An operator changed the schedule.
    ManualIntervention,
    /// Host may apply a grace policy.
    Grace,
    /// Host may restrict access.
    ReadOnly,
    /// Ledger confirmed settlement.
    RenewalSucceeded,
    /// Provider definitively refused the charge.
    RenewalFailed,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// Compare-and-set authorization for a due saved-method step.
pub struct AuthorizeDunningCharge {
    /// Case identity.
    pub case_ref: PrefixedUlid,
    /// Required case revision.
    pub expected_revision: DecimalId,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// Advance only after a persisted definitive execution result.
pub struct ReconcileDunningCharge {
    /// Case identity.
    pub case_ref: PrefixedUlid,
    /// Required case revision.
    pub expected_revision: DecimalId,
    /// Authenticated classification, required only for a persisted decline.
    pub decline_category: Option<crate::DeclineCategory>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// Evaluate advisory access signals without mutating host resources.
pub struct EvaluateDunningSignals {
    /// Case identity.
    pub case_ref: PrefixedUlid,
    /// Evaluation instant, never later than database time.
    pub as_of: UtcTimestamp,
}
