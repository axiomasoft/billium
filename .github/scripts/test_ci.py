"""Fast checks for the workflow contract. No network, Cargo or Docker."""

import hashlib
import io
import json
import os
import re
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

import probes
import schema_guard

import plan


class Routing(unittest.TestCase):
    def test_scopes(self):
        for event in ("schedule", "release"):
            self.assertEqual(plan.route(event), "deep")
        for event in ("push", "merge_group"):
            self.assertEqual(plan.route(event), "routine")
        for scope in ("routine", "deep"):
            self.assertEqual(plan.route("workflow_dispatch", scope), scope)
        for event in ("workflow_dispatch", "unrecognized"):
            with self.assertRaises(ValueError):
                plan.route(event)
        for path in ("crates/x", "migrations/x", "architecture/x", ".cargo/x"):
            self.assertEqual(plan.route("pull_request", paths=["docs/x", path]), "rust")
        self.assertEqual(plan.route("pull_request", paths=["docs/x", "README.md"]), "docs")
        for paths in (
            [],
            ["bridges/x"],
            [".github/workflows/ci.yml"],
            ["future/x"],
            ["docs/x", "contracts/x"],
            ["crates/x", "Cargo.lock"],
        ):
            self.assertEqual(plan.route("pull_request", paths=paths), "routine")

    def test_workflow_and_both_gates_agree(self):
        workflow = (Path(__file__).parents[1] / "workflows/ci.yml").read_text().split("\njobs:\n")[1]
        jobs = re.findall(r"^  ([a-z-]+):$", workflow, re.MULTILINE)
        self.assertCountEqual(jobs, plan.ALL | {"ci-gate"})
        for gate, expected in (("ci-gate", plan.ALL), ("fast-gate", plan.FAST)):
            spec = workflow.split(f"  {gate}:\n")[1].split("    runs-on:")[0]
            self.assertIn("if: always()", spec)
            self.assertCountEqual(re.findall(r"^      - ([a-z-]+)$", spec, re.MULTILINE), expected)

    def test_required_jobs_cannot_disappear(self):
        for profile, required in plan.PROFILES.items():
            for fast, jobs in ((True, plan.FAST), (False, plan.ALL)):
                valid = {j: "success" if j in required else "skipped" for j in jobs}
                self.assertEqual(plan.failed(profile, valid, fast), [])
                for job in jobs:
                    missing = valid.copy()
                    del missing[job]
                    self.assertEqual(plan.failed(profile, missing, fast), [job])
                    for wrong in {"success", "skipped", "failure", "cancelled"} - {valid[job]}:
                        self.assertEqual(plan.failed(profile, {**valid, job: wrong}, fast), [job])
                self.assertEqual(plan.failed(profile, dict(valid, extra="success"), fast), ["extra"])

    def test_canary_calls_the_real_gate(self):
        with patch.dict(os.environ, PRODUCER="skipped"):
            plan.canary()

    def test_schedule_cannot_drop_the_load_matrix(self):
        complete = plan.selection("deep")
        outputs = {k: v if isinstance(v, str) else json.dumps(v) for k, v in complete.items()}
        needs = {job: {"result": "success"} for job in plan.ALL}
        needs["changes"]["outputs"] = outputs
        with patch.dict(os.environ, GITHUB_EVENT_NAME="schedule", GITHUB_STEP_SUMMARY=""):
            os.environ["RESULTS"] = json.dumps(needs)
            plan.gate(False)
            outputs["matrix"] = json.dumps(plan.selection("routine")["matrix"])
            os.environ["RESULTS"] = json.dumps(needs)
            with self.assertRaisesRegex(SystemExit, "Incomplete CI plan"):
                plan.gate(False)

    def test_matrix_has_every_scenario_and_test_target(self):
        self.assertEqual(probes.cases("docs"), [])
        self.assertEqual(probes.cases("routine"), probes.cases("rust"))
        self.assertEqual(probes.cases("rust"), ["schema", "smoke-spread", "smoke-tenants"])
        deep = probes.cases("deep")
        self.assertEqual(len(set(deep)), len(deep))
        self.assertIn("hot-queries", deep)
        self.assertCountEqual(probes.targets("hot-queries"), ["query_plans", "hot_queries"])
        for mode in ("hot", "spread", "tenants"):
            for width in (1, 10, 20):
                self.assertIn(f"load-{mode}-{width}", deep)
        for case in deep:
            package = "billium-server" if case in probes.SERVER else "billium-store-pg"
            for suite in probes.targets(case):
                crate_dir = "kernel" if package == "billium-core" else package.removeprefix("billium-")
            self.assertTrue(Path(f"crates/{crate_dir}/tests/{suite}.rs").is_file(), suite)


