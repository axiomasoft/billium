#!/usr/bin/env bash
# The fixtures resolve tags. Assign them only after pulling the pinned digests.
set -euo pipefail

pull_postgres() {
  local image=$1 digest=$2
  [[ "$digest" =~ ^sha256:[a-f0-9]{64}$ ]] || exit 1
  docker pull "$image@$digest"
  docker tag "$image@$digest" "$image"
}

pull_postgres "$PG19_IMAGE" "$PG19_DIGEST"
if [[ "${1:-}" == "--with-upgrade" ]]; then
  pull_postgres "$PG17_IMAGE" "$PG17_DIGEST"
fi
