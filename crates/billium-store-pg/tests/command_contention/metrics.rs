use super::{Ledger, Load, Scenario, TestResult, accepted, id, posting, runner};
use billium_core::{PrefixedUlid, ProblemCode};
use billium_ledger::prepare_command;
use billium_ports::CommandBus;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    error::Error,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{sync::Barrier, task::JoinSet, time::timeout};

#[derive(Default)]
struct Samples {
    commits: Vec<u128>,
    replays: Vec<u128>,
    receipts: Vec<(usize, PrefixedUlid, bool, String)>,
    conflicts: Vec<u128>,
}

async fn run_client(
    ledger: Ledger,
    index: usize,
    load: Load,
    start: Arc<Barrier>,
) -> Result<Samples, Box<dyn Error + Send + Sync>> {
    let mut samples = Samples::default();
    start.wait().await;
    let bus = runner(&ledger)?;
    // Equal amounts and identical keys cannot conceal a cross-scope replay.
    let owner = if load.scenario == Scenario::Hot {
        0
    } else {
        index
    };
    let basis = 1 + 2 * u64::try_from(owner)?;
    let debt = PrefixedUlid::from_parts("obl", 0, 0, basis)?;
    let credit = PrefixedUlid::from_parts("crd", 0, 0, basis + 1)?;
    for round in 0..load.rounds {
        let own = round * load.width + index;
        // A fast hot client may win its neighbour's key before that client.
        // Which call committed is intentionally determined by the receipts.
        let other = if load.scenario != Scenario::Hot {
            own
        } else {
            round * load.width + (index + 1) % load.width
        };
        for (step, slot, minor) in [(0, own, 1), (1, other, 1), (2, other, 2)] {
            let key = load.key(slot);
            let seed = u64::try_from(1000 + 3 * own + step)?;
            let candidate = id(seed)?;
            let cmd = prepare_command(candidate.clone(), &posting(&key, minor)?)?;
            let before = Instant::now();
            let result = timeout(
                Duration::from_secs(10),
                bus.dispatch(&ledger.ctx, &key, cmd),
            )
            .await
            .map_err(|_| format!("timeout at client {index}, round {round}, key {key}"))?;
            let latency = before.elapsed().as_micros();
            if minor == 2 {
                assert_eq!(
                    result.err().map(|p| p.code()),
                    Some(ProblemCode::IdempotencyConflict)
                );
                samples.conflicts.push(latency);
            } else {
                let receipt = result
                    .map_err(|p| format!("client {index}, round {round}, key {key}: {p:?}"))?;
                let body: Value = accepted(&receipt)?.decode()?;
                assert_eq!(body["receipt_ref"], format!("allocation:{key}"));
                assert_eq!(body["obligation_id"], debt.as_str());
                assert_eq!(body["customer_credit_id"], credit.as_str());
                assert_eq!(body["amount_minor"], "1");
                assert_eq!(receipt.id != candidate, receipt.replayed);
                if receipt.replayed {
                    samples.replays.push(latency);
                } else {
                    samples.commits.push(latency);
                }
                samples.receipts.push((
                    slot,
                    receipt.id,
                    receipt.replayed,
                    receipt.result.canonical()?,
                ));
            }
        }
    }
    Ok(samples)
}

pub(super) async fn measure(
    clients: Vec<Ledger>,
    load: Load,
) -> TestResult<(Value, billium_store_pg::StoreMetricsSnapshot)> {
    let before: Vec<_> = clients.iter().map(|c| c.store.metrics()).collect();
    let stores: Vec<_> = clients.iter().map(|c| c.store.clone()).collect();
    let start = Arc::new(Barrier::new(load.width + 1));
    let mut tasks = JoinSet::new();
    for (index, ledger) in clients.into_iter().enumerate() {
        tasks.spawn(run_client(ledger, index, load, start.clone()));
    }
    let started = Instant::now();
    start.wait().await;
    let mut results = Vec::new();
    while let Some(result) = tasks.join_next().await {
        results.push(result?.map_err(|err| err.to_string())?);
    }
    let elapsed = started.elapsed().as_micros();
    let mut delta = billium_store_pg::StoreMetricsSnapshot::default();
    for (index, (store, prior)) in stores.iter().zip(before).enumerate() {
        // Tenants share one PgStore across all clients; count that pool once.
        if load.scenario == Scenario::Tenants && index > 0 {
            continue;
        }
        let now = store.metrics();
        delta.pool_acquire_count += now
            .pool_acquire_count
            .saturating_sub(prior.pool_acquire_count);
        delta.pool_acquire_wait_us += now
            .pool_acquire_wait_us
            .saturating_sub(prior.pool_acquire_wait_us);
        delta.pool_acquire_max_us = delta.pool_acquire_max_us.max(now.pool_acquire_max_us);
        delta.pool_acquire_timeouts += now
            .pool_acquire_timeouts
            .saturating_sub(prior.pool_acquire_timeouts);
        delta.lock_timeouts += now.lock_timeouts.saturating_sub(prior.lock_timeouts);
        delta.deadlocks += now.deadlocks.saturating_sub(prior.deadlocks);
        delta.statement_timeouts += now
            .statement_timeouts
            .saturating_sub(prior.statement_timeouts);
        delta.serialization_failures += now
            .serialization_failures
            .saturating_sub(prior.serialization_failures);
    }
    let mut totals = Samples::default();
    let mut receipts = HashMap::new();
    for samples in results {
        totals.commits.extend(samples.commits);
        totals.replays.extend(samples.replays);
        totals.conflicts.extend(samples.conflicts);
        for (slot, receipt, replay, body) in samples.receipts {
            if let Some((prior, was_replay, original)) = receipts.remove(&slot) {
                assert_eq!(receipt, prior, "two receipts for slot {slot}");
                assert_eq!(body, original, "divergent receipt body for slot {slot}");
                assert_ne!(replay, was_replay, "expected one commit for slot {slot}");
            } else {
                receipts.insert(slot, (receipt, replay, body));
            }
        }
    }
    let n = load.width * load.rounds;
    assert!(receipts.is_empty(), "some commands had no matching replay");
    assert_eq!(totals.commits.len(), n);
    assert_eq!(totals.replays.len(), n);
    assert_eq!(totals.conflicts.len(), n);
    let mut all = [&totals.commits[..], &totals.replays, &totals.conflicts].concat();
    let mut report = percentiles(&mut all);
    report["scenario"] = json!(load.scenario);
    report["width"] = json!(load.width);
    report["rounds"] = json!(load.rounds);
    report["operations"] = json!(all.len());
    report["committed"] = json!(totals.commits.len());
    report["replays"] = json!(totals.replays.len());
    report["conflicts"] = json!(totals.conflicts.len());
    report["elapsed_us"] = json!(elapsed);
    report["by_outcome"] = json!({
        "committed": percentiles(&mut totals.commits),
        "replays": percentiles(&mut totals.replays),
        "conflicts": percentiles(&mut totals.conflicts),
    });
    Ok((report, delta))
}

// Nearest rank over all completed calls, including time acquiring a connection.
fn percentiles(latency: &mut [u128]) -> Value {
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
