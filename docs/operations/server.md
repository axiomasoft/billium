# Billium server operations

## Build and configure

```sh
cargo build --locked --release -p billium-server
cargo build --locked --release -p billium-server --features remote
BILLIUM_HOST_CONFIG=/etc/billium/host.json billium-server --check-config
```

The default build starts `ledger-only` or `embedded-commerz`. PostgreSQL backs the signed ledger API. Set individual flags under `host_operations` to mount the commercial, receivable or document routes. Configure `history_import` or `accounting_subscriber` to mount the corresponding signed routes. The default build excludes the HTTP worker transport and all provider adapters. The `standalone-billium` profile has embedded delivery.

The `remote` build also accepts `"profile": "remote-billium"`. It mounts only the selected interfaces and excludes external payment observation intake. Outgoing payments default to disabled and readiness reports `billium.server.outgoing_disabled`. To enable execution, set `outgoing_payments` to `true` and configure `host_spi.payment` with a writer-admission endpoint, namespace, active driver and signed driver registry. The server mounts `/billium/v1/sellers/{sellerRef}/execution-commands` and checks the execution module in readiness. Each reservation still requires a valid writer lease; driver configuration alone does not grant financial authority. A payment SPI with outgoing payments disabled is rejected in the remote profile. Legacy payment routes are advertised only when their own adapters are bound.

- Set `accounting_subscriber.seller_routes_only` to `true` for new deployments. This publishes only the signed `/billium/v1/sellers/{sellerRef}/accounting/...` routes. Existing configurations default to `false` and also expose the three compatibility paths. Embedded Rust hosts can mount `seller_accounting_router` directly. A signed GET includes its original path and query, so migrate callers before turning off the aliases.
- Set `accounting_subscriber.wakeup_url` to enable signed FinBridge wakeup hints. HTTPS requires `wakeup_ca_pem`. HTTP is restricted to loopback. A wakeup is a retryable hint. Pull and ack own the durable cursor.
- Configure `host_spi.collection` with `namespace`, `manage`, `guard` and `notifications` endpoints to mount signed collection commands and queries. Its namespace must match `host_spi.payment`; the same consent guard runs at authorization and payment egress. The signed `collection.authority` reply carries the consent `key`, current `fence` and `active` flag. `collection.notify` receives a frozen notification and uses its `messageId` as the transport idempotency key. Acknowledge it with a signed null result; retries must not deliver the message twice. Charge workflows compose authorization, execution reserve/dispatch and reconciliation; advisory grace/read-only signals do not mutate host access.
- Set `otlp_metrics` in the remote profile to `{"endpoint":"http://127.0.0.1:4318/v1/metrics"}` to export OTLP/HTTP JSON to a local collector. For HTTPS, supply `ca_pem`. The collector can attach deployment resource attributes before forwarding.
- Apply the existing checksummed migrations with a separate owner connection to PostgreSQL 19. Run HTTP and workers with `billium_app`. Readiness checks role and schema permissions, the adopted financial session, and the accepting state of selected modules. Monitoring queries run through the same scoped RLS transactions as application queries.

## PostgreSQL contention and deployment

The scoped transaction prologue caps lock waits at 2 seconds and keeps tighter settings. It sets a 30 second statement timeout when the connection has none. Explicit nonzero statement timeouts still apply. Watch lock timeouts, pool checkout failures and long transactions separately. A timed-out receipt claim returns an in-flight response. For a transient failure or a lost response, retry with the same command key and identical input under the API retry policy. External effects still require a stable idempotency key at the recipient.

The dynamic installation profile uses the separate Envelope V2 schema and its own seller registry. Both `billium_app` and `billium_relay` must run on PG 19 without superuser, RLS bypass or CREATE on that schema. Verify the configured search path on both pools. Never mix the dynamic and platform receipt tables in one schema.

For existing dynamic schemas, provision the two additive indexes from [the dynamic schema script](../../crates/billium-store-pg/migrations/20261214_multiseller_rls_host_tasks.sql) as the schema owner. On a busy installation use separate `CREATE INDEX CONCURRENTLY` statements outside a transaction in the target schema. Verify both definitions and `pg_index.indisvalid` before relying on them. New installations create them during bootstrap.

* `ix_billium_event_order` orders each seller's event receipts for last-event and bounded page reads.
* `ix_billium_host_tasks_pending` excludes completed tasks from the worker queue index.

## Probes and shutdown

Use `GET /health/live` for liveness and `GET /health/ready` for traffic admission. The latter returns 200 or 503 and the `X-Billium-Readiness` diagnostic. Keep traffic outside the load balancer while the remote profile is in recovery. The existing `/billium/live` and `/billium/ready` routes keep their signature requirements and empty success bodies.

Remove an instance from traffic before SIGTERM. SIGTERM and SIGINT mark the process draining, stop worker polling, and allow current HTTP requests and worker rounds to complete. The process closes its pool and has 30 seconds to drain. Durable claims owned by an interrupted process retain their expiry and fencing token. A subsequent worker must respect normal lease takeover. A process drain does not transition persisted module state. Use the existing module lifecycle operations for the `accepting → draining → recovery_only → retired` transition.

The example systemd unit reads database and signing credentials from protected files. `DATABASE_URL` and `BILLIUM_SIGNING_SEED` remain supported. Rotate credentials and trusted keys by replacing the mounted files and restarting drained instances. Bring replacements through readiness before routing traffic, and retire the old credentials after all old connections and requests have drained. Coordinate wire key IDs and trusted verifiers with clients before changing a signing key.

## Metrics, restore and retention

The OTLP exporter reports outbox lag in seconds, parked outbox and inbox custody, and expired outbox claims. Remote execution gauges count unresolved attempts after their request window, including legacy attempts without a persisted deadline. With accounting projection enabled, the reconciliation gauge compares each stored balance checkpoint with the sum of its local journal deltas by currency. Use the FinBridge watermark and the consumer's matching checkpoint for cross-system reconciliation.

For a restored database, isolate egress before attaching the instance, obtain a fresh attachment generation and verify external retirement evidence before activation. Preserve the financial session and evidence history, outbox, inbox, receipts, accounting checkpoints and export cursors in the same backup. Preserve legal holds, unknown attempts and their evidence, and business identity bindings. The HTTP server schedules no automatic financial data purge.

Source scenarios and identifiers come from Billium `a3910f4`, `PLAN1.P8.8` (`V881–V884`), `docs/operations/{deployment,restore,retention,module-lifecycle}.md`, and `scripts/bench/billing.py` (`billium.bench.query_plans.v1`). Run the `billium-server` integration test `history_recovery` to restore a PG 19 dump and resume the signed import. For the matched receipt lookup, point `BILLIUM_BENCH_SOURCE_URL` at a disposable PG 19 database with the pinned PHP schema and run `cargo test --locked -p billium-store-pg --test query_plans -- --nocapture`. The output includes both SQL plans, p95 latency and throughput for 100 lookups over 300 receipts per seller.
