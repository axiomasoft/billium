use billium_core::{ProblemCode, UtcTimestamp, decimal_i64};
use billium_ledger::valid_digest;
use serde::{Deserialize, Serialize};

use super::{ChangeTiming, PlanChangeError};

/// Allowed seat pack sizes matching Tariffler's 1C-class commercial catalog.
pub const VALID_SEAT_PACKS: [u32; 7] = [1, 5, 10, 20, 50, 100, 300];

/// Single-seat cloud/dev add-on slot identifier.
pub const SLOT_SINGLE_SEAT_ADDON: &str = "addon:seat_single";

/// Reserved edition slot for Enterprise / Trial 30d.
pub const SLOT_CONF_ENTERPRISE: &str = "conf:enterprise";

/// Base accounting application slot.
pub const SLOT_APP_ACCOUNTING: &str = "app:accounting";

/// Expected Tariffler S04 snapshot schema identifier.
pub const TARIFFLER_SNAPSHOT_SCHEMA_V1: &str = "entitlement.snapshot.v1";

/// Commercial edition ladder aligned with `Tariff1c`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TariffEdition {
    /// Entry 30-day full trial (outside paid ladder).
    Trial30d,
    /// Permanent sandbox demo (outside paid ladder).
    DemoForever,
    /// Solo paid edition (strictly 1 seat, 1 org).
    Base,
    /// Team paid edition (up to 10 orgs, multi-seat packs allowed).
    Prof,
    /// Enterprise paid edition (unlimited orgs, multi-seat packs allowed).
    Enterprise,
}

impl TariffEdition {
    /// Paid ladder rank matching `Tariff1c::EDITIONS` (`0` for non-paid entry modes).
    pub const fn rank(self) -> u8 {
        match self {
            Self::Trial30d | Self::DemoForever => 0,
            Self::Base => 1,
            Self::Prof => 2,
            Self::Enterprise => 3,
        }
    }

    /// Maximum active organizations (`None` means unlimited).
    pub const fn max_active_orgs(self) -> Option<u32> {
        match self {
            Self::Base | Self::DemoForever => Some(1),
            Self::Prof => Some(10),
            Self::Enterprise | Self::Trial30d => None,
        }
    }

    /// Whether multi-seat packs (`> 1`) are allowed for this edition.
    pub const fn allows_multi_seat(self) -> bool {
        matches!(self, Self::Prof | Self::Enterprise | Self::Trial30d)
    }

    /// Canonical wire name matching `Tariff1c`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trial30d => "trial_30d",
            Self::DemoForever => "demo_forever",
            Self::Base => "base",
            Self::Prof => "prof",
            Self::Enterprise => "enterprise",
        }
    }

    /// True when the edition is on the paid commercial ladder.
    pub const fn is_paid(self) -> bool {
        self.rank() > 0
    }
}

/// Validated catalog tariff selection mirrored from `Tariff1c`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TariffSelection {
    /// Selected edition.
    pub edition: TariffEdition,
    /// Seat pack size (must be in [`VALID_SEAT_PACKS`]).
    pub seat_pack: u32,
    /// Additional orthogonal active slots (normalized, deduplicated).
    pub addons: Vec<String>,
    /// True when running in cloud or dev contour (permits `addon:seat_single` with pack 1).
    pub cloud_or_dev: bool,
}

