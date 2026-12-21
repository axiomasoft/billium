# Release parity evidence

From a clean candidate checkout, build the adapter and write the report outside the checkout. The report records the candidate and source commits, the adapter binary digest, client and input revisions, scenario IDs, expected and actual output, and a SHA-256 digest of the actual output in RFC 8785 form. A mismatch or a smoke that reaches five seconds fails the runner.

```sh
cargo build --locked -p billium-testkit --bin billium-conformance
python3 "$BILLIUM_DONOR/conformance/consumers/bridge/run.py" --boundary loopback --suite all --report /tmp/billium-ct.json
python3 conformance/release_parity.py --ct-report /tmp/billium-ct.json --donor "$BILLIUM_DONOR" \
    --dart "$DART_VM" --rust-adapter "${CARGO_TARGET_DIR:-target}/debug/billium-conformance" \
    > /tmp/billium-release-parity.json
```

Use a prepared Billium checkout at `a3910f4407d253e0277cb75ee8fb3abe20a08654` with Composer dependencies and the Dart adapter's resolved package configuration. The runner checks the SHA-256 digest of the [local FinBridge vectors](../../plan/materials/schemas/rfc8785-jcs-and-source-fact-ref-vectors.json) before loading vector 009. The report field `finbridge_vectors_digest` identifies this input. Install the pinned Billium runner's `jsonschema` and `referencing` dependencies into the Python environment ahead of time. The historical Billium checkout is read-only.

For local qualification before a candidate commit exists, add `--working-tree --report /tmp/billium-working-tree-parity.json` to the same runner command. This explicit mode records `candidate_sha: null`, the base commit, and a content-addressed manifest of tracked and nonignored untracked paths, file modes, symlink targets and deleted tracked files. It rejects a report path inside the checkout and rejects source changes during the run. Ignored build/dependency caches are excluded; the Rust adapter has its separate binary digest. This evidence does not close independent review at a clean candidate SHA. The default clean-checkout gate remains mandatory for candidate release evidence.

For a standalone check of the evidence builder and pinned local reference, run `python3 -B -S -m unittest discover -s conformance -p 'test_release_parity.py'`. These tests use Python's standard library and Git. The full cross-runtime replay still requires the prepared historical Billium checkout and the dependencies listed above.

Local consumer and archived-client execution details are recorded in [consumer qualification](consumer-qualification.md).

The runner captures adapter and CT-report hashes before execution, records those original hashes, and refuses publication if either external input changes or disappears during qualification.

| Evidence | Source and entry point |
|---|---|
| PHP, Dart and Rust codec at `2027-01` | `money/bounds/parse-rub-above-2p53`, `canon/digest/unicode-key-order` and `canon/digest/nested-digest-kept` replay the same upstream JSONL vectors. The reference vector `JCS-FINBRIDGE-SOURCE-FACT-REF-009` supplies the independent tuple and unsigned envelope bytes and digests for a `2026-12` envelope. |
| Four installation profiles | The pinned PHP `ModuleCompositionTest` examples exercise the PHP module catalog and Rust `ModuleManifest::check`. The inputs include each profile's server presence. The Rust smoke also checks that a remote profile without a server is rejected. |
| Source table and migration ownership | The report compares 153 table owners and 34 source migration identities, versions and checksums with the pinned source manifest. This is catalog evidence. |
| Historical readback through PG 19 | The existing `billium-server` test `history_recovery` exercises signed preview/apply/resume/reconcile through the real HTTP entry point and verifies the recovered rows against the frozen-tail golden. Run it separately with `cargo test --locked -p billium-server --test history_recovery`. |
| Archived PHP and Dart clients | The pinned upstream `conformance/compatibility/run.py --matrix conformance/compatibility/matrix.json` passed 89 transport steps, 40 P2 artifact steps, and 18 baseline `2026-10` steps. Run it in a disposable copy because it resolves Dart dependencies. |

The report verifies each step of CT-01 through CT-20 against the pinned PHP loopback corpus, including response loss, recovery, provisioning outage and authority routing. It records pending upstream readiness gates separately. Local checks covered a reference consumer and archived PHP/Dart compatibility. Durable cross-system E2E-21/F14, live provider qualification and independent release reviews still require separate evidence.

| Cutover evidence | Source and entry point |
|---|---|
| Scoped writer rehearsal | Billium `a3910f4407d253e0277cb75ee8fb3abe20a08654` `MGATE-01` and `MGATE-05` supply the old-writer exclusion, next-key admission and historical replay expectations. The reference runtime authority guard at `48da2875ddf95eddf95b6393ce84de5f7b757d0d` supplies the exact epoch and attachment checks. Run `cargo test --locked -p billium-server --test authority_cutover` for the local writer and receipt rehearsal. [Evidence and packaging](authority-cutover.md). |
