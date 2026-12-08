#!/usr/bin/env python3
"""Build docs/contracts/problem-codes.md from the problem-codes.json registry of a spec revision.

Writes by default; --check compares without writing and exits 1 on drift.
"""
from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

from spec_versions import DEFAULT_REVISION, revision_dir, wire_revision

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_CODES = DEFAULT_REVISION / "problem-codes.json"
DEFAULT_OUT = ROOT / "docs/contracts/problem-codes.md"


def cell(value: object) -> str:
    if isinstance(value, bool):
        return "да" if value else "нет"
    if isinstance(value, list):
        return ", ".join(str(item) for item in value)
    return str(value).replace("|", "\\|")


PLANNING_REF = re.compile(r"^(?:D|M-|SRC-)\d+$")


def published_basis(value: object) -> object:
    """Keep requirement and rule references; planning ids (D, M-, SRC-) are not published in the docs."""
    if isinstance(value, list):
        return [item for item in value if not PLANNING_REF.match(str(item))]
    return value


def render(codes_path: Path) -> str:
    codes = json.loads(codes_path.read_text(encoding="utf-8"))
    revision = wire_revision(codes_path.resolve().parent)
    directory = revision_dir(revision)
    source = directory.relative_to(ROOT).as_posix()
    lines = [
        "# Индекс problem-кодов Billium",
        "",
        f"Коды, условия повтора и политика квитанций приведены по [реестру версии {directory.name}](../../{source}/problem-codes.json).",
        f"Правила обработки описаны в [спецификации ошибок](../../{source}/04-errors.md).",
        "Индекс генерируется командой `python3 scripts/spec/build-codes-index.py`; вручную его не редактируют.",
        "",
        "| Код | Категория | Повторяемо | Тот же ключ | Receipt | Производитель | Когда | Действие клиента | Основание |",
        "|:--|:--|:--|:--|:--|:--|:--|:--|:--|",
    ]
    for entry in codes:
        row = [
            f"`{entry['code']}`",
            entry["category"],
            entry["retryable"],
            entry["sameKey"],
            entry["receipt"],
            entry["producer"],
            entry["when"],
            entry["clientAction"],
            published_basis(entry["basis"]),
        ]
        lines.append("| " + " | ".join(cell(value) for value in row) + " |")
    return "\n".join(lines) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--codes", type=Path, default=DEFAULT_CODES)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--check", action="store_true", help="compare only, never write")
    args = parser.parse_args()

    try:
        text = render(args.codes)
    except (OSError, KeyError, TypeError, ValueError) as error:
        print(f"build-codes-index: {error}", file=sys.stderr)
        return 1
    if args.check:
        if not args.out.is_file() or args.out.read_text(encoding="utf-8") != text:
            print(f"build-codes-index: {args.out} is stale; run scripts/spec/build-codes-index.py", file=sys.stderr)
            return 1
        return 0
    args.out.write_text(text, encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
