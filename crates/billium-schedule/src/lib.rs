//! Commercial calendars, immutable period quotes and billing occurrence commands.
#![forbid(unsafe_code)]

mod application;
mod domain;
mod ports;

pub use application::{
    ProrationContext, ServiceTermLedger, compare_revision, evaluate_addon_or_next_period,
    occurrence_ref, quote, quote_addon_proration, remaining_calendar_days, validate_outcome,
};
pub use domain::{
    AddonEvaluation, AddonLineInput, AddonLineKind, AddonProrationQuote, AddonProrationRefusal,
    AddonRefusalReason, BoundaryTransition, PricedAddonLine,
};
pub use domain::{
    Amendment, AmendmentKind, Boundary, BoundaryKind, Calendar, Component, CorrectionOutcome,
    FoldPolicy, Frequency, GapPolicy, NoChargeApproval, NoChargeReason, Occurrence,
    OccurrenceCorrection, OccurrenceOutcome, PeriodQuote, Purpose, ScheduleTerms,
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
