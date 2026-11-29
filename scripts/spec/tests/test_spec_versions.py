"""Physical version directories and public wire revision identifiers have separate lifetimes."""
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from spec_versions import DEFAULT_REVISION, ROOT, VERSIONS_PATH, current_revision_dir, read_index, revision_dir, wire_revision


class SpecVersionsTest(unittest.TestCase):
    def test_every_published_directory_matches_its_registered_wire_revision(self):
        current, versions = read_index(ROOT)
        directories = {path.name for path in (ROOT / VERSIONS_PATH).iterdir() if path.is_dir()}
        self.assertEqual(directories, set(versions))
        self.assertEqual(DEFAULT_REVISION, revision_dir(versions[current]))
        for version, wire_id in versions.items():
            with self.subTest(version=version):
                directory = ROOT / VERSIONS_PATH / version
                self.assertEqual(revision_dir(wire_id), directory)
                self.assertEqual(wire_revision(directory), wire_id)
                lock = json.loads((directory / "revision.lock.json").read_text())
                self.assertEqual(lock["revision"], wire_id)

    def test_an_alternate_root_uses_its_own_index(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            versions = root / VERSIONS_PATH
            versions.mkdir(parents=True)
            index = versions / "index.json"
            index.write_text(json.dumps({"current": "1.0.0", "versions": {"1.0.0": "custom-revision"}}))
            self.assertEqual(current_revision_dir(root), versions / "1.0.0")
            self.assertEqual(revision_dir("custom-revision", root), versions / "1.0.0")
            with self.assertRaisesRegex(ValueError, "unknown wire revision"):
                revision_dir(wire_revision(DEFAULT_REVISION), root)
            index.write_text(json.dumps({"current": "missing", "versions": {"1.0.0": "custom-revision"}}))
            with self.assertRaisesRegex(ValueError, "current version is not registered"):
                current_revision_dir(root)

    def test_mislabelled_copy_is_rejected(self):
        _, versions = read_index(ROOT)
        (version, expected), (_, different) = list(versions.items())[:2]
        with tempfile.TemporaryDirectory() as temporary:
            copy = Path(temporary) / version
            copy.mkdir()
            (copy / "revision.lock.json").write_text(json.dumps({"revision": different}))
            self.assertNotEqual(expected, different)
            with self.assertRaisesRegex(ValueError, "disagrees with the specification version index"):
                wire_revision(copy)
