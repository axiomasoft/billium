# Local consumer and archived-client qualification

Executed on 2026-12-09 without modifying either donor checkout or creating commits.

## AiFina consumer

Source: AiFina `f45893b9da6ab7e1d48eecf0d3d9ce94daa031de`. The live files under `crates/aifina-rs` and `plan/examples` match that commit. Its normal workspace command fails during manifest loading: `aifina-client-bridge` inherits `tokio` with `default-features = false`, which conflicts with the workspace declaration.

A disposable `git archive` at `/tmp/billium-qualification/aifina` preserves the consumer implementation and tests. Only its workspace member list was reduced to `aifina-core`, `aifina-ports`, `aifina-authz`, `aifina-ledger`, `aifina-tax` and `aifina-bridges`; Cargo pruned the disposable lockfile offline. No donor Rust source or expected result was changed. The installed explicit toolchain is required because the donor does not pin the local default, which is Rust 1.97.1.

```sh
CARGO_TARGET_DIR=/tmp/billium-qualification-target CARGO_BUILD_JOBS=4 \
  cargo +1.99.1 test --offline --manifest-path crates/aifina-rs/Cargo.toml \
  -p aifina-bridges --lib finbridge::tests:: -- --nocapture
```

Result: **24 passed, 0 failed, 0 ignored**, test execution 0.20 seconds. Log: `/tmp/billium-aifina-consumer-isolated.log`, SHA-256 `9c30511f54b298a0c085f4a26336646b573055c18d9081501a1915cd09a55f2d`.

The donor's `finbridge/tests.rs::vector_009_matches_identity_transport_and_economics_across_deliveries` executes its real validator for the original vector, redelivery at 99012 and changed economics at 99013, checking exact source identity, envelope digests, minor units and economic digests. `finbridge/tests/decisions.rs::applied_receipt_is_keyed_by_org_and_reference_and_rechecks_unhashed_hints` executes the real application projector and checks `NoopAlreadyApplied` and `PAYLOAD_CONFLICT_SAME_FACT_REF`. Other passing tests cover signed envelopes, all ten frozen fact forms, scope checks and same-watermark reconciliation.

These are real consumer domain/application decisions over test snapshots. They do not prove a deployed durable consumer inbox, database commit, acknowledgement recovery or cross-system restart. At this donor commit, no FinBridge store integration suite or executable E2E-21/F14 runner was found; `aifina-vopr` and `aifina-chaos` are absent. Their plan and vector material is not executable acceptance evidence. The owner of that consumer deployment must supply durable signed pull/ack/restart/quarantine and reconciliation evidence before those gates close.

This also requires completing upstream runtime wiring: `aifina-api/src/router/payments.rs::handle_finbridge_wakeup` currently dispatches a generic idempotent command returning acknowledgement and cursor fields. It is not evidence that a FinBridge ingress worker committed the facts. The F14 safety specification requires one unknown future schema to be quarantined while the remaining 99 facts progress, with Hard Close blocked until replay. P9.1 additionally requires durable downstream ACK, quarantine replay, concurrent delivery, restart and closed-period recovery; credentials alone cannot supply those missing implementation checks.

## Archived PHP and Dart clients

Source: Billium `a3910f4407d253e0277cb75ee8fb3abe20a08654`. Executed the unchanged runner from a disposable `git archive` at `/tmp/billium-qualification/billium`, with the existing donor Composer `vendor` linked for loading. Dart dependency resolution writes only to the disposable copy and its temporary extracted archive clients.

```sh
python3 conformance/compatibility/run.py --matrix conformance/compatibility/matrix.json
```

Result: **passed**, 89 current transport steps, 40 P2 archived artifact steps and 18 `2026-10` baseline steps. Log: `/tmp/billium-archived-compatibility.log`, SHA-256 `cf45fff7a7cdb21625b4ede0f242504e26e103aee2155686b574033e360621d9`.

This verifies the pinned client codec/archive matrix; it does not activate a production consumer or qualify a payment provider.
