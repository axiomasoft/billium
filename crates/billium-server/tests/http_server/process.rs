use ed25519_dalek::SigningKey;
use serde_json::Value;
use std::{
    error::Error,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};

pub(crate) struct Server(pub(crate) Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) fn launch(
    binary: &std::path::Path,
    database: &str,
    config: &Value,
    server_key: &SigningKey,
    image: Option<&str>,
) -> Result<(Server, String), Box<dyn Error>> {
    let file = tempfile::NamedTempFile::new()?;
    std::fs::write(file.path(), config.to_string())?;
    let mut url = reqwest::Url::parse(database)?;
    url.set_username("billium_app")
        .map_err(|_| "invalid PG URL")?;
    url.set_password(Some("fixture"))
        .map_err(|_| "invalid PG URL")?;
    let mut command = if let Some(image) = image {
        // Linux CI shares the testkit loopback listener. Only the test grant,
        // with public keys, is mounted. Docker forwards SIGTERM to the entrypoint.
        let mut permissions = file.as_file().metadata()?.permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            permissions.set_mode(0o444);
        }
        file.as_file().set_permissions(permissions)?;
        let mut launch = Command::new("docker");
        launch
            .args([
                "run",
                "--rm",
                "--read-only",
                "--network=host",
                "--cap-drop=ALL",
                "--name",
                image,
                "-e",
                "DATABASE_URL",
                "-e",
                "BILLIUM_SIGNING_SEED",
                "-e",
                "BILLIUM_HOST_CONFIG=/host.json",
                "--mount",
            ])
            .arg(format!(
                "type=bind,source={},target=/host.json,readonly",
                file.path().display()
            ))
            .arg(image);
        launch
    } else {
        Command::new(binary)
    };
    command
        .env_remove("BILLIUM_DATABASE_URL_FILE")
        .env_remove("BILLIUM_SIGNING_SEED_FILE")
        .env("DATABASE_URL", url.as_str())
        .env("BILLIUM_HOST_CONFIG", file.path())
        .env("BILLIUM_SIGNING_SEED", hex::encode(server_key.to_bytes()))
        .stdout(Stdio::piped());
    if config["seller_routing"]["mode"] == "dynamic_installation" {
        url.set_username("billium_relay")
            .map_err(|_| "invalid relay URL")?;
        command
            .env("BILLIUM_RELAY_DATABASE_URL", url.as_str())
            .stderr(Stdio::piped());
    }
    let mut server = Server(command.spawn()?);
    let mut addr = String::new();
    BufReader::new(server.0.stdout.take().ok_or("missing listener address")?)
        .read_line(&mut addr)?;
    let address = addr.trim().parse::<std::net::SocketAddr>()?;
    let origin = format!("http://{address}");
    Ok((server, origin))
}
