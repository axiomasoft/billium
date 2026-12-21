#!/usr/bin/env python3
"""Replay selected release scenarios and emit one JSON evidence report."""

import argparse
import hashlib
import json
import os
import stat
import subprocess
import sys
import time
from pathlib import Path

sys.dont_write_bytecode = True
from money_parity import ROOT, VECTOR_ID, check_source

FINBRIDGE_ID = "JCS-FINBRIDGE-SOURCE-FACT-REF-009"
# Keep the historical source commit in per-scenario reports. Qualification
# now reads the byte-pinned local corpus, without accessing that repository.
FINBRIDGE_SOURCE_SHA = "e7a9319314fff6faea296c6f0b537ba1861db5fb"
FINBRIDGE_VECTORS = ROOT / "plan/materials/schemas/rfc8785-jcs-and-source-fact-ref-vectors.json"
FINBRIDGE_DIGEST = "sha256:3e6ad23b7af755ee4b59937b07b9be33893c2c4c89772bbd42437cd3847f3019"
VECTOR_IDS = (VECTOR_ID, "canon/digest/unicode-key-order", "canon/digest/nested-digest-kept")
SPEC = "2027-01"
SMOKE_SECONDS = 5


def git(repo, *args):
    return subprocess.check_output(["git", "--no-optional-locks", "-C", repo, *args])


def pinned(repo, commit, path):
    return git(repo, "show", f"{commit}:{path}")


