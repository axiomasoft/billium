import json
import subprocess
import tempfile
import unittest
from pathlib import Path

from release_parity import (
    FINBRIDGE_VECTORS,
    finbridge_vector,
    input_digests,
    report_path,
    sha256,
    source_identity,
    verify_input_digests,
)


class FinBridgeReferenceTest(unittest.TestCase):
    def test_reference_has_both_expected_digests(self):
        vector = finbridge_vector(FINBRIDGE_VECTORS)
        self.assertEqual(vector["expectedSourceFactRef"], vector["envelopeWithoutRootDigest"]["sourceFactRef"])
        self.assertEqual(vector["envelopeWithoutRootDigest"]["specRevision"], "2026-12")
        self.assertEqual(json.loads(vector["expectedEnvelopeJcs"]), vector["envelopeWithoutRootDigest"])
        self.assertEqual(json.loads(vector["expectedSourceFactTupleJcs"]), vector["sourceFactKeyTuple"])
        self.assertEqual(sha256(vector["expectedSourceFactTupleJcs"].encode()), vector["expectedSourceFactRef"])
        self.assertEqual(sha256(vector["expectedEnvelopeJcs"].encode()), vector["expectedEnvelopeDigest"])

    def test_changed_reference_is_rejected(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "changed.json"
            path.write_bytes(FINBRIDGE_VECTORS.read_bytes() + b"\n")
            with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                finbridge_vector(path)


class SourceIdentityTest(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.git("init", "--quiet")
        self.git("config", "user.name", "Qualification Test")
        self.git("config", "user.email", "qualification@example.test")
        (self.root / ".gitignore").write_text("ignored/\n")
        (self.root / "source").write_text("original\n")
        self.git("add", ".")
        self.git("commit", "--quiet", "-m", "test input")

    def git(self, *args):
        return subprocess.check_output(["git", "-C", self.root, *args])

    def identity(self, working_tree=True):
        return source_identity(self.root, working_tree, str.encode)

    def test_candidate_requires_clean_checkout(self):
        identity = self.identity(False)
        self.assertEqual(identity["evidence_kind"], "candidate-release")
        self.assertEqual(identity["candidate_sha"], self.git("rev-parse", "HEAD").decode().strip())
        (self.root / "untracked").write_text("new\n")
        with self.assertRaisesRegex(ValueError, "clean candidate"):
            self.identity(False)

    def test_working_tree_records_content_without_candidate_claim(self):
        initial = self.identity()
        self.assertIsNone(initial["candidate_sha"])
        self.assertEqual(initial["evidence_kind"], "working-tree-qualification")
        self.assertEqual(initial, self.identity())
        (self.root / "source").write_text("changed\n")
        changed = self.identity()
        self.assertNotEqual(initial["source_tree_digest"], changed["source_tree_digest"])
        self.assertEqual(initial["base_sha"], changed["base_sha"])
        (self.root / "new source").write_text("added\n")
        self.assertNotEqual(changed, self.identity())
        self.assertIn("new source", [entry["path"] for entry in self.identity()["source_files"]])

    def test_modes_deletions_and_symlink_targets_are_preserved(self):
        initial = self.identity()
        (self.root / "source").chmod(0o755)
        self.assertNotEqual(initial["source_tree_digest"], self.identity()["source_tree_digest"])
        (self.root / "source").unlink()
        missing = next(entry for entry in self.identity()["source_files"] if entry["path"] == "source")
        self.assertEqual(missing, {"path": "source", "mode": "missing", "digest": None})
        (self.root / "link").symlink_to("missing-target")
        linked = self.identity()
        (self.root / "link").unlink()
        (self.root / "link").symlink_to("different-target")
        self.assertNotEqual(linked["source_tree_digest"], self.identity()["source_tree_digest"])

    def test_ignored_outputs_do_not_change_manifest(self):
        initial = self.identity()
        (self.root / "ignored").mkdir()
        (self.root / "ignored" / "cache").write_text("cache\n")
        self.assertEqual(initial, self.identity())

    def test_manifest_uses_supplied_canonicalizer(self):
        inputs = []

        def capture(raw):
            inputs.append(json.loads(raw))
            return b"canonical-manifest"

        identity = source_identity(self.root, True, capture)
        self.assertEqual(inputs, [identity["source_files"]])

    def test_report_must_be_outside_checkout_including_symlink(self):
        with self.assertRaisesRegex(ValueError, "outside"):
            report_path(self.root / "report.json", self.root)
        (self.root / "alias").symlink_to(self.root, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "outside"):
            report_path(self.root / "alias" / "report.json", self.root)
        outside = self.root.parent / "qualification-report.json"
        self.assertEqual(report_path(outside, self.root), outside)

    def test_external_input_replacements_refuse_publication(self):
        adapter = self.root / "adapter"
        transcript = self.root / "ct-report.json"
        for changed in (adapter, transcript):
            with self.subTest(changed=changed.name):
                adapter.write_bytes(b"original executable")
                transcript.write_bytes(b'{"status":"passed"}')
                captured = input_digests((adapter, transcript))
                verify_input_digests(captured)
                replacement = self.root / "replacement"
                replacement.write_bytes(b"different bytes")
                replacement.replace(changed)
                with self.assertRaisesRegex(ValueError, "input changed during execution"):
                    verify_input_digests(captured)

    def test_external_input_deletion_refuses_publication(self):
        transcript = self.root / "ct-report.json"
        transcript.write_bytes(b'{"status":"passed"}')
        captured = input_digests((transcript,))
        transcript.unlink()
        with self.assertRaisesRegex(ValueError, "input changed during execution"):
            verify_input_digests(captured)


if __name__ == "__main__":
    unittest.main()
