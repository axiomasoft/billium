use billium_core::{ProblemCode, scan_json_strict};
use billium_platform::JsonObject;
use serde::{Deserialize, Serialize};

use crate::FactSchema;

/// The minimum routing fields for authentication and a semantic receipt claim.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FactIdentity {
    /// Required usage wire schema.
    pub schema: FactSchema,
    /// Seller named by the source.
    pub seller_ref: String,
    /// Source authority.
    pub source: String,
    /// Stable source record.
    pub fact_id: String,
    /// I-JSON counter.
    pub revision: i64,
    /// Original source envelope digest.
    pub digest: String,
}

/// Use the workspace RFC 8785 scanner and envelope digest implementation.
pub fn digest(value: &impl Serialize, excluded: &str) -> Result<String, ProblemCode> {
    let json = serde_json::to_vec(value).map_err(|_| ProblemCode::ValidationInvalid)?;
    scan_json_strict(&json)
        .and_then(|document| document.envelope_digest(excluded))
        .map_err(|_| ProblemCode::ValidationInvalid)
}

/// Build the stable receipt returned on both admission and replay.
pub fn fact_receipt(identity: &FactIdentity, environment: &str) -> Result<JsonObject, ProblemCode> {
    let hash = digest(
        &(
            &identity.seller_ref,
            environment,
            &identity.source,
            &identity.fact_id,
            identity.revision,
        ),
        "digest",
    )?;
    let mut body = serde_json::json!({
        "schema": "usage.receipt.v2",
        "result": "accepted",
        "source": identity.source,
        "factId": identity.fact_id,
        "revision": identity.revision,
        "sellerRef": identity.seller_ref,
        "factDigest": identity.digest,
        "receiptRef": hash.replacen("sha256:", "usage:", 1),
    });
    body["digest"] = digest(&body, "digest")?.into();
    JsonObject::encode(&body)
}
