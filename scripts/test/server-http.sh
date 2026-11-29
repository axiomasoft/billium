#!/usr/bin/env bash
# Run selected transcript fixtures on fresh test databases and loopback-only sockets.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"
umask 077
if command -v php8.6 >/dev/null 2>&1 || [[ -n "${PHP86_BIN:-}" ]]; then
    exec bin/php86 python3 conformance/http/run.py "$@"
fi
php -r 'exit(PHP_VERSION_ID >= 80600 && PHP_VERSION_ID < 90000 ? 0 : 1);'
exec python3 conformance/http/run.py "$@"
