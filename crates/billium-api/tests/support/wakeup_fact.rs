use billium_store_pg::{PgStore, TenantScope};
use serde_json::Value;
use std::error::Error;

#[path = "../../../billium-store-pg/tests/support/historical_fact.rs"]
mod historical_fact;

pub(super) async fn seed(store: &PgStore, scope: &TenantScope) -> Result<Vec<u8>, Box<dyn Error>> {
    let vectors: Value = serde_json::from_slice(include_bytes!(
        "../../../../plan/materials/schemas/rfc8785-jcs-and-source-fact-ref-vectors.json"
    ))?;
    let vector = vectors["vectors"]
        .as_array()
        .ok_or("missing vector list")?
        .iter()
        .find(|v| v["vectorId"] == "JCS-FINBRIDGE-SOURCE-FACT-REF-009")
        .ok_or("missing vector 009")?;
    let draft = vector["envelopeWithoutRootDigest"].clone();
    historical_fact::seed(store, scope, draft).await
}
