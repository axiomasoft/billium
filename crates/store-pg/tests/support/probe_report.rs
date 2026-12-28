use serde_json::{Value, json};

// Nearest rank over all completed calls, including time acquiring a connection.
pub(super) fn percentiles(latency: &mut [u128]) -> Value {
    latency.sort_unstable();
    let at = |p: usize| latency[(p * latency.len()).div_ceil(100) - 1];
    json!({"p50_us": at(50), "p95_us": at(95), "p99_us": at(99)})
}

// Publish only a complete report, without replacing an earlier run's evidence.
pub(super) fn publish(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::{fs, io::Write};
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let staging = path.with_added_extension(format!("{}.partial", std::process::id()));
    let mut file = fs::File::create_new(&staging)?;
    let result = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::hard_link(&staging, path));
    let cleanup = fs::remove_file(staging);
    result.and(cleanup)
}
