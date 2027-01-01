# Billium server operations

For a disposable local installation, follow [the first-run guide](local-stand.md). It provisions PostgreSQL and supplies a matching Laravel environment file. On a managed installation, provision the schema and grant before starting the HTTP server. A missing tenant never selects a shared account.

## Build and configure

```sh
cargo build --locked --release -p billium-server
cargo build --locked --release -p billium-server --features remote
BILLIUM_HOST_CONFIG=/etc/billium/host.json billium-server --check-config
```

The default build starts `ledger-only` or `embedded-commerz`. PostgreSQL backs the signed ledger API. Set individual flags under `host_operations` to mount the commercial, receivable or document routes. Configure `history_import` or `accounting_subscriber` to mount the corresponding signed routes. The default build excludes the HTTP worker transport and all provider adapters. The `standalone-billium` profile has embedded delivery.

The `remote` build also accepts `"profile": "remote-billium"`. It mounts only the selected interfaces and excludes external payment observation intake. Outgoing payments default to disabled and readiness reports `billium.server.outgoing_disabled`. To enable execution, set `outgoing_payments` to `true` and configure `host_spi.payment` with a writer-admission endpoint, namespace, active driver and signed driver registry. The server mounts `/billium/v1/sellers/{sellerRef}/execution-commands` and checks the execution module in readiness. Each reservation still requires a valid writer lease; driver configuration alone does not grant financial authority. A payment SPI with outgoing payments disabled is rejected in the remote profile. Payment routes are advertised only when their own adapters are bound.

