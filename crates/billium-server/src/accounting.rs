use billium_platform::valid_reference;
use ed25519_dalek::VerifyingKey;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap},
    error::Error,
    path::PathBuf,
};

fn default_seller_routes_only() -> bool {
    true
}

fn valid_kid(kid: &str) -> bool {
    !kid.is_empty() && kid.bytes().all(|b| b.is_ascii_graphic() && b != b';')
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExportConfig {
    pub subscriber: String,
    pub kid: String,
    pub public_key: String,
    #[serde(default)]
    pub additional_keys: BTreeMap<String, String>,
    #[serde(default = "default_seller_routes_only")]
    pub seller_routes_only: bool,
    #[serde(default)]
    pub owner_keys: BTreeMap<String, String>,
    pub wakeup_url: Option<String>,
    pub wakeup_ca_pem: Option<PathBuf>,
}

impl ExportConfig {
    /// Validate subscriber, verifier keys (rejecting weak keys and duplicates),
    /// and `owner_keys` bindings (requiring every `kid` to exist in the verifier map).
    pub(super) fn build_verifier_keys(
        &self,
    ) -> Result<HashMap<String, VerifyingKey>, Box<dyn Error>> {
        if !valid_reference(&self.subscriber) {
            return Err("invalid accounting subscriber reference".into());
        }
        if !valid_kid(&self.kid) {
            return Err("invalid accounting subscriber kid".into());
        }
        let primary = VerifyingKey::from_bytes(&super::key(&self.public_key)?)?;
        if primary.is_weak() {
            return Err("weak accounting subscriber public key".into());
        }
        let mut keys = HashMap::with_capacity(1 + self.additional_keys.len());
        keys.insert(self.kid.clone(), primary);
        for (kid, hex) in &self.additional_keys {
            if !valid_kid(kid) || keys.contains_key(kid) {
                return Err("invalid or duplicate accounting subscriber additional kid".into());
            }
            let vk = VerifyingKey::from_bytes(&super::key(hex)?)?;
            if vk.is_weak() {
                return Err("weak accounting subscriber additional public key".into());
            }
            keys.insert(kid.clone(), vk);
        }
        super::adapters::accounting_compat::validate_owner_keys(&self.owner_keys)?;
        for kid in self.owner_keys.keys() {
            if !keys.contains_key(kid) {
                return Err("owner_keys references an unconfigured verifying kid".into());
            }
        }
        Ok(keys)
    }
}
