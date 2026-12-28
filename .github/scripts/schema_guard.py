"""Protect the deployed migration prefix and rehearse the mutable seller DDL."""

import hashlib
import json
import re
import subprocess
from pathlib import Path

DYNAMIC = "crates/store-pg/migrations/20261214_multiseller_rls_host_tasks.sql"
LEGACY_DYNAMIC = "crates/billium-store-pg/migrations/20261214_multiseller_rls_host_tasks.sql"


def validate(root, previous):
    rows = json.loads((root / "manifest.json").read_text())["migrations"]
    if not previous or rows[: len(previous)] != previous:
        raise ValueError("Released migrations were changed, reordered or removed")
    names = set()
    sources = set()
    for version, row in enumerate(rows, start=1):
        name = row["file"]
        if (
            row["version"] != version
            or name in names
            or not re.fullmatch(r"[0-9]{4}_[a-z0-9_]+\.sql", name)
        ):
            raise ValueError(f"Invalid migration slot {version}")
        names.add(name)
        file = (root / "pg19" / name).resolve(strict=True)
        if file.parent.parent != root.resolve() or file.name != name:
            raise ValueError(f"Invalid migration source for {name}")
        sources.add(file)
        if hashlib.sha256(file.read_bytes()).hexdigest() != row["sha256"]:
            raise ValueError(f"Migration digest mismatch at {name}")
    if {p.name for p in (root / "pg19").glob("*.sql")} != names:
        raise ValueError("Unexpected or missing pg19 migration")
    if {p.absolute() for p in root.glob("*/*.sql") if p.parent.name != "pg19"} != sources:
        raise ValueError("SQL sources differ from the manifest")
    print(f"Verified {len(rows)} migrations including {len(previous)} from base")


def stage_upgrade(base, work):
    if not re.fullmatch("[a-f0-9]{40}", base):
        raise ValueError("Expected a full base commit")
    old = subprocess.check_output(["git", "show", f"{base}:migrations/manifest.json"])
    validate(Path("migrations"), json.loads(old)["migrations"])
    path = work / "previous.sql"
    for candidate in (DYNAMIC, LEGACY_DYNAMIC):
        proc = subprocess.run(["git", "show", f"{base}:{candidate}"], capture_output=True)
        if proc.returncode == 0:
            path.write_bytes(proc.stdout)
            return path
    raise subprocess.CalledProcessError(
        proc.returncode, proc.args, output=proc.stdout, stderr=proc.stderr
    )
