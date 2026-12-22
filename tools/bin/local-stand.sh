#!/usr/bin/env bash
# Start an isolated single-seller server with a matching Laravel grant.
set -euo pipefail
cd "$(dirname "$0")/../.."
if (( $# > 1 )) || [[ -n ${1:-} && $1 != --check ]]; then
  echo 'Usage: tools/bin/local-stand.sh [--check]' >&2
  exit 2
fi
docker info >/dev/null
composer install --working-dir=bridges/billium-laravel --no-progress --no-interaction --prefer-dist
cargo build --locked -p billium-server --bin billium-server --example local_stand
exec "${CARGO_TARGET_DIR:-target}/debug/examples/local_stand" "$@"
