"""Compute a closed CI plan and verify the actual job results against it."""

import json
import os
import re
import subprocess
import sys
from pathlib import Path

from probes import SERVER, cases

FAST = {"changes", "workflow-lint", "rust-fmt", "repo-gates"}
ALWAYS = {"changes", "workflow-lint", "fast-gate"}
RUST = {
    "rust-fmt",
    "repo-gates",
    "clippy",
    "deny",
    "rust-test",
    "zero-skip",
    "features",
    "msrv",
    "release-build",
    "database",
    "db-report",
}
ALL = ALWAYS | RUST | {"php-lint"}
PROFILES = {"docs": ALWAYS, "rust": ALWAYS | RUST, "routine": ALL, "deep": ALL}
# Reference revision before the seller index upgrade, including on detached tags.
BASELINE = "7242aa5433063d9454590e79ac98c0334bc5b918"


def route(event, scope="", paths=None):
    if event == "workflow_dispatch":
        if scope not in ("routine", "deep"):
            raise ValueError("Invalid manual scope")
        return scope
    if event in ("schedule", "release"):
        return "deep"
    if event in ("push", "merge_group"):
        return "routine"
    if event != "pull_request":
        raise ValueError("Unsupported CI event")
    if not paths:
        return "routine"
    # Unknown paths (including all workflow, contract, deployment, bridge and
    # dependency changes) get both runtimes. Only narrow known safe changes.
    profile = "docs"
    for path in paths:
        if path.startswith("docs/") or path in {"README.md", "PROGRESS.md", "TECH_DEBT.md"}:
            continue
        if path.startswith(("crates/", "migrations/", "architecture/", ".cargo/")):
            profile = "rust"
        else:
            return "routine"
    return profile


def base_revision(candidate):
    if not candidate or candidate == "0" * 40:
        return BASELINE
    if not re.fullmatch("[a-f0-9]{40}", candidate):
        raise ValueError("Invalid base revision")
    subprocess.run(["git", "cat-file", "-e", candidate + "^{commit}"], check=True)
    return candidate


def selection(profile):
    matrix = {"include": [{"case": name, "server": name in SERVER} for name in cases(profile)]}
    return {"profile": profile, "jobs": sorted(PROFILES[profile]), "matrix": matrix}


def plan():
    event = os.environ["GITHUB_EVENT_NAME"]
    base = base_revision(os.getenv("BASE_SHA"))
    paths = None
    if event == "pull_request" and os.getenv("BASE_SHA"):
        # Include deletions and both sides of renames. No path-count limit.
        diff = subprocess.check_output(
            ["git", "diff", "-z", "--no-renames", "--name-only", base, "HEAD"]
        )
        paths = {os.fsdecode(name) for name in diff.split(b"\0") if name}
    profile = route(event, os.getenv("SCOPE"), paths)
    result = dict(selection(profile), base=base)
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        for name, value in result.items():
            text = value if isinstance(value, str) else json.dumps(value, separators=(",", ":"))
            print(f"{name}={text}", file=out)
    print(json.dumps(result, indent=2))
    summary(f"### {profile} · {os.environ['GITHUB_SHA']}\n\n" + ", ".join(result["jobs"]))


def summary(text):
    if os.getenv("GITHUB_STEP_SUMMARY"):
        with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a") as out:
            print(text, file=out)


def failed(profile, statuses, fast=False):
    expected = PROFILES[profile]
    jobs = FAST if fast else ALL
    bad = set(statuses) - jobs
    for job in jobs:
        wanted = "success" if job in expected else "skipped"
        if statuses.get(job) != wanted:
            bad.add(job)
    return sorted(bad)


def gate(fast):
    needs = json.loads(os.environ["RESULTS"])
    outputs = needs["changes"]["outputs"]
    profile = outputs["profile"]
    event = os.environ["GITHUB_EVENT_NAME"]
    if event != "pull_request" and profile != route(event, os.getenv("SCOPE")):
        sys.exit("CI scope differs from its trigger")
    if (
        json.loads(outputs["jobs"]) != sorted(PROFILES[profile])
        or json.loads(outputs["matrix"]) != selection(profile)["matrix"]
    ):
        sys.exit("Incomplete CI plan")
    statuses = {name: job["result"] for name, job in needs.items()}
    errors = failed(profile, statuses, fast)
    rows = ["| Job | Required | Result |", "|---|---|---|"]
    for key in sorted(FAST if fast else ALL):
        rows.append(f"| {key} | {key in PROFILES[profile]} | {statuses.get(key, 'missing')} |")
    summary("\n".join(rows))
    if errors:
        sys.exit("CI gate failed: " + ", ".join(errors))


def canary():
    # Inject a real skipped producer into an otherwise successful deep run.
    # Require the production gate to reject precisely that job.
    if os.environ["PRODUCER"] != "skipped":
        sys.exit("Canary producer must be skipped")
    needs = {job: {"result": "success"} for job in ALL}
    needs["changes"]["outputs"] = {
        k: v if isinstance(v, str) else json.dumps(v) for k, v in selection("deep").items()
    }
    needs["database"]["result"] = os.environ["PRODUCER"]
    env = dict(os.environ, GITHUB_EVENT_NAME="schedule", RESULTS=json.dumps(needs))
    env.pop("GITHUB_STEP_SUMMARY", None)
    test = subprocess.run(
        [sys.executable, "-B", __file__, "gate"], check=False, env=env, capture_output=True, text=True
    )
    if test.returncode != 1 or test.stderr.strip() != "CI gate failed: database":
        sys.exit(f"Gate did not detect the skipped producer: {test.stderr}")
    print("CI gate rejected the missing database checks")


if __name__ == "__main__":
    if sys.argv[1:] == ["plan"]:
        plan()
    elif sys.argv[1:] == ["canary"]:
        canary()
    elif sys.argv[1:] in (["fast"], ["gate"]):
        gate(sys.argv[1] == "fast")
    else:
        sys.exit("Expected plan, fast, gate or canary")