impl TariffSelection {
    /// Validate invariants matching `Tariff1c::__construct`.
    pub fn validate(&self) -> Result<NormalizedTariffTerms, PlanChangeError> {
        if !VALID_SEAT_PACKS.contains(&self.seat_pack) {
            return Err(PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "invalid_seat_pack",
                format!(
                    "seat_pack {} is not in allowed catalog packs",
                    self.seat_pack
                ),
            ));
        }
        let mut trimmed: Vec<String> = self
            .addons
            .iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let single_count = trimmed
            .iter()
            .filter(|s| s.as_str() == SLOT_SINGLE_SEAT_ADDON)
            .count();
        if single_count > 0 && (self.seat_pack != 1 || !self.cloud_or_dev || single_count != 1) {
            return Err(PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "invalid_single_seat",
                "addon:seat_single requires seat_pack=1, cloud_or_dev=true, and cardinality 1",
            ));
        }
        let seats = self.seat_pack + u32::from(single_count == 1);
        if !self.edition.allows_multi_seat() && seats != 1 {
            return Err(PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "single_seat_only",
                format!(
                    "edition {} allows strictly 1 seat, got {seats}",
                    self.edition.as_str()
                ),
            ));
        }
        if self.edition == TariffEdition::DemoForever && !trimmed.is_empty() {
            return Err(PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "demo_sandbox_only",
                "demo_forever does not allow add-on slots",
            ));
        }
        if trimmed.iter().any(|s| s == SLOT_CONF_ENTERPRISE) {
            return Err(PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "edition_slot_reserved",
                "conf:enterprise is reserved by edition selection",
            ));
        }
        trimmed.push(SLOT_APP_ACCOUNTING.into());
        if matches!(
            self.edition,
            TariffEdition::Enterprise | TariffEdition::Trial30d
        ) {
            trimmed.push(SLOT_CONF_ENTERPRISE.into());
        }
        if self.edition == TariffEdition::Trial30d {
            trimmed.push("addon:ai_subscription".into());
        }
        trimmed.sort();
        trimmed.dedup();
        Ok(NormalizedTariffTerms {
            edition: self.edition,
            seat_pack: self.seat_pack,
            max_concurrent_seats: seats,
            max_active_orgs: self.edition.max_active_orgs(),
            active_slots: trimmed,
        })
    }

    /// Evaluate timing against `next` selection (`EffectiveImmediately` vs `PENDING_EOP`).
    pub fn classify_change(
        &self,
        next: &Self,
        now: UtcTimestamp,
        period_end: UtcTimestamp,
    ) -> Result<(ChangeTiming, UtcTimestamp), PlanChangeError> {
        let current_terms = self.validate()?;
        let next_terms = next.validate()?;
        if period_end.inner().as_microsecond() <= now.inner().as_microsecond() {
            return Err(PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "period_already_ended",
                "cannot schedule plan change after active period has already ended",
            ));
        }
        let slot_removed = current_terms
            .active_slots
            .iter()
            .any(|s| s != SLOT_SINGLE_SEAT_ADDON && !next_terms.active_slots.contains(s));
        let defer = self.edition.is_paid()
            && (next.edition.rank() < self.edition.rank()
                || next_terms.max_concurrent_seats < current_terms.max_concurrent_seats
                || slot_removed);
        if defer {
            Ok((ChangeTiming::PendingEndOfPeriod, period_end))
        } else {
            Ok((ChangeTiming::EffectiveImmediately, now))
        }
    }
}

/// Validated effective quotas and normalized slot list derived from [`TariffSelection`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NormalizedTariffTerms {
    /// Edition identifier.
    pub edition: TariffEdition,
    /// Catalog seat pack size.
    pub seat_pack: u32,
    /// Effective concurrent seat cap.
    pub max_concurrent_seats: u32,
    /// Maximum active organizations (`None` = unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_active_orgs: Option<u32>,
    /// Sorted unique active slots.
    pub active_slots: Vec<String>,
}

/// Verified S04 snapshot version anchor using `trf_rev_<ULID>` wire IDs.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SnapshotVersionAnchor {
    /// Tariffler revision wire ID (`trf_rev_<26-char ULID>`).
    pub snapshot_rev_ref: String,
    /// Schema identifier (`entitlement.snapshot.v1`).
    pub schema: String,
    /// Monotonic policy epoch (`>= 1`).
    #[serde(with = "decimal_i64")]
    pub policy_epoch: i64,
    /// Edition encoded in the snapshot payload.
    pub edition: TariffEdition,
    /// Concurrent seat limit encoded in the snapshot payload.
    pub max_concurrent_seats: u32,
    /// Policy content digest (`sha256:<64 hex>`).
    pub policy_content_sha256: String,
    /// UTC timestamp from which the snapshot is valid.
    pub valid_from: UtcTimestamp,
}

impl SnapshotVersionAnchor {
    /// Validate S04 wire identifier format (`trf_rev_<ULID>`), schema, epoch, and digest.
    pub fn validate(&self) -> Result<(), PlanChangeError> {
        if !is_valid_trf_rev(&self.snapshot_rev_ref) {
            return Err(PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "invalid_snapshot_rev_ref",
                "snapshot_rev_ref must match trf_rev_<ULID> (raw UUID rejected)",
            ));
        }
        if self.schema != TARIFFLER_SNAPSHOT_SCHEMA_V1 {
            return Err(PlanChangeError::new(
                ProblemCode::SchemaUnsupported,
                "snapshot_schema_unsupported",
                format!("unsupported snapshot schema: {}", self.schema),
            ));
        }
        if self.policy_epoch < 1 || self.max_concurrent_seats < 1 {
            return Err(PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "invalid_snapshot_bounds",
                "policy_epoch and max_concurrent_seats must be >= 1",
            ));
        }
        if !valid_digest(&self.policy_content_sha256) {
            return Err(PlanChangeError::new(
                ProblemCode::ValidationInvalid,
                "invalid_snapshot_digest",
                "policy_content_sha256 must be a valid sha256 digest",
            ));
        }
        Ok(())
    }
}

/// Strictly validate `trf_rev_` followed by a 26-char Crockford Base32 ULID.
pub fn is_valid_trf_rev(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("trf_rev_") else {
        return false;
    };
    let bytes = rest.as_bytes();
    if bytes.len() != 26 || !(b'0'..=b'7').contains(&bytes[0]) {
        return false;
    }
    bytes.iter().all(|b| {
        b.is_ascii_digit() || (b.is_ascii_uppercase() && !matches!(b, b'I' | b'L' | b'O' | b'U'))
    })
}
