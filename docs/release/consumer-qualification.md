# Local consumer and archived-client qualification

## FinBridge subscriber

On 2026-12-09 a reference subscriber at `f45893b9da6ab7e1d48eecf0d3d9ce94daa031de` passed **24 tests, 0 failed, 0 ignored** in 0.20 seconds. The tests ran on Rust 1.99.1 from an isolated archive with a reduced workspace because the original workspace had conflicting Tokio feature declarations. The consumer sources and expected results were unchanged. The log SHA-256 was `9c30511f54b298a0c085f4a26336646b573055c18d9081501a1915cd09a55f2d`.

The validator checked the identity, transport digest, minor units and economic digest of [vector 009](../../plan/materials/schemas/rfc8785-jcs-and-source-fact-ref-vectors.json) and its redelivery at 99012 and conflicting content at 99013. The projector checked `NoopAlreadyApplied` and `PAYLOAD_CONFLICT_SAME_FACT_REF`. Other passing checks covered signed envelopes, all ten fact types, scope and same-watermark reconciliation.

These results cover domain and application decisions over test snapshots. Each subscriber owner must separately demonstrate persisted ingestion, commit before ACK, recovery after response loss, parallel delivery, restart, quarantine replay, reconciliation and closed-period recovery. A wakeup response alone cannot establish that facts were committed. For F14 the subscriber must quarantine one unknown future schema, continue processing the other 99 facts and block period close until successful replay. Billium can validate its own published contracts without a subscriber checkout.

## Archived PHP and Dart clients

Source: Billium `a3910f4407d253e0277cb75ee8fb3abe20a08654`. Executed the unchanged runner from a disposable `git archive` at `/tmp/billium-qualification/billium`, with the existing donor Composer `vendor` linked for loading. Dart dependency resolution writes only to the disposable copy and its temporary extracted archive clients.

```sh
python3 conformance/compatibility/run.py --matrix conformance/compatibility/matrix.json
```

Result: **passed**, 89 current transport steps, 40 P2 archived artifact steps and 18 `2026-10` baseline steps. Log: `/tmp/billium-archived-compatibility.log`, SHA-256 `cf45fff7a7cdb21625b4ede0f242504e26e103aee2155686b574033e360621d9`.

This verifies the pinned client codec/archive matrix; it does not activate a production consumer or qualify a payment provider.