- Configure `accounting_subscriber` with `subscriber`, `kid` and `public_key` to publish the [accounting endpoints](../../contracts/openapi/accounting-export.json) under `/billium/v1/sellers/{sellerRef}/accounting/`. Embedded Rust hosts mount `billium_api::accounting_router`. The server rejects unknown configuration fields. Sign the exact seller path and query for every request.
- To let only one named consumer acknowledge facts, see [ACK owner](#ack-owner).
- Set `accounting_write_off_reversals` to `true` only after every accounting consumer accepts the `write_off.reversed` fact. Until then, with accounting export on, Billium refuses a payment or credit note above the part of the debt that was not written off with `billium.capability.unsupported`. The money stays unapplied and the same command can be retried after the switch. Without accounting export the written-off debt is always restored.
- Set `accounting_observed_payments` to `true` to export `payment.captured` and `refund.succeeded` for payments that an external executor reports through `/observations`. Leave it `false` if that executor already reports the same cash to accounting, or the consumer counts it twice. While it is `false`, allocations of such payments are still exported, so `unappliedCashMinor` becomes negative unless the executor's own facts cover them. Each applied revision exports the difference to the previous one. A payment without a settlement intent has no buyer yet; its cash is exported with its first allocation. Payments observed before the switch follow with their next revision or allocation, or through the backfill. `economicDate` is the observation date, or the date Billium received it if the outbox event was pruned.
- To turn accounting export on for a seller with history, see [Accounting backfill](#accounting-backfill).
- Set `accounting_subscriber.wakeup_url` to enable signed FinBridge wakeup hints. HTTPS requires `wakeup_ca_pem`. HTTP is restricted to loopback. A wakeup is a retryable hint. Pull and ack own the durable cursor.
- Configure `host_spi.collection` with `namespace`, `manage`, `guard` and `notifications` endpoints to mount signed collection commands and queries. Its namespace must match `host_spi.payment`; the same consent guard runs at authorization and payment egress. The signed `collection.authority` reply carries the consent `key`, current `fence` and `active` flag. `collection.notify` receives a frozen notification and uses its `messageId` as the transport idempotency key. Acknowledge it with a signed null result; retries must not deliver the message twice. Charge workflows compose authorization, execution reserve/dispatch and reconciliation; advisory grace/read-only signals do not mutate host access.
- Set `otlp_metrics` in the remote profile to `{"endpoint":"http://127.0.0.1:4318/v1/metrics"}` to export OTLP/HTTP JSON to a local collector. For HTTPS, supply `ca_pem`. The collector can attach deployment resource attributes before forwarding.
- Apply the existing checksummed migrations with a separate owner connection to PostgreSQL 19. Run HTTP and workers with `billium_app`. Readiness checks role and schema permissions, the adopted financial session, and the accepting state of selected modules. Monitoring queries run through the same scoped RLS transactions as application queries.

## Accounting backfill

Facts exist only for commands accepted while export is on. A write-off, credit note or payment reversal that refers to an earlier unexported document is refused with `billium.recovery.required`; its money stays in place and the same command succeeds after the backfill.

1. Add `accounting_tax_context` and the intended accounting switches to the host configuration. Stop ingress and workers.
2. Seal the writer with the first step of the [authority cutover](../release/authority-cutover.md). The session covers the whole installation.
3. Run `billium-server --backfill-accounting` once per exported seller, with that seller's `BILLIUM_HOST_CONFIG`, `DATABASE_URL` and signing seed. It publishes the facts of every retained outbox event and prints `examined`, `published` and `historyPruned`. Repeating it publishes nothing twice. With `historyPruned: true` the oldest events were already removed by retention, so the opening balance has to come from the consumer.
4. Compare the [subledger balance](../../plan/accounting-integration.md) with the consumer, activate the successor session and start the server with its configuration.

Releases before the write-off capacity check could record more write-offs than open debt. Run [the audit query](excess-write-offs.sql) under each seller's scope. Reverse the excess of every listed invoice with `reverseWriteOff`; otherwise its next settlement does so automatically.

## ACK owner

By default any configured subscriber key may acknowledge with `billium.accounting.ack.v1`. During a consumer replacement two processes could then move the same cursor. Give the right to one named owner instead:

1. Bind each signing key to its owner: `accounting_subscriber.owner_keys` maps `kid` to `ownerRef`. Add keys of a second owner under `additional_keys`. Restart the server.
2. Apply transitions with `billium-server --accounting-ack-owner transition.json` and the same `BILLIUM_HOST_CONFIG`, `DATABASE_URL` and signing seed. The file holds `operationRef`, `action`, `expectedGeneration` and, for `assign`, `ownerRef`. The server may keep running.
3. Start with `{"operationRef":"open","action":"openClosed","expectedGeneration":"0"}`, then `assign` the first owner at generation `"0"`. The output names the new generation. From the first step on `ack.v1` is refused, and there is no way back to it, so switch the consumer to `billium.accounting.ack.v2` at the same time. Reading facts is not affected.
4. To replace the owner, `freeze` at the current generation and `assign` the next one. The cursor stays where the previous owner left it.

Repeating a transition with the same `operationRef` returns the recorded result. After a lost ACK response, read `/cursors/ack/outcome?attemptRef=…`.

## Seller interfaces

For a single seller, use [the seller API](../../contracts/openapi/seller-http.json). Read capabilities at `GET /billium/v1/capabilities/v2`. A host with usage enabled accepts complete `usage.fact.v2` documents at `POST /billium/v1/sellers/{sellerRef}/usage/facts/v2`. Each verified payment callback must supply [the authenticated state and cumulative totals](../../conformance/clients/host-spi.md). A numbered credit note requires an explicit `taxTreatment` of `original_rate` or `approved_current_rate`.

For dynamic seller routing, sign Envelope V2 with the seller and current authority epoch. Read capabilities at `GET /billium/v1/capabilities`. Include the command key in the signed envelope for writes. [The Laravel clients](../../bridges/billium-laravel/README.md) accept the epoch on each call.

## Single-seller request signatures

Every single-seller listener and embedded router requires `billium.http.request.v1` for signed GET and POST requests, including accounting, history and signed health checks. Apply [platform migration 0047](../../migrations/platform/0047_http_nonce.sql) before starting the server. Readiness requires the nonce table, active FORCE RLS and the SELECT, INSERT and DELETE grants. All replicas must share the same platform schema and synchronized application and PostgreSQL clocks. Dynamic installations use Envelope V2. Public probes, SPI callbacks, accounting wakeups and response signatures use their own contracts.

A restore to an earlier database snapshot can lose nonce reservations. Rotate ingress keys or keep traffic fenced through the lifetime of every outstanding signature before resuming.

**Signing.** Send exactly one `X-Billium-Nonce` (16 fresh random bytes as 32 lowercase hex digits) and one `X-Billium-Expires-At` (UTC Z, 0–6 fractional digits, normally 30 seconds ahead). Sign the RFC 8785 bytes of the following object using the configured ingress key and the existing `X-Axioma-Wire-Signature` header format. The example uses a fixed timestamp for reproduction.

```json
{
  "schema": "billium.http.request.v1",
  "tenantRef": "ten_01J00000000000000000000000",
  "installationRef": "inst-test",
  "sellerRef": "seller-a",
  "environment": "test",
  "method": "GET",
  "target": "/billium/live",
  "idempotencyKey": null,
  "requestSha256": "sha256:bfbeb0b6184a70da03f12337f6072c23b7cb1efdd1c98580b3ae4cd73b25618b",
  "expiresAt": "2026-12-22T12:00:30Z",
  "nonce": "0123456789abcdef0123456789abcdef"
}
```

Use the four scope fields from the authenticated grant, the exact path and query including escaping, and the sole `Idempotency-Key` value or JSON null. Forward the target unchanged. For `requestSha256`, hash the JCS bytes of the request body or GET context listed below and prefix the lowercase hex digest with `sha256:`.

| Request | Input to the digest |
|---|---|
| Metadata GET | `{"method":"GET","path":"/billium/live"}` with the actual path |
| Accounting GET | [GetContext](../../contracts/openapi/accounting-export.json) including the subscriber and target |
| POST | Complete original JSON request body, including any digest |

GET bodies must be empty. Expiry must be strictly in the future and at most 60 seconds away. PostgreSQL rechecks expiry after any wait on the unique index. A successful reservation commits before dispatch. Invalid, missing, expired or reused credentials return HTTP 401. A store failure prevents dispatch. Each successful reservation removes at most 16 expired entries in the same scope. On a permitted retry, generate a new nonce, expiry and signature. Keep the operation, body and command key identical so a lost response can be recovered from the original receipt.

## PostgreSQL contention and deployment

The optional top-level `max_connections` accepts a positive integer and defaults to 10 **per pool**. A dynamic installation has separate app and relay pools, so budget up to twice that limit per process. Both profiles check connections before reuse and reject inherited transaction or seller state. The cutover CLI keeps a separate single connection.

The scoped transaction prologue caps lock waits at 2 seconds and keeps tighter settings. It sets a 30 second statement timeout when the connection has none. Explicit nonzero statement timeouts still apply. Watch lock timeouts, pool checkout failures and long transactions separately. A timed-out receipt claim returns an in-flight response. For a transient failure or a lost response, retry with the same command key and identical input under the API retry policy. External effects still require a stable idempotency key at the recipient.

The dynamic installation profile uses the separate Envelope V2 schema and its own seller registry. Both `billium_app` and `billium_relay` must run on PG 19 without superuser, RLS bypass or CREATE on that schema. Verify the configured search path on both pools. Never mix the dynamic and platform receipt tables in one schema.

For existing dynamic schemas, provision the additive indexes from [the dynamic schema script](../../crates/store-pg/migrations/20261214_multiseller_rls_host_tasks.sql) as the schema owner. On a busy installation use separate `CREATE INDEX CONCURRENTLY` statements outside a transaction in the target schema. Verify all definitions and `pg_index.indisvalid` before relying on them. New installations create them during bootstrap. To update the policies on an existing installation, reapply the dynamic schema script as the schema owner in a transaction with the target schema first in the search path. Creating indexes alone leaves the old policies in place.

* `ix_billium_event_order` orders each seller's event receipts for last-event and bounded page reads.
* `ix_billium_host_tasks_pending` excludes completed tasks from the worker queue index.
* `ix_billium_request_nonces_expires` supports expiry sweeps by `billium_relay` with SELECT and DELETE privileges. The dynamic worker runs at startup and waits 60 seconds between rounds of up to ten batches of 1,000. It checks for shutdown between batches. All replicas use database time for cleanup and recheck expiry at reservation. A nonce expires at signed Unix second + 61. Keep application and database clocks synchronized.

Dynamic RLS policies wrap `billium_guc(...)` inside `(SELECT billium_guc(...))` so PostgreSQL can evaluate each occurrence once per statement in an `InitPlan`. An evaluated missing or empty setting raises `42501`. The relay policy for parking tasks additionally requires the new state to be `parked_stale_epoch`.

On existing platform schemas with large usage tables, schedule a maintenance window before applying migrations `0045_usage_fact_event_at.sql` and `0046_usage_completeness_range.sql`: adding stored generated columns (`event_at` and `range_start_micros`/`range_end_micros`) rewrites `billium_usage_fact` and `billium_usage_source_completeness` under an ACCESS EXCLUSIVE lock. Budget disk space and WAL for the rewrites and index builds. Check historical evidence before rollout. Migration 0046 indexes decimal integer bounds in the signed 64-bit range (JSON numbers or strings). Missing, null, fractional, malformed and out-of-range bounds produce SQL NULL and exclude the row from overlap queries. Investigate such rows with the source owner before relying on aggregate completeness.

## Probes and shutdown

Dynamic installation opens its pools lazily. A bound listener does not establish database readiness. A failed cleanup logs only `billium.server.nonce_prune_unavailable` and retries next round. Check database connectivity separately for this profile.

For the single-seller server, use `GET /health/live` for liveness and `GET /health/ready` for traffic admission. The latter returns 200 or 503 and the `X-Billium-Readiness` diagnostic. Keep traffic outside the load balancer while the remote profile is in recovery. The existing `/billium/live` and `/billium/ready` routes keep their signature requirements and empty success bodies.

Remove an instance from traffic before SIGTERM. SIGTERM and SIGINT mark the process draining, stop worker polling, and allow current HTTP requests and worker rounds to complete. HTTP, workers and pool closure share one 30-second deadline. At timeout the server initiates closure of all pools and exits with a drain error even if requests still hold connections. The relay publishes a claim batch in `available_at, message_id` order and persists each acknowledgement separately. Concurrent workers can skip locked rows. Durable claims owned by an interrupted process retain their expiry and fencing token. A lost acknowledgement permits another delivery with the same message ID. Deduplicate at the destination even when earlier messages in the batch are already confirmed. A subsequent worker must respect normal lease takeover. A process drain does not transition persisted module state. Use the existing module lifecycle operations for the `accepting → draining → recovery_only → retired` transition.

The example systemd unit reads database and signing credentials from protected files. `DATABASE_URL` and `BILLIUM_SIGNING_SEED` remain supported. Rotate credentials and trusted keys by replacing the mounted files and restarting drained instances. Bring replacements through readiness before routing traffic, and retire the old credentials after all old connections and requests have drained. Coordinate wire key IDs and trusted verifiers with clients before changing a signing key.

## Metrics, restore and retention

The OTLP exporter reports outbox lag in seconds, parked outbox and inbox custody, and expired outbox claims, alongside runtime pool and contention counters (`billium_pool_acquire_count`, `billium_pool_acquire_wait_us`, `billium_pool_acquire_max_us`, `billium_pool_acquire_timeouts`, `billium_pg_lock_timeouts` for `55P03`, `billium_pg_deadlocks` for `40P01`, `billium_pg_statement_timeouts` for `57014`, and `billium_pg_serialization_failures` for `40001`).

The eight pool and SQLSTATE metrics are cumulative gauges for the exported `PgStore` and its clones. They grow monotonically from process startup and reset on restart. Wait totals and the high-water mark cover successful checkouts in microseconds, ending before BEGIN. Checkout timeouts are counted separately. SQLSTATE counts cover instrumented calls on that store, including receipt, admission, posting, execution locks, outbox and inbox operations. They exclude the separate dynamic registry and host task pools. `55P03` also includes NOWAIT failures and `57014` includes explicit cancellations. Use PostgreSQL logs for cause and database-wide totals.

Remote execution gauges report unresolved attempts with an expired or missing deadline. Only recorded deadlines count toward the expiry metric. With accounting projection enabled, the reconciliation gauge compares the latest stored balance in each currency with the sum of all local checkpoint deltas in that currency. Use the FinBridge watermark and the consumer's matching checkpoint for cross-system reconciliation.

For a restored database, isolate egress before attaching the instance, obtain a fresh attachment generation and verify external retirement evidence before activation. Preserve the financial session and evidence history, outbox, inbox, receipts, accounting checkpoints and export cursors in the same backup. Preserve legal holds, unknown attempts and their evidence, and business identity bindings. The HTTP server schedules no automatic financial data purge.

Source scenarios and identifiers come from Billium `a3910f4`, `PLAN1.P8.8` (`V881–V884`), `docs/operations/{deployment,restore,retention,module-lifecycle}.md`, and `scripts/bench/billing.py` (`billium.bench.query_plans.v1`). Run the `billium-server` integration test `history_recovery` to restore a PG 19 dump and resume the signed import. For the matched receipt lookup, point `BILLIUM_BENCH_SOURCE_URL` at a disposable PG 19 database with the pinned PHP schema and run `cargo test --locked -p billium-store-pg --test query_plans -- --nocapture`. The output includes both SQL plans, p95 latency and throughput for 100 lookups over 300 receipts per seller.
