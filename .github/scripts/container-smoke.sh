#!/usr/bin/env bash
# Build from the same binary as the release, with no other build context.
set -euo pipefail

scratch=$(mktemp -d)
export BILLIUM_SMOKE_IMAGE="billium-smoke-$$"
cleanup() {
  docker rm -f "$BILLIUM_SMOKE_IMAGE" >/dev/null 2>&1 || true
  docker image rm "$BILLIUM_SMOKE_IMAGE" >/dev/null 2>&1 || true
  rm -rf -- "$scratch"
}
trap cleanup EXIT
install -m 0555 "${CARGO_TARGET_DIR:-target}/release/billium-server" "$scratch/billium-server"
docker buildx build --load --file deploy/Containerfile --tag "$BILLIUM_SMOKE_IMAGE" "$scratch"
[[ "$(docker image inspect -f '{{.Config.User}}' "$BILLIUM_SMOKE_IMAGE")" == 65532:65532 ]]
cargo test --locked --release -p billium-server --features remote --test runtime_smoke \
    -- binary_reports_readiness_and_drains --exact --nocapture | tee "$scratch/result"
grep -Fxq 'Container readiness and graceful shutdown passed' "$scratch/result"
