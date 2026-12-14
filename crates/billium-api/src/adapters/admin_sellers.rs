use super::envelope_v2_auth::{Envelope, Result};
use billium_store_pg::{
    MultiSellerScope,
    multiseller::{Administration, ReservedRequest},
};
use serde_json::{Value, json};

pub(super) async fn administer(
    registry: ReservedRequest<'_>,
    scope: MultiSellerScope,
    e: &Envelope,
    body: Value,
) -> Result<Value> {
    let list = |name: &str, defaults: &[&str]| -> Result<Vec<String>> {
        let values: Vec<String> = match body.get(name) {
            Some(value) => {
                serde_json::from_value(value.clone()).map_err(|_| (400, "invalid_grants"))?
            }
            None => defaults.iter().map(|s| s.to_string()).collect(),
        };
        if values
            .iter()
            .any(|v| v.is_empty() || v.len() > 128 || v.contains('\0'))
        {
            return Err((400, "invalid_grants").into());
        }
        Ok(values)
    };
    let command = match e.path.as_str() {
        "/billium/v1/admin/sellers/register" => Administration::Register {
            modules: list("enabledModules", &["platform", "ledger"])?,
            units: list("supportedUnits", &["credit"])?,
        },
        "/billium/v1/admin/sellers/suspend" => Administration::Suspend,
        "/billium/v1/admin/sellers/bump-epoch" => Administration::BumpEpoch,
        _ => return Err((404, "unknown_operation").into()),
    };
    let (epoch, seq) = registry
        .administer(&scope, e.authority_epoch, command, &e.body_sha256)
        .await?;
    Ok(json!({"seller_ref":e.seller_ref,"authority_epoch":epoch,"journal_seq":seq.to_string()}))
}
