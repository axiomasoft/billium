//! One grant supplies both ends of a local Laravel connection.
use billium_store_pg::TenantScope;
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};

const CLIENT: &str = "client";
const SERVER: &str = "server";

pub(crate) fn config(scope: &TenantScope, client: &SigningKey) -> Value {
    let (tenant, installation, seller, environment) = scope.parts();
    json!({
        "listen":"127.0.0.1:0","profile":"ledger-only","schema":"billing_test","tenant":tenant,
        "installation":installation,"seller":seller,"environment":environment,"client_kid":CLIENT,
        "client_key":hex::encode(client.verifying_key().as_bytes()),"server_kid":SERVER,
        "source":"embedded-commerz","lineage":"L1","partition":"part-1","owner_session_ref":"owner-1",
        "deployment_generation":1,"attachment_generation":1,"authority_epoch":1,"epoch":1,
        "certificate":"certificate:1","expires_at":"2099-12-01T00:00:00Z"
    })
}

pub(crate) fn client_env(
    scope: &TenantScope,
    origin: &str,
    client: &SigningKey,
    server: &SigningKey,
) -> [(&'static str, String); 9] {
    let (tenant, installation, seller, environment) = scope.parts();
    [
        ("BILLIUM_ORIGIN", origin.into()),
        ("BILLIUM_TENANT_ID", tenant.into()),
        ("BILLIUM_INSTALLATION_REF", installation.into()),
        ("BILLIUM_ENVIRONMENT", environment.into()),
        ("BILLIUM_SELLER_REF", seller.into()),
        ("BILLIUM_CLIENT_KID", CLIENT.into()),
        ("BILLIUM_CLIENT_SEED", hex::encode(client.to_bytes())),
        ("BILLIUM_SERVER_KID", SERVER.into()),
        (
            "BILLIUM_SERVER_PUBLIC_KEY",
            hex::encode(server.verifying_key().as_bytes()),
        ),
    ]
}
