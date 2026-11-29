"""Map published specification directories to the revision identifiers used on the wire."""
from __future__ import annotations

import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
VERSIONS_PATH = Path("specs/versions")


def read_index(root: Path) -> tuple[str, dict[str, str]]:
    path = root / VERSIONS_PATH / "index.json"
    index = json.loads(path.read_text(encoding="utf-8"))
    versions = index["versions"]
    if not isinstance(versions, dict) or not versions:
        raise ValueError(f"{path}: expected a mapping from version directory to wire revision")
    for version, wire_id in versions.items():
        if not version or Path(version).name != version or version == ".." or not isinstance(wire_id, str) or not wire_id:
            raise ValueError(f"{path}: invalid version or wire revision {version!r}: {wire_id!r}")
    if len(set(versions.values())) != len(versions):
        raise ValueError(f"{path}: a wire revision appears more than once")
    if index["current"] not in versions:
        raise ValueError(f"{path}: current version is not registered")
    return index["current"], versions


_CURRENT_VERSION, _VERSIONS = read_index(ROOT)
SUPPORTED_REVISIONS = tuple(_VERSIONS.values())
CURRENT_REVISION = _VERSIONS[_CURRENT_VERSION]
DEFAULT_REVISION = ROOT / VERSIONS_PATH / _CURRENT_VERSION


def current_revision_dir(root: Path = ROOT) -> Path:
    current = _CURRENT_VERSION if root == ROOT else read_index(root)[0]
    return root / VERSIONS_PATH / current


def revision_dir(wire_id: str, root: Path = ROOT) -> Path:
    versions = _VERSIONS if root == ROOT else read_index(root)[1]
    for version, registered_id in versions.items():
        if registered_id == wire_id:
            return root / VERSIONS_PATH / version
    raise ValueError(f"unknown wire revision {wire_id!r}")


def wire_revision(directory: Path) -> str:
    """A copied revision can have any directory name; its lock keeps its wire identity."""
    directory = directory.resolve()
    registered = _VERSIONS.get(directory.name)
    if directory.parent == DEFAULT_REVISION.parent and registered is None:
        raise ValueError(f"{directory}: directory is absent from the specification version index")
    lock = directory / "revision.lock.json"
    if lock.is_file():
        locked = json.loads(lock.read_text(encoding="utf-8"))["revision"]
        if locked not in SUPPORTED_REVISIONS or (registered is not None and registered != locked):
            raise ValueError(f"{lock}: revision {locked!r} disagrees with the specification version index")
        return locked
    if registered is not None:
        return registered
    # A freshly copied schema tree may be rebuilding a missing lock under an arbitrary name.
    schema = directory / "schema/common/defs.json"
    identifier = json.loads(schema.read_text(encoding="utf-8")).get("$id", "")
    match = re.fullmatch(r"urn:billium:spec:([^:]+):common/defs[.]json", identifier)
    if match and match[1] in SUPPORTED_REVISIONS:
        return match[1]
    raise ValueError(f"{schema}: expected a registered wire revision in $id")
