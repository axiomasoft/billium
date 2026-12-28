"""Check reports before upload and preserve failed comparison rows for triage."""

import json
import os
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "conformance"))
from release_parity import FINBRIDGE_ID, VECTOR_IDS, VECTOR_ID


def package_for_dir(folder):
    return "billium-core" if folder == "kernel" else f"billium-{folder}"


def coverage(path, packages):
    counts = {}
    seen = set()
    records = path.read_text().split("end_of_record")
    if records.pop().strip():
        raise ValueError("Truncated LCOV report")
    for record in records:
        lines = record.strip().splitlines()
        filename, = (line for line in lines if line.startswith("SF:"))
        source = re.fullmatch(r"SF:(?:.*/)?crates/([^/]+)/src/.+\.rs", filename)
        package = package_for_dir(source[1]) if source else None
        if not package or package not in packages or filename in seen:
            raise ValueError(f"Unexpected or duplicate LCOV source: {filename}")
        seen.add(filename)
        found, = map(int, re.findall(r"^LF:(\d+)$", record, re.M))
        hits, = map(int, re.findall(r"^LH:(\d+)$", record, re.M))
        if not 0 <= hits <= found:
            raise ValueError(f"Inconsistent LCOV counts: {filename}")
        totals = counts.setdefault(package, [0, 0])
        totals[0] += hits
        totals[1] += found
    if not any(hits for hits, _ in counts.values()):
        raise ValueError("No executed Rust source lines in LCOV")
    # billium-ports contains trait declarations without instrumented lines.
    missing = set(packages) - {"-p", "billium-ports"} - counts.keys()
    if missing:
        raise ValueError(f"Missing LCOV packages: {sorted(missing)}")
    return counts


def release_cases(cases):
    profiles = json.loads((ROOT / "conformance/release-compositions.json").read_bytes())["profiles"]
    expected = {(client, vector) for client in ("php", "rust", "dart")
                for vector in (*VECTOR_IDS, FINBRIDGE_ID)}
    expected.update((client, profile["id"]) for client in ("php", "rust") for profile in profiles)
    expected.update(("rust-catalog", name) for name in ("ownedTables", "migrationIdentities"))
    expected.update(("php-loopback", case["id"] + "/" + step["step"])
                    for case in cases for step in case.get("transcript", []))
    return expected


def parity(directory, candidate, donor):
    failures = []
    money = (directory / "money.log").read_text()
    clients = re.findall(r"^(\w+) " + re.escape(VECTOR_ID) + r" PASS sha256:([a-f0-9]{64})$", money, re.M)
    if sorted(name for name, _ in clients) != ["dart", "php", "rust"] or len({v for _, v in clients}) != 1:
        failures.append({"error": "Missing or inconsistent PHP, Dart and Rust results", "log": "money.log"})
    transcript = []
    for name in ("ct", "release"):
        path = directory / f"{name}.json"
        if not path.is_file():
            failures.append({"error": f"No {path.name} report"})
            continue
        data = json.loads(path.read_bytes())
        if name == "ct":
            rows = data["results"]
            cases = [f"CT-{i:02}" for i in range(1, 21)]
            transcript = rows
            if (data["status"] != "passed" or sorted(row["id"] for row in rows) != cases
                    or not all(row.get("transcript") for row in rows)):
                failures.append({"error": "Incomplete consumer loopback suite"})
        else:
            rows = data["rows"]
            if data["candidate_sha"] != candidate or data["source_sha"] != donor:
                failures.append({"error": "Stale release report"})
            expected = release_cases(transcript)
            actual = {(row["client"], row["scenario"]) for row in rows}
            if actual != expected or len(actual) != len(rows):
                failures.append({"error": "Incomplete or duplicate release scenarios",
                                 "missing": sorted(expected - actual), "unexpected": sorted(actual - expected)})
            if data["smoke_pass"] is not True:
                failures.append({"error": "Smoke timeout", "seconds": data["smoke_seconds"]})
        failures.extend(row for row in rows if row["status"] != "pass")
    summary = {"candidate_sha": candidate, "source_sha": donor, "differences": failures}
    (directory / "differences.json").write_text(json.dumps(summary, indent=2) + "\n")
    if failures:
        raise ValueError(f"Found {len(failures)} differences. See differences.json")


if __name__ == "__main__":
    mode, path, *args = sys.argv[1:]
    if mode == "parity":
        pin = json.loads(Path("contracts/reference/billium/manifest.json").read_bytes())
        parity(Path(path), os.environ["GITHUB_SHA"], pin["commit"])
    elif mode == "lcov":
        for crate, (covered, total) in coverage(Path(path), args).items():
            print(f"- {crate} covered {covered} of {total} lines")
    else:
        raise SystemExit("Expected parity or lcov")
