#!/usr/bin/env python3
"""Check relative Markdown links and anchors across the repository.

Usage:
    python3 scripts/code-check/check-doc-links.py
    python3 scripts/code-check/check-doc-links.py --root path/to/repo

Only repository-relative paths, anchors, and `.md` anchors are checked.
External URLs, mail links, and other URI schemes are ignored.
"""

from __future__ import annotations

import argparse
import re
import sys
import urllib.parse
from pathlib import Path

SKIP_DIRS = {".git", "target", "node_modules", ".venv", "__pycache__"}
LINK_RE = re.compile(
    r"(!?)\[([^\]]*)\]\((?:<([^>]*)>|([^)\s]+))(?:\s+[\"'][^\"']*[\"'])?\)"
)
REF_DEF_RE = re.compile(r"^\s*\[([^\]]+)\]:\s*(?:<([^>]+)>|(\S+))", re.M)
HEADING_RE = re.compile(r"^#{1,6}\s+(.*)$", re.M)
SCHEME_RE = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*:")


def iter_markdown(root: Path):
    for path in sorted(root.rglob("*.md")):
        if any(part in SKIP_DIRS for part in path.parts):
            continue
        yield path


def code_lines(text: str) -> set[int]:
    """Return 1-based line numbers inside fenced code or HTML comments."""
    result: set[int] = set()
    in_fence = False
    in_comment = False
    for number, line in enumerate(text.splitlines(), 1):
        stripped = line.lstrip()
        if in_comment:
            result.add(number)
            if "-->" in line:
                in_comment = False
            continue
        if "<!--" in line:
            result.add(number)
            if "-->" not in line:
                in_comment = True
            continue
        if stripped.startswith("```"):
            result.add(number)
            in_fence = not in_fence
            continue
        if in_fence:
            result.add(number)
    return result


def slug(text: str) -> str:
    text = re.sub(r"`([^`]*)`", r"\1", text)
    text = re.sub(r"<[^>]+>", "", text)
    text = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", text)
    text = text.strip().lower()
    text = re.sub(r"[^\w\u4e00-\u9fff\- ]", "", text)
    return text.replace(" ", "-")


def anchors_for(path: Path) -> set[str]:
    text = path.read_text(encoding="utf-8")
    skip = code_lines(text)
    seen: dict[str, int] = {}
    anchors: set[str] = set()
    for number, line in enumerate(text.splitlines(), 1):
        if number in skip:
            continue
        match = HEADING_RE.match(line)
        if not match:
            continue
        base = slug(match.group(1).rstrip("#").strip())
        count = seen.get(base, 0)
        seen[base] = count + 1
        anchors.add(base if count == 0 else f"{base}-{count}")
    return anchors


def resolve_destination(source: Path, destination: str):
    destination = destination.strip()
    if not destination:
        return None
    if SCHEME_RE.match(destination):
        return None

    if destination.startswith("#"):
        path_part, anchor = source, destination[1:]
    else:
        path_part, separator, anchor = destination.partition("#")
        if not separator:
            anchor = ""
        path_part = urllib.parse.unquote(path_part)

    target = source if not path_part else (source.parent / path_part)
    target = target.resolve()
    return target, urllib.parse.unquote(anchor) if anchor else ""


def check(root: Path) -> tuple[int, list[str]]:
    errors: list[str] = []
    link_count = 0

    for source in iter_markdown(root):
        text = source.read_text(encoding="utf-8")
        skipped = code_lines(text)

        def check_target(destination: str, line: int):
            nonlocal link_count
            link_count += 1
            try:
                resolved = resolve_destination(source, destination)
            except OSError as exc:
                errors.append(f"{source}:{line}: cannot resolve {destination!r}: {exc}")
                return
            if resolved is None:
                return
            target, anchor = resolved
            if not target.exists():
                errors.append(f"{source}:{line}: missing target {destination!r}")
                return
            if anchor and target.suffix == ".md":
                if anchor not in anchors_for(target):
                    errors.append(f"{source}:{line}: missing anchor {destination!r}")

        for match in LINK_RE.finditer(text):
            line = text.count("\n", 0, match.start()) + 1
            if line in skipped:
                continue
            destination = match.group(3) or match.group(4) or ""
            check_target(destination, line)

        for match in REF_DEF_RE.finditer(text):
            line = text.count("\n", 0, match.start()) + 1
            if line in skipped:
                continue
            destination = match.group(2) or match.group(3) or ""
            check_target(destination, line)

    return link_count, errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parents[2],
        help="repository root (default: repository containing scripts/code-check/)",
    )
    args = parser.parse_args()
    root = args.root.resolve()
    if not root.is_dir():
        parser.error(f"not a directory: {root}")

    link_count, errors = check(root)
    for error in errors:
        print(error)
    files = len(list(iter_markdown(root)))
    print(
        f"checked {files} Markdown files, {link_count} links: "
        f"{len(errors)} problem(s)"
    )
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
