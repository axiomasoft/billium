# Local hardening handoff

The integration is based on `a94f00545979a00072bfae631071b572ae05e3b1`. It is not a
production-provider attestation. Formal card badges are not automatically promoted:
the supervisor tracks the accepted commit evidence, separately from this local work.

## Implemented

- Commercial correction tax replacement now requires a current immutable published
  policy pin. Publication CAS, effective dates and correction booking share the
  frontier lock. Multi-invoice credits preserve both release policies.
- Documents retain donor per-part tax rounding across reissue, positive corrections,
  Act/UPD lineage and delivery history. Rendering adds durable upload reservations,
  orphan retention/deletion fences, stale/replaced-document protection, asset
  restrictions and redaction. Lost upload responses and cleanup races are tested.
- Callback reduction retains authenticated pending/unknown/failed/partial/exceptional
  material, actual child cash and independent noncash exposure. Namespace financial
  holds fence admission and replay; privileged resolution requires exact retained
  evidence and preserves already captured capacity.
- Fiscal work retains bounded exponential backoff. Corrections have stable basis
  deduplication, independent policy and immutable provenance; external confirmations
  remain scoped immutable projections rather than local fiscal egress.
- Collection includes guarded saved-method steps, deterministic donor-compatible
  jitter, decline/backoff, recurring-owner fences and deduplicated advisory signals.
- Signed HTTP/SPI exposes the new operations. The thin Laravel bridge requires
  matching idempotency keys for orphan deletion and collection notifications,
  without moving billing logic into PHP.
- The production cutover CLI rehearsal now includes a real capture of 12,000 minor,
  frozen-binding refund of 3,000, PG restart, same-watermark 9,000 balance and epoch-3
  replay, with old writers refused and no duplicate provider effects.
- Migrations 0035–0043 cover these storage changes. Apply them using the migration
  owner, never the application role.

Storage tombstones and actual read-grant expiry remain explicit host SPI obligations.
The core fails closed when cleanup is unsupported. See [storage operations](../operations/document-storage.md).

## Independent review

Read-only reviewers inspected the production paths, SQL/RLS, money and wire contracts.
Earlier findings corrected callback capture/refund accounting, tax history across
reissue, consent lock ordering and reminder replay identity. The completion review
also found unfinished blobs surviving document replacement, captured capacity erased
by exceptional voids, replay bypassing financial holds, and authenticated child cash
discarded when aggregate totals contradicted it. Each fix has a focused regression.

Tax-policy/jitter, storage R2, callback/fiscal R2, cutover and qualification-provenance
reviews are approved with no remaining blocker or major finding in those slices.
Final combined execution results are recorded below.

## Validation

The independent combined scoped gate passes: 78 Rust tests, zero failures, one
explicitly opt-in Composer test; PHPStan reports no errors and PHPUnit passes four
tests with 31 assertions. Added Rust LOC is 10,064 within the combined 10,500 budget.
All 449 Rust/SQL/PHP source files are unchanged before/after execution: content
manifest digest `6d92cb86b239b03bcac34561e35bf9bf7744a543efae31c13e56a8dbcd264a17`.
Log: `/tmp/billium-final-scoped-gate.log`, SHA-256
`1e592b0651efd4380cccef381859f3fa679b5eaec689d604f79c0e8f3a2faf70`.

Final Phase GREEN passes: workspace clippy with all features/all targets, followed
by all-feature workspace tests including opt-in tests: **129 passed, zero failed,
zero ignored**. This includes the remote runtime/SPI, real Composer host and host
PostgreSQL fixture. Log: `/tmp/billium-final-workspace.log`, SHA-256
`1dc7b0b901fc8fa5668df2c4d06ae30e841041c5bc2122beb872ce68a79e44c6`.
The qualification runner's eight Python unit tests also pass.

Dedicated worktree build directories prevent cross-tree artifact reuse. Rust AST
source identity is `02156a9fcc8f2dcecf904dc37b8b06f92a0d609b6797fd1822e987f0e388277e`;
the release report separately includes SQL/PHP/docs, modes and all other
tracked/nonignored source files.

Reproduce the scoped integration gate:

```sh
tools/bin/card-gate.sh -p billium-rating -p billium-schedule \
  -p billium-execution -p billium-collection -p billium-documents \
  -p billium-store-pg -p billium-api -p billium-server --max-added-loc 10500
cargo test --locked -p billium-server --features remote --test runtime_smoke --test host_spi
cargo clippy --locked -p billium-server --features remote --all-targets -- -D warnings
cargo test --locked -p billium-server --test laravel_documents -- --ignored --nocapture
cargo test --locked -p billium-finbridge --test accounting_facts
cargo run --locked -p billium-ctx -- verify-freshness
python3 -m unittest discover -s conformance -p test_release_parity.py
```

The combined LOC budget covers all independently implemented slices, not a new
per-card default. Composer dependencies must be installed in both the bridge and
the isolated Laravel fixture. PHPStan requires a sufficient CLI memory limit
(512 MiB was used); no global PHP configuration was changed. The single final
Phase GREEN workspace run is separate from individual card gates.

The executed Phase GREEN commands were:

```sh
cargo clippy --locked --workspace --all-features --all-targets -- -D warnings
cargo test --locked --workspace --all-features -- --include-ignored
```

Final content-addressed parity output is written outside the checkout to
`/tmp/billium-working-tree-parity.json`; its source manifest includes this handoff.
Use the [parity runner instructions](parity.md) to reproduce it. This report is
distinct from both the Rust-only AST digest and the scoped gate's source digest.

The actual AiFina consumer domain/application suite passed 24 tests in a disposable
archive preserving Rust source bytes. Archived PHP/Dart compatibility passed 147
steps. Details, exact commits and evidence limitations are in
[consumer qualification](consumer-qualification.md). The pinned donor CT-01–CT-20
loopback corpus is donor baseline evidence, not Rust or live-provider acceptance.

## Release boundary

[TECH_DEBT](../../TECH_DEBT.md) now distinguishes implemented local slices from
the eight explicit upstream readiness gates. Durable AiFina ingress/ACK/quarantine
still needs upstream implementation and executable E2E-21/F14 evidence; this is not
fixed by supplying credentials alone. Real source freeze/export, target reconciliation,
authority activation, provider qualification and operational retention require their
owners' evidence.

Working-tree qualification deliberately emits `candidate_sha: null` and a content
manifest. It never bypasses the clean-candidate release gate or fabricates provider
approval. A clean candidate commit, independent same-SHA acceptance and the signed
release package are separate from this local integration.
