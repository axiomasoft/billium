use serde::Deserialize;
use std::{collections::BTreeMap, path::PathBuf};

fn default_seller_routes_only() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExportConfig {
    pub subscriber: String,
    pub kid: String,
    pub public_key: String,
    #[serde(default = "default_seller_routes_only")]
    pub seller_routes_only: bool,
    #[serde(default)]
    pub owner_keys: BTreeMap<String, String>,
    pub wakeup_url: Option<String>,
    pub wakeup_ca_pem: Option<PathBuf>,
}
