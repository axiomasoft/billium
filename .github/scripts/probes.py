"""Run one deterministic PostgreSQL scenario or check the full set of reports."""

import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from schema_guard import stage_upgrade

SUITES = {
    "hot-queries": ["hot_queries", "query_plans"],
    "schema": ["migration_legacy_adopt", "schema_upgrade"],
    "fault-ledger": [
        "credit_contention",
        "financial_receipts",
        "receivable_corrections",
        "payment_observations",
        "settlements",
        "command_contention",
    ],
    "fault-execution": [
        "callback_capacity",
        "callback_states",
        "callback_custody",
        "execution_admission",
        "reconciliation",
    ],
    "fault-delivery": ["delivery_custody", "feed_handoff", "accounting_stream", "accounting_balance"],
    "fault-usage": ["usage_admission", "usage_correction_smoke", "schedule_smoke", "pricing_smoke"],
    "fault-cutover": [
        "authority_cutover",
        "history_recovery",
        "pg19_multiseller_rls_catalog_gate",
        "pg19_import_shadow_oracle_and_cutover",
    ],
    "fault-host": ["signed_seller_recovery", "ledger_http", "host_spi", "laravel_documents"],
    "fault-remote": ["host_spi", "runtime_smoke", "accounting_wakeup"],
    "fault-isolation": ["tenant_topologies", "module_lifecycle", "authority_routing"],
}
SERVER = {"fault-cutover", "fault-host", "fault-remote"}
LOAD = {
    f"load-{scenario}-{width}": (scenario, width, 20)
    for scenario in ("hot", "spread", "tenants")
    for width in (1, 10, 20)
}
LOAD["smoke-spread"] = ("spread", 2, 1)
LOAD["smoke-tenants"] = ("tenants", 3, 1)


def cases(profile):
    if profile == "deep":
        return [*SUITES, *LOAD]
    if profile in ("rust", "routine"):
        return ["schema", "smoke-spread", "smoke-tenants"]
    if profile == "docs":
        return []
    raise ValueError(f"Unknown profile {profile}")


def targets(case):
    return ["command_contention"] if case in LOAD else SUITES[case]


def repeats(case):
    return 3 if case.startswith("fault-") else 1


def positive(value):
    return type(value) is int and value > 0


def check_metrics(case, data):
    scenario, width, rounds = LOAD[case]
    n = width * rounds
    required = {
        "width": width,
        "rounds": rounds,
        "operations": 3 * n,
        "committed": n,
        "replays": n,
        "conflicts": n,
    }
    if data["scenario"] != scenario or any(
        not positive(data[k]) or data[k] != v for k, v in required.items()
    ):
        raise ValueError(f"{case}: inconsistent financial command counts")
    for outcome in ("all", "committed", "replays", "conflicts"):
        sample = data if outcome == "all" else data["by_outcome"][outcome]
        timing = [sample[k] for k in ("p50_us", "p95_us", "p99_us")] + [data["elapsed_us"]]
        if not all(map(positive, timing)) or sorted(timing) != timing:
            raise ValueError(f"{case}: inconsistent {outcome} latencies")


def counts(suites, log):
    """Match each requested executable with its own unfiltered libtest result."""
    found = {}
    pending = None
    for line in log.splitlines():
        target = re.match(r"\s*Running tests/(\w+)\.rs \(", line)
        if target:
            if pending or target[1] in found:
                raise ValueError("Incomplete or duplicate Cargo target")
            pending = target[1]
        elif line.startswith("test result:"):
            result = re.match(
                r"test result: ok\. ([1-9]\d*) passed; 0 failed; 0 ignored; "
                r"0 measured; 0 filtered out;",
                line,
            )
            if not pending or not result:
                raise ValueError(f"{pending}: missing tests, failure or skip")
            found[pending] = int(result[1])
            pending = None
    if pending or set(found) != set(suites):
        raise ValueError(f"Expected {suites}, got {found}")
    return found


def run_tests(case, env):
    package = "billium-server" if case in SERVER else "billium-store-pg"
    args = ["cargo", "test", "--locked", "--no-fail-fast", "-p", package]
    if case == "fault-remote":
        args.extend(["--features", "remote"])
    for suite in targets(case):
        args.extend(["--test", suite])
    if case in SERVER:
        env.update(BILLIUM_HOST_SPI_CLIENT="laravel", BILLIUM_LEDGER_SMOKE_CLIENT="laravel")
        args.extend(["--", "--include-ignored"])
    runs = []
    for i in range(repeats(case)):
        print(f"{case} pass {i + 1}/{repeats(case)}", flush=True)
        started = time.monotonic_ns()
        # Forward diagnostics even if the runner reaches its wall-clock limit.
        with subprocess.Popen(
            args, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
        ) as process:
            log = []
            for line in process.stdout:
                print(line, end="", flush=True)
                if line.lstrip().startswith(("Running tests/", "test result:")):
                    log.append(line)
            if process.wait():
                raise subprocess.CalledProcessError(process.returncode, args)
        runs.append(
            {
                "passed": counts(targets(case), "".join(log)),
                "duration_ms": (time.monotonic_ns() - started) // 1_000_000,
            }
        )
    return runs


def identity(case):
    return {
        "case": case,
        "sha": os.environ["GITHUB_SHA"],
        "base": os.environ["BASE_SHA"],
        "run": os.environ["GITHUB_RUN_ID"],
        "format": 1,
    }