class Evidence(unittest.TestCase):
    def setUp(self):
        env = patch.dict(
            os.environ,
            GITHUB_SHA="a" * 40,
            BASE_SHA=plan.BASELINE,
            GITHUB_RUN_ID="100",
            GITHUB_RUN_ATTEMPT="2",
            GITHUB_STEP_SUMMARY="",
        )
        env.start()
        self.addCleanup(env.stop)

    def report(self, case):
        counts = dict.fromkeys(probes.targets(case), 1)
        passes = [{"passed": counts, "duration_ms": 1} for _ in range(probes.repeats(case))]
        data = dict(probes.identity(case), attempt=1, passes=passes)
        if case in probes.LOAD:
            mode, width, rounds = probes.LOAD[case]
            n = rounds * width
            data["metrics"] = {
                "scenario": mode,
                "width": width,
                "rounds": rounds,
                "operations": 3 * n,
                "committed": n,
                "replays": n,
                "conflicts": n,
                "elapsed_us": 1000,
                "p50_us": 1,
                "p95_us": 5,
                "p99_us": 10,
                "by_outcome": {
                    k: {"p50_us": 1, "p95_us": 5, "p99_us": 10}
                    for k in ("committed", "replays", "conflicts")
                },
            }
        if case == "hot-queries":
            data["metrics"] = {
                "scenario": "balance_drift", "rows": 1_000_000, "samples": 20,
                "p50_us": 10, "p95_us": 20, "p99_us": 25,
            }
        return data

    def test_balance_report_requires_full_cardinality_and_ordered_samples(self):
        for key, wrong in (
            ("rows", 8192), ("samples", 1), ("scenario", "spread"),
            ("p50_us", True), ("p95_us", 26), ("p99_us", 0),
        ):
            with self.subTest(key=key):
                data = self.report("hot-queries")
                data["metrics"][key] = wrong
                with self.assertRaises(ValueError):
                    probes.check_report("hot-queries", data)

    def test_all_reports_are_required(self):
        with tempfile.TemporaryDirectory() as work, redirect_stdout(io.StringIO()):
            root = Path(work)
            for case in probes.cases("deep"):
                dest = root / ("pg-" + case)
                dest.mkdir()
                (dest / "report.json").write_text(json.dumps(self.report(case)))
            probes.verify("deep", root)
            dest.rename(root / "pg-unexpected")
            with self.assertRaises(ValueError):
                probes.verify("deep", root)

    def test_mixed_runs_and_missing_repetitions(self):
        case = "fault-execution"
        data = self.report(case)
        for key, value in (
            ("attempt", 3),
            ("sha", "b" * 40),
            ("run", "99"),
            ("case", "schema"),
            ("base", "a" * 40),
            ("passes", data["passes"][:2]),
        ):
            with self.assertRaises(ValueError):
                probes.check_report(case, {**data, key: value})
        del data["passes"][0]["passed"]["callback_states"]
        with self.assertRaises(ValueError):
            probes.check_report(case, data)

    def test_partial_summary_survives_a_failed_scenario(self):
        with tempfile.TemporaryDirectory() as work, redirect_stderr(io.StringIO()):
            root = Path(work)
            dest = root / "pg-schema"
            dest.mkdir()
            (dest / "report.json").write_text(json.dumps(self.report("schema")))
            with (
                redirect_stdout(io.StringIO()) as summary,
                self.assertRaisesRegex(ValueError, "smoke-spread, smoke-tenants"),
            ):
                probes.verify("routine", root)
            self.assertIn("| schema | 1 | 1 | 2 |", summary.getvalue())
            self.assertIn("| smoke-tenants | missing or invalid", summary.getvalue())

    def test_wrong_load_metrics(self):
        case = "load-hot-1"
        metrics = self.report(case)["metrics"]
        for key, value in (
            ("width", True),
            ("scenario", "tenants"),
            ("rounds", 10),
            ("operations", 0),
            ("conflicts", 21),
            ("committed", 19),
            ("replays", 19),
            ("elapsed_us", 0),
            ("p95_us", 11),
            ("p50_us", -1),
        ):
            with self.assertRaises(ValueError):
                probes.check_metrics(case, {**metrics, key: value})
        metrics["by_outcome"]["replays"]["p99_us"] = 4
        with self.assertRaises(ValueError):
            probes.check_metrics(case, metrics)

    def test_each_requested_binary_must_run_tests(self):
        log = (
            "     Running tests/target.rs (target/debug/deps/target)\n"
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;"
        )
        self.assertEqual(probes.counts(["target"], log), {"target": 1})
        for malformed in (
            "",
            log + "\n" + log,
            log.replace("1 passed", "0 passed"),
            log.replace("0 ignored", "1 ignored"),
            log.replace("0 filtered", "1 filtered"),
            log.replace("target.rs", "extra.rs"),
            log.splitlines()[0],
        ):
            with self.assertRaises(ValueError):
                probes.counts(["target"], malformed)


class Migrations(unittest.TestCase):
    def test_prefix_files_and_digests_are_checked_independently(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            for d in ("pg19", "platform"):
                (root / d).mkdir()
            rows = []
            for n in (1, 2):
                sql = root / "platform" / f"000{n}_fixture.sql"
                sql.write_text(f"SELECT {n}")
                (root / "pg19" / sql.name).symlink_to(sql)
                rows.append(
                    {
                        "file": sql.name,
                        "version": n,
                        "sha256": hashlib.sha256(sql.read_bytes()).hexdigest(),
                    }
                )
            (root / "manifest.json").write_text(json.dumps({"migrations": rows}))
            schema_guard.validate(root, rows[:1])
            with self.assertRaises(ValueError):
                schema_guard.validate(root, rows[::-1])
            sql.write_text("SELECT 3")
            with self.assertRaises(ValueError):
                schema_guard.validate(root, rows[:1])
