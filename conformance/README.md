# MoneyWire conformance

The three adapters replay the same upstream JSONL script. The runner checks the source commit and fixture bytes, validates the handshake, compares each output with the source `expect`, and requires a clean exit from every adapter.

| Source commit and scenario | Owner and adaptation | Independent expected | Observed result and evidence |
|---|---|---|---|
| `a3910f4407d253e0277cb75ee8fb3abe20a08654`, `money/bounds/parse-rub-above-2p53`, revision `2027-01` | `billium-core` adapts PHP `Codec::decodeMoney` and `Money::toWire` through `MoneyWire::parse_fixed_scale` and `MoneyWire` serialization. The `billium-conformance` binary exposes `money.parse` and `money.format`. | `90071992547409.93 RUB` parses as minor string `9007199254740993` and formats back to the original amount string. | PHP, Dart and Rust passed both steps. SHA-256 of each output array in compact, key-sorted JSON was `38dcd2e39957d602ef4dcf62ea2ebed799d36368c214a1f8e46f96574887661d`. |

The fixture preserves the source identifiers BC-MW-08, BC-MW-09, BC-MW-10, REQ-ACC-13 and D19. The runner uses the donor's `conformance/runner` session, validators and comparison rules. It extends the ready/config profile enum in memory to admit `rust`.

Run from the Rust workspace with a prepared read-only Billium checkout at the pinned commit. The PHP adapter uses its installed Composer dependencies. The Dart adapter uses its resolved package config. Python needs the upstream runner dependencies `jsonschema` and `referencing`.

```sh
cargo build --locked -p billium-testkit --bin billium-conformance
python3 conformance/money_parity.py --donor "$BILLIUM_DONOR" \
    --rust-adapter "${CARGO_TARGET_DIR:-target}/debug/billium-conformance"
```

Use `--dart /path/to/dart-sdk/bin/dart` to select the standalone VM when the default Dart command is a Flutter wrapper. The scoped Cargo gate also drives the Rust executable against the vendored fixture.

## Scheduled and manual checks

[Quality reports](../.github/workflows/quality-reports.yml) runs on Tuesdays at 03:37 UTC and via **Run workflow**. It keeps artifacts for 30 days. The regular PR checks run the offline tests for the evidence and report readers.

The PHP source now lives in [axiomasoft/billium-old](https://github.com/axiomasoft/billium-old). CI takes the exact commit from the [reference manifest](../contracts/reference/billium/manifest.json) and checks the vendored contracts against that checkout. Its Composer lock requires Packman v0.1.2 as a sibling directory. The archive omits its Dart lockfile, so CI installs [the adapter lockfile](donor-pubspec.lock) with `dart pub get --enforce-lockfile`. Refresh it in the donor's `conformance/adapters/dart` directory when changing the adapter or SDK.

The `donor-parity` artifact contains the three MoneyWire results, the CT-01 through CT-20 loopback report on disposable PostgreSQL 19, and [release evidence](../docs/release/parity.md). Failed checks retain available logs and `differences.json` with the affected cases and reported values. A failed loopback prevents release qualification.

The independent `lcov-domain` and `lcov-storage` artifacts use the [same package lists](../.github/scripts/rust-test-shard.sh) as the Rust test jobs. The summary shows executed and instrumented lines per crate. Only the trait crate `billium-ports` can be absent, because it has no instrumented lines. The first measurements have no coverage percentage threshold.
