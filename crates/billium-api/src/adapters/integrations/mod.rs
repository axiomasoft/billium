//! HTTP profiles from the packaged module manifest.
use serde::Deserialize;

/// Named host composition from the packaged module manifest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HttpProfile {
    /// External execution with an optional HTTP server.
    #[serde(rename = "embedded-commerz")]
    Embedded,
    /// External execution with a dedicated ledger HTTP server.
    #[default]
    LedgerOnly,
    /// Local execution without HTTP delivery.
    StandaloneBillium,
    /// Server-owned execution.
    RemoteBillium,
}
