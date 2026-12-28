//! Versioned usage intake and source evidence for billing.
#![forbid(unsafe_code)]

mod adapters;
mod application;
mod domain;
mod ports;

pub use adapters::{FactIdentity, digest, fact_receipt};
pub use application::{MetricReducerRegistry, aggregate_content, validate_fact};
pub use domain::*;
pub use ports::*;
