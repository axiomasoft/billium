use billium_core::{PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_platform::JsonObject;
use serde::{Deserialize, Serialize};

/// Delete one orphan with an explicit retention cutoff. Repeat with a new command key after failure.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CleanupDocumentBlob {
    /// Scope-bound blob identity.
    pub blob_ref: PrefixedUlid,
    /// Injected instant at which retention must have elapsed.
    pub as_of: UtcTimestamp,
}

/// Outcome of an idempotent storage cleanup attempt.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentBlobCleanup {
    /// Scope-bound blob identity.
    pub blob_ref: PrefixedUlid,
    /// True only after storage confirms deletion or prior absence.
    pub deleted: bool,
}

/// Validate both requested and renderer-reported resources without network access.
pub fn validate_render_assets(assets: &[String]) -> Result<(), ProblemCode> {
    if assets.len() > 100
        || assets.iter().any(|asset| {
            !asset.starts_with("asset://")
                || asset.len() <= 8
                || asset.len() > 2048
                || asset.contains("..")
                || asset.contains(['%', '\\'])
                || asset.chars().any(char::is_control)
        })
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    Ok(())
}

/// Diagnostics are untrusted host text: preserve keys, never persist their values.
pub fn redact_render_diagnostics(diagnostics: &JsonObject) -> Result<JsonObject, ProblemCode> {
    let values: std::collections::BTreeMap<String, serde::de::IgnoredAny> = diagnostics.decode()?;
    let redacted: std::collections::BTreeMap<String, String> = values
        .keys()
        .map(|key| (key.clone(), "[REDACTED]".into()))
        .collect();
    JsonObject::encode(&redacted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_list_and_diagnostic_secrets() -> Result<(), ProblemCode> {
        validate_render_assets(&["asset://brand/logo.png".into()])?;
        for asset in [
            "https://evil/logo?token=secret",
            "asset://../key",
            "asset://%2e/key",
        ] {
            assert_eq!(
                validate_render_assets(&[asset.into()]),
                Err(ProblemCode::ValidationInvalid)
            );
        }
        let value = JsonObject::parse(br#"{"authorization":"Bearer secret","signedLink":"asset://a?sig=secret","nested":{"token":"secret"}}"#)?;
        let redacted = redact_render_diagnostics(&value)?.canonical()?;
        assert!(!redacted.contains("secret"));
        assert!(redacted.contains("[REDACTED]"));
        Ok(())
    }
}
