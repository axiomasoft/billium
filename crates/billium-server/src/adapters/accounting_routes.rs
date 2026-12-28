//! Per-installation observation and retirement gate for historical accounting route aliases.
use billium_core::{ProblemCode, UtcTimestamp};
use billium_store_pg::TenantScope;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

/// The three retired historical accounting paths tracked prior to profile switch.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacyRoute {
    /// Historical facts pull endpoint (`GET /api/v1/aifina/facts`).
    Facts,
    /// Historical balance reconciliation endpoint (`GET /api/v1/aifina/reconciliation/account-62`).
    Balance,
    /// Historical cursor acknowledgement endpoint (`POST /api/v1/aifina/cursors/ack`).
    CursorAck,
}

impl LegacyRoute {
    /// All three historical accounting routes monitored before retirement.
    pub const ALL: [Self; 3] = [Self::Facts, Self::Balance, Self::CursorAck];

    /// HTTP method associated with this historical route.
    pub const fn method(self) -> &'static str {
        match self {
            Self::Facts | Self::Balance => "GET",
            Self::CursorAck => "POST",
        }
    }

    /// Canonical path of this historical route.
    pub const fn path(self) -> &'static str {
        match self {
            Self::Facts => "/api/v1/aifina/facts",
            Self::Balance => "/api/v1/aifina/reconciliation/account-62",
            Self::CursorAck => "/api/v1/aifina/cursors/ack",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Facts => 0,
            Self::Balance => 1,
            Self::CursorAck => 2,
        }
    }

    /// Match an incoming HTTP method and path against the three historical routes.
    pub fn from_request(method: &str, path: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|route| route.method() == method && route.path() == path)
    }
}

/// Scope identity for one monitored installation subscription boundary.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationKey {
    /// Tenant identifier.
    pub tenant: String,
    /// Installation identifier.
    pub installation: String,
    /// Seller identifier.
    pub seller: String,
    /// Environment identifier.
    pub environment: String,
}

impl InstallationKey {
    /// Build an installation key from a validated [`TenantScope`].
    pub fn from_scope(scope: &TenantScope) -> Self {
        let (tenant, installation, seller, environment) = scope.parts();
        Self {
            tenant: tenant.to_owned(),
            installation: installation.to_owned(),
            seller: seller.to_owned(),
            environment: environment.to_owned(),
        }
    }
}

/// Agreed inclusive UTC observation interval `[start, end]`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ObservationWindow {
    /// Start instant of the agreed monitoring interval (UTC `Z`).
    pub start: UtcTimestamp,
    /// End instant of the agreed monitoring interval (UTC `Z`).
    pub end: UtcTimestamp,
}

impl ObservationWindow {
    /// Validate and construct an agreed interval with `end > start`.
    pub fn new(start: UtcTimestamp, end: UtcTimestamp) -> Result<Self, ProblemCode> {
        if end.inner() <= start.inner() {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(Self { start, end })
    }

    /// Check whether `instant` lies within `[start, end]`.
    pub fn contains(&self, instant: UtcTimestamp) -> bool {
        instant.inner() >= self.start.inner() && instant.inner() <= self.end.inner()
    }
}

/// Reason why disabling legacy accounting routes is blocked.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetirementBlockReason {
    /// At least one call to a historical route was observed in the interval.
    LegacyRouteObserved,
    /// The agreed observation interval has not yet elapsed.
    WindowIncomplete,
    /// Zero installations were registered, or at least one was not confirmed updated.
    UnconfirmedInstallation,
}

/// Per-installation detail attached to a blocked retirement decision.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockingInstallation {
    /// Installation identity.
    pub installation: InstallationKey,
    /// Whether the installation has been confirmed updated to seller routes.
    pub confirmed_updated: bool,
    /// Per-route call counts ordered as `[facts, balance, cursor_ack]`.
    pub route_counts: [String; 3],
    /// Total observed calls across all three historical routes.
    pub total_calls: String,
}

/// Result of evaluating whether `seller_routes_only` may be enabled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetirementDecision {
    /// Safe to switch to `seller_routes_only = true`.
    Allowed {
        /// Resulting route profile flag (`true`).
        seller_routes_only: bool,
        /// Agreed interval evaluated.
        window: ObservationWindow,
        /// Number of registered installations confirmed updated with zero calls.
        installations_checked: usize,
        /// Number of historical routes checked (always 3).
        routes_checked: usize,
    },
    /// Switching is blocked; retain compatibility profile until resolved.
    Blocked {
        /// Resulting route profile flag (`false`).
        seller_routes_only: bool,
        /// Primary blocking reason.
        reason: RetirementBlockReason,
        /// Agreed interval evaluated.
        window: ObservationWindow,
        /// Installations responsible for blocking the switch.
        blocking: Vec<BlockingInstallation>,
    },
}

struct MonitorState {
    window: Option<ObservationWindow>,
    installations: BTreeSet<InstallationKey>,
    confirmed_updated: BTreeSet<InstallationKey>,
    counts: BTreeMap<InstallationKey, [u64; 3]>,
    last_seen: Option<UtcTimestamp>,
}

/// Thread-safe per-installation call collector for the three historical accounting routes.
#[derive(Clone)]
pub struct LegacyRouteMonitor {
    inner: Arc<Mutex<MonitorState>>,
}

