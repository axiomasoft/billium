# Local history reconciliation

This audit compares the local pre-import snapshot `4672f909530eeafea656f40dc4a3184c04bd7b7a` with the imported main snapshot `4eec4883148da97310d3c8186dc9558a10386b9a`. The histories do not share an ancestor. Commit counts cannot establish which files or behavior are newer. The local snapshot must be available to reproduce the comparison; this report does not publish the old history.

The project is pre-release: the target is the current PHP 8.6/PostgreSQL 19 structure. Old migration names, APIs, configuration keys, and historical process artifacts are not retained solely for backward compatibility. This decision does not establish that all functionality is equivalent.

## File inventory and limits

[reconciliation-files.tsv](reconciliation-files.tsv) lists all 1,101 change records reported by `git diff --name-status -M`. `R100` means identical blob content at a new path; lower rename similarity is only a Git heuristic. For 493 modified PHP files with the same path, a PHP tokenizer also compares tokens while omitting comments and whitespace. It found 286 comment/whitespace-only changes and 207 changes containing other token differences. Token differences can still be non-behavioral; equally, the inventory alone is not a semantic review. Added, deleted, moved and non-PHP files require separate investigation. Empty token fields mean no such comparison was performed.

The full trees contain 2,032 identical files at the same path. An additional 180 local-only paths have identical content at another remote path. Git reports 178 exact renames in its paired diff; the two counts use different matching rules.

## Findings

- The feed command lease table and bootstrap functions moved into the consolidated platform migration. The reducer classes `CustodyRoutingReducer` and `OccurrenceDecisionReducer` and `ResidentWorkerStateResetTest` are identical at the same paths.
- The 2026-10 spec files moved to `specs/versions/0.1.0`, and most 2026-12 spec files moved to `specs/versions/0.2.0`. In the local 0.2.0 artifacts the event catalog and its schema disagree about the digest; the imported versions agree.
- Old migration files have been consolidated. A static comparison found the same 151 table, 112 function and 159 trigger names; 103 function bodies matched after whitespace normalization, with the remaining nine differing in comments or exception text. Exception text can itself be observable. The exploratory [comparison script](compare_migration_objects.py) uses regexes and requires `main` and `origin/main` to point to the snapshots above; it is not a SQL parser and does not model migration execution. This comparison does not prove equivalent grants, overloads, constraints or runtime behavior. The [migration guide](../developer/migrations.md) specifies that the baseline targets an empty schema; no transition migration is proposed.
- All 171 local requirement IDs are present in the new requirements manifest. The [requirements review](requirements-review.tsv) compares all 63 rewritten descriptions. One restriction was narrower in `REQ-OUT-12`; the requirement now states the guest bill is not a Billium invoice without limiting that distinction to software bills. Other reviewed distinctions were represented elsewhere or concerned outdated examples; this is a textual review, not proof of implementation.
- The independent [fixture and CI review](fixtures-review.tsv) records checked relocations and their limits.
- Old P3/P5 acceptance group markers and their static guard were removed. In the 56 affected test files, 221 of 222 test methods remain at the same path under the same name; the removed method tested a deleted old-schema migration. A further static diff of these files found only removal of the historical group attributes and references, plus a test-data label change; matching names alone would not prove equivalent test bodies. The current P4 manifest and integration-readiness guard cover different scopes. The removed guard verified static traceability, not that tests ran.
- The [PHP source review](php-source-review.tsv) records the static assessment of each of the 34 changed source/configuration files with non-comment PHP token changes.
- Static inspection of the changed SQL paths in `Sessions`, `Runner`, RLS setup, ledger privileges and server metrics did not identify a functional regression. This is not a PostgreSQL 19 or concurrency test.
- Several unused legacy API types and configuration fields are absent from the imported snapshot. Their removal is not itself a reason to restore them under the pre-release policy.

## Review status

This is a mechanical inventory and a targeted review, not a completed semantic review of every changed file. Changed tokens in tests, moved or consolidated files, SQL privileges and functional test coverage remain candidates for further review. Spec lint passed for both current spec versions, module compatibility checking passed, and all 104 spec-tool unit tests passed. No database runtime equivalence test or complete PHP 8.6 test suite has been run as part of this inventory.
