//! Commercial calendars, immutable period quotes and billing occurrence commands.
#![forbid(unsafe_code)]

mod application;
mod domain;
mod ports;

pub use application::{
    PlanChangeCoordinator, PlanChangeRequest, ProrationContext, ServiceTermLedger,
    SubscriptionControlLedger, compare_revision, evaluate_addon_or_next_period, occurrence_ref,
    quote, quote_addon_proration, remaining_calendar_days, validate_outcome,
};
pub use domain::{
    AddonEvaluation, AddonLineInput, AddonLineKind, AddonProrationQuote, AddonProrationRefusal,
    AddonRefusalReason, BoundaryTransition, DelayCompensationInput, DelayCompensationPolicy,
    DelayCompensationQuote, DelayCompensationResolution, PricedAddonLine,
    compare_delay_compensation_rules, evaluate_delay_compensation,
};
pub use domain::{
    Amendment, AmendmentKind, Boundary, BoundaryKind, Calendar, Component, CorrectionOutcome,
    FoldPolicy, Frequency, GapPolicy, NoChargeApproval, NoChargeReason, Occurrence,
    OccurrenceCorrection, OccurrenceOutcome, PeriodQuote, Purpose, ScheduleTerms,
};
pub use domain::{
    ChangeTiming, NormalizedTariffTerms, PLAN_CHANGE_SCHEMA_V1, PlanChangeError, PlanChangeOutcome,
    PlanChangeRecord, PlanChangeStatus, PlanRollbackView, SLOT_APP_ACCOUNTING,
    SLOT_CONF_ENTERPRISE, SLOT_SINGLE_SEAT_ADDON, SeatUsageSnapshot, SnapshotComparison,
    SnapshotVersionAnchor, TARIFFLER_SNAPSHOT_SCHEMA_V1, TariffEdition, TariffSelection,
    TarifflerSnapshotBasis, VALID_SEAT_PACKS, is_valid_trf_rev,
};
pub use domain::{
    ControlOutcome, ControlReceipt, ControlReconciliationView, DisableRenewalRequest,
    FreezeBlocker, FreezeReadinessCheck, FreezeSubscriptionRequest, HistoricalAccessAction,
    RenewalDecision, RenewalDirective, SUBSCRIPTION_CONTROL_SCHEMA_V1, SubscriptionControlError,
    SubscriptionControlInit, SubscriptionControlState, SubscriptionLifecycleState,
};
pub use domain::{
    OrderLineRef, PaymentBasis, PaymentCheck, ProbeEntitlementMode, ProbeStepCheck,
    ReadinessEvidence, ResolvedServicePeriod, SERVICE_TERM_TRANSITION_SCHEMA_V1,
    SERVICE_TERM_TRANSITION_VERSION_V1, ServiceObstacle, ServiceTargetKind, ServiceTermError,
    ServiceTermRecord, ServiceTermStatus, ServiceTermSummary, StartProfile,
    TermShiftAdjustmentRequest, TransitionOutcome, WaitReason,
};
pub use ports::{
    ApplyScheduleRevision, CorrectOccurrenceUsage, EnsureOccurrence, QuotePeriod, ReadOccurrence,
    ReadOccurrenceCorrections, ScheduleCommand,
};
pub use ports::{
    BookSponsoredSlot, ReadCommercialCapabilities, ReadSponsoredSlot, SponsoredSlotBooking,
};