def check_report(case, report):
    if any(report[k] != v for k, v in identity(case).items()):
        raise ValueError(f"{case}: wrong report, revision or workflow run")
    if not positive(report["attempt"]) or report["attempt"] > int(os.environ["GITHUB_RUN_ATTEMPT"]):
        raise ValueError(f"{case}: invalid workflow attempt")
    runs = report["passes"]
    if len(runs) != repeats(case):
        raise ValueError(f"{case}: incomplete repetitions")
    for run in runs:
        seen = run["passed"]
        if (
            set(seen) != set(targets(case))
            or not all(map(positive, seen.values()))
            or seen != runs[0]["passed"]
            or not positive(run["duration_ms"])
        ):
            raise ValueError(f"{case}: incomplete test evidence")
    if case in LOAD:
        check_metrics(case, report["metrics"])
    if case == "hot-queries":
        sample = report["metrics"]
        times = [sample[k] for k in ("p50_us", "p95_us", "p99_us")]
        if (
            sample["scenario"] != "balance_drift"
            or sample["rows"] != 1_000_000
            or sample["samples"] != 20
            or not all(map(positive, times))
            or times != sorted(times)
        ):
            raise ValueError("Invalid balance drift measurements")


def run(case, root):
    if case not in cases(os.environ["PROFILE"]):
        raise ValueError("Scenario outside the selected profile")
    report = dict(identity(case), attempt=int(os.environ["GITHUB_RUN_ATTEMPT"]))
    env = {k: v for k, v in os.environ.items() if not k.startswith(("BILLIUM_LOAD_", "BILLIUM_BALANCE_"))}
    env.pop("BILLIUM_BASE_DYNAMIC_SCHEMA", None)
    env["CARGO_TERM_COLOR"] = "never"
    with tempfile.TemporaryDirectory() as work:
        if case == "schema":
            env["BILLIUM_BASE_DYNAMIC_SCHEMA"] = str(stage_upgrade(report["base"], Path(work)))
        raw = Path(work) / "metrics.json"
        if case == "hot-queries":
            env.update(BILLIUM_BALANCE_REPORT=str(raw), BILLIUM_BALANCE_ROWS="1000000")
        if case in LOAD:
            scenario, width, rounds = LOAD[case]
            env.update(
                BILLIUM_LOAD_REPORT=str(raw),
                BILLIUM_LOAD_SCENARIO=scenario,
                BILLIUM_LOAD_WIDTH=str(width),
                BILLIUM_LOAD_ROUNDS=str(rounds),
            )
        report["passes"] = run_tests(case, env)
        if case in LOAD or case == "hot-queries":
            report["metrics"] = json.loads(raw.read_text())
    check_report(case, report)
    root.mkdir(parents=True, exist_ok=True)
    with (root / "report.json").open("x") as out:
        json.dump(report, out, indent=2)


def verify(profile, root):
    expected = cases(profile)
    found = {p.name for p in root.iterdir()} if root.is_dir() else set()
    extra = found - {"pg-" + case for case in expected}
    if not expected or extra:
        raise ValueError(f"Expected exactly {expected}, found {sorted(found)}")
    invalid = []
    rows = [
        "### PostgreSQL 19",
        "",
        (
            "| Case | Attempt | Passes | Tests | Wall ms | Calls | Commit / replay / conflict "
            "| Calls/s | p50 / p95 / p99 µs |"
        ),
        "|---|---|---|---|---|---|---|---|---|",
    ]
    outcomes = [
        "",
        "#### Command latency in µs (p50 / p95 / p99)",
        "",
        "| Case | Committed | Replayed | Conflict |",
        "|---|---|---|---|",
    ]
    for case in expected:
        try:
            report = json.loads((root / f"pg-{case}" / "report.json").read_text())
            check_report(case, report)
        except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
            invalid.append(case)
            print(f"{case}: {error}", file=sys.stderr)
            rows.append(f"| {case} | missing or invalid | – | – | – | – | – | – | – |")
            continue
        runs = report["passes"]
        tests = sum(sum(r["passed"].values()) for r in runs)
        ms = sum(r["duration_ms"] for r in runs)
        label = case
        details = "– | – | – | –"
        if case == "hot-queries":
            m = report["metrics"]
            label = f"Balance drift ({m['rows']:,} checkpoints)"
            details = f"{m['samples']} | – | – | {m['p50_us']} / {m['p95_us']} / {m['p99_us']}"
        elif case in LOAD:
            m = report["metrics"]
            per_second = m["operations"] * 1_000_000 // m["elapsed_us"]
            details = (
                f"{m['operations']} | {m['committed']} / {m['replays']} / {m['conflicts']}"
                f" | {per_second} | {m['p50_us']} / {m['p95_us']} / {m['p99_us']}"
            )
            columns = [case]
            for name in ("committed", "replays", "conflicts"):
                sample = m["by_outcome"][name]
                columns.append(f"{sample['p50_us']} / {sample['p95_us']} / {sample['p99_us']}")
            outcomes.append("| " + " | ".join(columns) + " |")
        rows.append(f"| {label} | {report['attempt']} | {len(runs)} | {tests} | {ms} | {details} |")
    rows.extend(outcomes)
    print("\n".join(rows))
    if os.getenv("GITHUB_STEP_SUMMARY"):
        with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a") as out:
            print("\n".join(rows), file=out)
    if invalid:
        raise ValueError("Missing or invalid reports: " + ", ".join(invalid))


if __name__ == "__main__":
    reports = Path(os.environ["REPORTS"])
    if sys.argv[1:] == ["run"]:
        run(os.environ["PROBE"], reports)
    elif sys.argv[1:] == ["verify"]:
        verify(os.environ["PROFILE"], reports)
    else:
        sys.exit("Expected run or verify")