impl LegacyRouteMonitor {
    /// Create a monitor bound to an explicit agreed observation interval.
    pub fn new(window: ObservationWindow) -> Self {
        Self {
            inner: Arc::new(Mutex::new(MonitorState {
                window: Some(window),
                installations: BTreeSet::new(),
                confirmed_updated: BTreeSet::new(),
                counts: BTreeMap::new(),
                last_seen: None,
            })),
        }
    }

    /// Create an open-ended runtime monitor (used when no finite cutover window is configured).
    pub fn open() -> Self {
        Self {
            inner: Arc::new(Mutex::new(MonitorState {
                window: None,
                installations: BTreeSet::new(),
                confirmed_updated: BTreeSet::new(),
                counts: BTreeMap::new(),
                last_seen: None,
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MonitorState> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Register an installation expected to be checked during the observation interval.
    pub fn register_installation(&self, installation: InstallationKey) {
        let mut state = self.lock();
        state.counts.entry(installation.clone()).or_insert([0; 3]);
        state.installations.insert(installation);
    }

    /// Mark an installation as confirmed updated to canonical seller routes.
    pub fn confirm_updated(&self, installation: InstallationKey) {
        let mut state = self.lock();
        state.counts.entry(installation.clone()).or_insert([0; 3]);
        state.installations.insert(installation.clone());
        state.confirmed_updated.insert(installation);
    }

    /// Record one call to a historical route by an installation at a UTC timestamp.
    pub fn record_call(
        &self,
        installation: &InstallationKey,
        route: LegacyRoute,
        at: UtcTimestamp,
    ) -> Result<(), ProblemCode> {
        let mut state = self.lock();
        if let Some(window) = state.window
            && !window.contains(at)
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        state.installations.insert(installation.clone());
        let entry = state.counts.entry(installation.clone()).or_insert([0; 3]);
        entry[route.index()] = entry[route.index()].saturating_add(1);
        state.last_seen = match state.last_seen {
            Some(prev) if prev.inner() >= at.inner() => Some(prev),
            _ => Some(at),
        };
        Ok(())
    }

    /// Return the recorded call count for one installation and historical route.
    pub fn count(&self, installation: &InstallationKey, route: LegacyRoute) -> u64 {
        let state = self.lock();
        state
            .counts
            .get(installation)
            .map_or(0, |counts| counts[route.index()])
    }

    /// Return the total number of observed calls across all installations and routes.
    pub fn total_calls(&self) -> u64 {
        let state = self.lock();
        state
            .counts
            .values()
            .flat_map(|counts| counts.iter().copied())
            .fold(0_u64, u64::saturating_add)
    }

    /// Return the latest observed UTC timestamp, if any call was recorded.
    pub fn last_seen(&self) -> Option<UtcTimestamp> {
        self.lock().last_seen
    }

    /// Evaluate whether retiring the three historical routes is allowed at `as_of`.
    /// Requires a finite window that has elapsed, at least one registered installation,
    /// confirmation that every registered installation is updated, and zero observed calls.
    pub fn evaluate_retirement(
        &self,
        as_of: UtcTimestamp,
    ) -> Result<RetirementDecision, ProblemCode> {
        let state = self.lock();
        let window = state.window.ok_or(ProblemCode::ValidationInvalid)?;
        let observed: Vec<BlockingInstallation> = state
            .installations
            .iter()
            .filter_map(|inst| {
                let counts = state.counts.get(inst).copied().unwrap_or([0; 3]);
                let total = counts.iter().copied().fold(0_u64, u64::saturating_add);
                (total > 0).then(|| BlockingInstallation {
                    installation: inst.clone(),
                    confirmed_updated: state.confirmed_updated.contains(inst),
                    route_counts: counts.map(|c| c.to_string()),
                    total_calls: total.to_string(),
                })
            })
            .collect();
        if !observed.is_empty() {
            return Ok(RetirementDecision::Blocked {
                seller_routes_only: false,
                reason: RetirementBlockReason::LegacyRouteObserved,
                window,
                blocking: observed,
            });
        }
        if as_of.inner() < window.end.inner() {
            return Ok(RetirementDecision::Blocked {
                seller_routes_only: false,
                reason: RetirementBlockReason::WindowIncomplete,
                window,
                blocking: Vec::new(),
            });
        }
        if state.installations.is_empty() {
            return Ok(RetirementDecision::Blocked {
                seller_routes_only: false,
                reason: RetirementBlockReason::UnconfirmedInstallation,
                window,
                blocking: Vec::new(),
            });
        }
        let unconfirmed: Vec<BlockingInstallation> = state
            .installations
            .iter()
            .filter(|inst| !state.confirmed_updated.contains(*inst))
            .map(|inst| BlockingInstallation {
                installation: inst.clone(),
                confirmed_updated: false,
                route_counts: ["0".into(), "0".into(), "0".into()],
                total_calls: "0".into(),
            })
            .collect();
        if !unconfirmed.is_empty() {
            return Ok(RetirementDecision::Blocked {
                seller_routes_only: false,
                reason: RetirementBlockReason::UnconfirmedInstallation,
                window,
                blocking: unconfirmed,
            });
        }
        Ok(RetirementDecision::Allowed {
            seller_routes_only: true,
            window,
            installations_checked: state.installations.len(),
            routes_checked: LegacyRoute::ALL.len(),
        })
    }
}

#[cfg(test)]
#[path = "accounting_routes_tests.rs"]
mod accounting_routes_tests;