def sha256(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def input_digests(paths):
    return {path: sha256(path.read_bytes()) for path in paths}


def verify_input_digests(expected):
    for path, digest in expected.items():
        if not path.is_file() or sha256(path.read_bytes()) != digest:
            raise ValueError(f"qualification input changed during execution: {path}")


def source_identity(root, working_tree, canonicalize):
    base = git(root, "rev-parse", "HEAD").decode().strip()
    if not working_tree:
        if git(root, "status", "--porcelain"):
            raise ValueError("run the release evidence gate from a clean candidate checkout")
        return {"evidence_kind": "candidate-release", "candidate_sha": base}
    paths = sorted(set(git(root, "ls-files", "--cached", "--others", "--exclude-standard", "-z")
                       .decode().rstrip("\0").split("\0")) - {""})
    files = []
    for relative in paths:
        path = root / relative
        try:
            mode = path.lstat().st_mode
        except FileNotFoundError:
            files.append({"path": relative, "mode": "missing", "digest": None})
            continue
        if stat.S_ISLNK(mode):
            data = os.fsencode(os.readlink(path))
            kind = "symlink"
        elif stat.S_ISREG(mode):
            data = path.read_bytes()
            kind = "file"
        else:
            raise ValueError(f"unsupported source entry: {relative}")
        files.append({"path": relative, "kind": kind,
                      "mode": oct(stat.S_IMODE(mode)), "digest": sha256(data)})
    return {"evidence_kind": "working-tree-qualification", "candidate_sha": None,
            "base_sha": base, "source_tree_digest": sha256(canonicalize(json.dumps(files))),
            "source_files": files}


def report_path(path, root):
    resolved = path.resolve()
    if resolved.is_relative_to(root.resolve()):
        raise ValueError("write qualification reports outside the source checkout")
    return resolved


def finbridge_vector(path):
    raw = path.read_bytes()
    if sha256(raw) != FINBRIDGE_DIGEST:
        raise ValueError("FinBridge reference vector checksum mismatch")
    vector, = (v for v in json.loads(raw)["vectors"] if v["vectorId"] == FINBRIDGE_ID)
    return vector


def release_vectors(donor, source_sha, schemas, resolve_golden, first_error):
    corpus = []
    for scenario in VECTOR_IDS:
        fixture = json.loads(pinned(donor, source_sha, f"fixtures/vectors/{scenario}.json"))
        problem = first_error(schemas.vector, fixture)
        if problem or fixture["id"] != scenario:
            raise ValueError(f"{scenario}: {problem or 'fixture id mismatch'}")
        expected = resolve_golden(fixture["expect"], donor / "fixtures/golden")
        corpus.append((fixture, expected, source_sha))
    vector = finbridge_vector(FINBRIDGE_VECTORS)
    script = [
        {"op": op, "args": {"json_text": json.dumps(vector[key])}}
        for key in ("sourceFactKeyTuple", "envelopeWithoutRootDigest")
        for op in ("canon.canonicalize", "canon.digest")
    ]
    outputs = [
        {"ok": {key: vector[name]}}
        for key, name in [
            ("text", "expectedSourceFactTupleJcs"),
            ("digest", "expectedSourceFactRef"),
            ("text", "expectedEnvelopeJcs"),
            ("digest", "expectedEnvelopeDigest"),
        ]
    ]
    corpus.append(({"id": FINBRIDGE_ID, "spec_refs": ["ADR-066", "S03.02 §2.2"],
                    "given": {}, "script": script,
                    "input_revision": vector["envelopeWithoutRootDigest"]["specRevision"]},
                   outputs, FINBRIDGE_SOURCE_SHA))
    return corpus


def owners(raw):
    result = {}
    migrations = {}
    for module in json.loads(raw)["modules"]:
        for table in module["ownedTables"]:
            if table in result:
                raise ValueError(f"duplicate source table owner: {table}")
            result[table] = module["moduleId"]
        for migration in module["migrationIdentities"]:
            identity = migration["id"]
            if identity in migrations:
                raise ValueError(f"duplicate source migration: {identity}")
            migrations[identity] = {
                "owner": module["moduleId"], "version": migration["version"],
                "checksum": migration["checksum"],
            }
    if len(result) != 153 or len(migrations) != 34:
        raise ValueError("pinned source catalog must account for 153 tables and 34 migrations")
    return result, migrations


def selected(value, selector):
    for key in selector.split("."):
        if key == "#":
            value = len(value)
        else:
            value = value[int(key) if isinstance(value, list) else key]
    return value


def ct_evidence(donor, source_sha, report_path, row):
    checker = donor / "conformance/consumers/bridge/check-report.py"
    subprocess.run([sys.executable, checker, "--report", report_path], check=True,
                   stdout=sys.stderr)
    report = json.loads(report_path.read_bytes())
    if (report["boundary"] != "loopback" or report["status"] != "passed"
            or report["producer"]["commitHash"] != source_sha
            or report["consumer"]["commitHash"] != source_sha):
        raise ValueError("expected a passing loopback run at the pinned producer and consumer SHA")
    cases = {case["id"]: case for case in report["results"]}
    for number in range(1, 21):
        scenario = f"CT-{number:02}"
        path = f"fixtures/integration/consumer/vectors/{scenario}.json"
        fixture = json.loads(pinned(donor, source_sha, path))
        case = cases[scenario]
        if case["status"] != "pass":
            raise ValueError(f"{scenario}: incomplete loopback run")
        context = {"specHash": report["consumer"]["specHash"]}
        for step, evidence in zip(fixture["steps"], case["transcript"], strict=True):
            if (step["name"], step["op"], step["target"]) != (
                    evidence["step"], evidence["op"], evidence["target"]):
                raise ValueError(f"{scenario}: transcript differs from the pinned steps")
            expected = {
                selector: selected(context, value["$ref"])
                if isinstance(value, dict) and set(value) == {"$ref"} else value
                for selector, value in step["expect"].items()
            }
            actual = {selector: selected(evidence["observed"], selector) for selector in expected}
            context[step["name"]] = evidence["observed"]
            result = row("php-loopback", report["consumer"]["specRevision"],
                         f"{scenario}/{step['name']}", expected, actual, [path],
                         input_revision=report["producer"]["specRevision"])
            result.update(boundary=evidence["boundary"], evidence_class=evidence["evidence_class"])
            yield result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--donor", type=Path, required=True)
    parser.add_argument("--rust-adapter", type=Path, required=True)
    parser.add_argument("--dart", default="dart", help="standalone Dart VM executable")
    parser.add_argument("--ct-report", type=Path, required=True, help="pinned consumer loopback transcript")
    parser.add_argument("--working-tree", action="store_true",
                        help="qualify content-addressed working files without claiming a candidate SHA")
    parser.add_argument("--report", type=Path, help="write JSON outside the checkout; required with --working-tree")
    args = parser.parse_args()
    if args.working_tree and args.report is None:
        parser.error("--working-tree requires --report outside the source checkout")
    from jsonschema import Draft202012Validator
    from referencing.jsonschema import DRAFT202012

    output = report_path(args.report, ROOT) if args.report else None
    donor = args.donor.resolve()
    adapter = args.rust_adapter.resolve()
    pin = json.loads((ROOT / "contracts/reference/billium/manifest.json").read_text())
    source_sha = pin["commit"]
    check_source(donor, source_sha)
    sys.path[:0] = [str(donor / f"conformance/{path}") for path in ("runner", "oracles/jcs")]
    from oracle import canonicalize
    from protocol import Schemas, Session, first_error
    from vectors import compare, resolve_golden, same

    identity = source_identity(ROOT, args.working_tree, canonicalize)
    candidate = identity["candidate_sha"]
    external_inputs = input_digests((adapter, args.ct_report))

    def row(client, revision, scenario, expected, actual, refs, source=source_sha, input_revision=SPEC):
        return {
            "client": client, "client_revision": revision, "input_revision": input_revision,
            "source_sha": source, "candidate_sha": candidate, "scenario": scenario, "spec_refs": refs,
            "expected": expected, "actual": actual, "digest": sha256(canonicalize(json.dumps(actual))),
            "status": "pass" if same(expected, actual) else "fail",
        }

    schemas = Schemas(donor / "specs/versions/0.3.0/schema")
    corpus = release_vectors(donor, source_sha, schemas, resolve_golden, first_error)
    vector_schema = json.loads(json.dumps(schemas.vector.schema))
    vector_schema["$defs"]["profile"]["enum"].append("rust")
    vector_schema["$defs"]["op"]["enum"].append("module.check")
    registry = schemas.registry.with_resource(vector_schema["$id"], DRAFT202012.create_resource(vector_schema))
    schemas.message = Draft202012Validator(schemas.message.schema, registry=registry)
    config = json.loads((donor / "conformance/adapters.json").read_text())
    dart_config = "conformance/adapters/dart/.dart_tool/package_config.json"
    commands = {
        "php": config["php"]["cmd"],
        "dart": [args.dart, f"--packages={dart_config}", config["dart"]["cmd"][-1]],
        "rust": [str(adapter), "--release-parity"],
    }
    fixture = json.loads((ROOT / "conformance/release-compositions.json").read_text())
    profiles = [
        ({"profile": profile["id"], "modules": profile["enabled"], "server": profile["server"],
          "ports": fixture["basePorts"] + (fixture["executionPorts"] if profile["execution"] else []) + profile["ports"]},
         {"order": profile["expected_order"]})
        for profile in fixture["profiles"]
    ]
    rows = []
    started = time.monotonic()
    for client, command in commands.items():
        session = Session(command, donor, client, schemas, timeout=SMOKE_SECONDS)
        try:
            ready = session.start()
            revision = ready["spec_rev"]
            if revision != pin["specRevision"]:
                raise ValueError(f"{client}: unexpected revision {revision}")
            for doc, expected, source in corpus:
                script = doc["script"]
                if any(step["op"] not in ready["ops"] for step in script):
                    raise ValueError(f"{client}: required operations missing for {doc['id']}")
                actual = session.run(doc["id"], doc["given"], script)
                evidence = row(client, revision, doc["id"], expected, actual, doc["spec_refs"],
                               source, doc.get("input_revision", SPEC))
                problem = compare(expected, actual)
                if problem:
                    evidence.update(status="fail", difference=problem)
                rows.append(evidence)
            if client == "rust":
                for inputs, expected in profiles:
                    scenario = inputs["profile"]
                    actual, = session.run(scenario, {}, [{"op": "module.check", "args": inputs}])
                    rows.append(row(client, revision, scenario, {"ok": expected}, actual, [fixture["source"]]))
            if problem := session.stop():
                raise RuntimeError(f"{client}: {problem}")
        finally:
            session.kill()
    actual = json.loads(subprocess.check_output(
        [commands["php"][0], ROOT / "conformance/release-composition.php", donor],
        input=json.dumps([inputs for inputs, _ in profiles]).encode(), timeout=SMOKE_SECONDS,
    ))
    for inputs, expected in profiles:
        scenario = inputs["profile"]
        rows.append(row("php", SPEC, scenario, expected, actual[scenario], [fixture["source"]]))
    elapsed = time.monotonic() - started

    path = "specs/modules.json"
    expected_tables, expected_migrations = owners(pinned(donor, source_sha, path))
    actual_tables, actual_migrations = owners((ROOT / "contracts/reference/billium" / path).read_bytes())
    for scenario, expected, actual in (
        ("ownedTables", expected_tables, actual_tables),
        ("migrationIdentities", expected_migrations, actual_migrations),
    ):
        rows.append(row("rust-catalog", SPEC, scenario, expected, actual, [path]))

    rows.extend(ct_evidence(donor, source_sha, args.ct_report, row))

    readiness_path = "conformance/integration-readiness.json"
    readiness = json.loads(pinned(donor, source_sha, readiness_path))
    open_gates = [gate["id"] for gate in readiness["gates"] if gate["state"] == "pending"]
    inputs = ["fixtures/coverage.json", "specs/requirements.json", "conformance/compatibility/matrix.json",
              "fixtures/integration/consumer/vectors/CT-20.json",
              "conformance/import/migration-drill-manifest.json", readiness_path]
    report = {
        **identity, "source_sha": source_sha, "finbridge_vectors_digest": FINBRIDGE_DIGEST,
        "adapter_digest": external_inputs[adapter], "smoke_seconds": elapsed,
        "smoke_pass": elapsed < SMOKE_SECONDS,
        "runtimes": {
            client: subprocess.check_output([commands[client][0], "--version"], text=True,
                                            stderr=subprocess.STDOUT, timeout=SMOKE_SECONDS).splitlines()[0]
            for client in ("php", "dart")
        },
        "source_inputs": {path: sha256(pinned(donor, source_sha, path)) for path in inputs},
        "ct_report_digest": external_inputs[args.ct_report],
        "open_upstream_gates": open_gates, "rows": rows,
    }
    if source_identity(ROOT, args.working_tree, canonicalize) != identity:
        raise ValueError("source checkout changed during qualification; rerun on stable inputs")
    verify_input_digests(external_inputs)
    document = json.dumps(report, ensure_ascii=False, indent=2) + "\n"
    if output:
        output.write_text(document)
    else:
        print(document, end="")
    return 0 if report["smoke_pass"] and all(item["status"] == "pass" for item in rows) else 1


if __name__ == "__main__":
    raise SystemExit(main())
