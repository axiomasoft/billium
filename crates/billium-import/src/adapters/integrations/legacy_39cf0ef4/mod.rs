//! Direct recovery from the 39cf0ef4 snapshot. Never mint replacement tokens.
mod receipt_synthesizer;
mod schema_classifier;

pub use receipt_synthesizer::{AcceptanceToken, LookupRow, ReceiptSource, Scope, synthesize};
pub use schema_classifier::{Change, Migration, classify_and_backfill};

/// Hash profile retained on verified historical rows.
pub const PROFILE: &str = "2027-01-legacy-39cf0ef4";
/// Original schema identity, independent of the current writer.
pub const SCHEMA_HASH: &str =
    "sha256:1795bcd7665d30de73b9591f42dd016f163f29e57a017072ad3829e4516fb8de";
