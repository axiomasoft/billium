use billium_testkit::TestPg19;
use ed25519_dalek::SigningKey;
use serde_json::Value;
use std::error::Error;

mod process;
pub(super) use process::Server;

pub(super) fn start(
    pg: &TestPg19,
    config: &Value,
    server_key: &SigningKey,
) -> Result<(Server, String), Box<dyn Error>> {
    start_at(&pg.admin_url(), config, server_key)
}

pub(super) fn start_at(
    database: &str,
    config: &Value,
    server_key: &SigningKey,
) -> Result<(Server, String), Box<dyn Error>> {
    start_process(database, config, server_key, None)
}

pub(super) fn start_process(
    database: &str,
    config: &Value,
    server_key: &SigningKey,
    image: Option<&str>,
) -> Result<(Server, String), Box<dyn Error>> {
    process::launch(
        std::path::Path::new(env!("CARGO_BIN_EXE_billium-server")),
        database,
        config,
        server_key,
        image,
    )
}
