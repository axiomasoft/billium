#!/usr/bin/env bash
# Run from a clean candidate with the archived PHP workspace prepared in tmp/donor.
set -euo pipefail

donor=$PWD/tmp/donor
reports=${RUNNER_TEMP:?}/parity
mkdir "$reports"
python3 -B tools/bin/check-contract-reference.py --upstream "$donor"

# Reuse the donor's disposable owner/runtime roles and test database without
# exposing a port or trusting a mutable image tag.
override=$RUNNER_TEMP/postgres.yml
printf 'services:\n  postgres:\n    image: %s@%s\n' "${PG19_IMAGE:?}" "${PG19_DIGEST:?}" > "$override"
compose=(docker compose -p "billium-parity-$$" -f "$donor/compose.yaml" -f "$override")
trap '"${compose[@]}" down --volumes' EXIT
"${compose[@]}" up --detach --wait postgres
DB_HOST=$(docker inspect --format '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' \
    "$("${compose[@]}" ps --quiet postgres)")
[[ -n "$DB_HOST" ]]
export DB_HOST DB_PORT=5432

args=(--donor "$donor" --rust-adapter "${CARGO_TARGET_DIR:-target}/debug/billium-conformance")
# Keep all available diagnostics on a mismatch. Release qualification consumes
# the real loopback transcript and can only run after the full CT suite passes.
status=0
python3 -B conformance/money_parity.py "${args[@]}" 2>&1 | tee "$reports/money.log" || status=1
if python3 -B "$donor/conformance/consumers/bridge/run.py" --boundary loopback --suite all \
    --report "$reports/ct.json"; then
    python3 -B conformance/release_parity.py "${args[@]}" --ct-report "$reports/ct.json" \
        --report "$reports/release.json" 2>&1 | tee "$reports/release.log" || status=1
else
    status=1
fi
git -C "$donor" diff --exit-code HEAD
python3 -B .github/scripts/reports.py parity "$reports"
exit "$status"
