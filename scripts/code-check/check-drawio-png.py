#!/usr/bin/env python3
"""Check that staged .drawio changes also stage their same-named PNG.

This is a commit-time check, intended for pre-commit or CI. It does not render
images; it only checks the staged git diff:

    .drawio added/modified/renamed  ->  same-named .png must be staged too
    .drawio deleted                 ->  same-named .png must be deleted too

The mtime-based skipping in export-drawio.py is intentionally not used here:
git checkouts do not preserve mtimes. Use --force in export-drawio.py when you
need to regenerate everything.

Usage:
    python3 scripts/code-check/check-drawio-png.py
"""

from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import Path


def git(repo: Path, *args: str) -> str:
    result = subprocess.run(
        ["git", "-C", str(repo), *args],
        text=True,
        capture_output=True,
    )
    if result.returncode != 0:
        raise RuntimeError(result.stderr.strip() or "git command failed")
    return result.stdout


def nul_paths(output: str) -> set[str]:
    return {item for item in output.split("\0") if item}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo",
        type=Path,
        default=Path(__file__).resolve().parents[2],
        help="repository root (default: repository containing scripts/code-check/)",
    )
    args = parser.parse_args()
    repo = args.repo.resolve()

    try:
        changed = nul_paths(
            git(repo, "diff", "--cached", "--name-only", "--diff-filter=ACMRD", "-z")
        )
        deleted = nul_paths(
            git(repo, "diff", "--cached", "--name-only", "--diff-filter=D", "-z")
        )
    except RuntimeError as exc:
        print(f"git error: {exc}", file=sys.stderr)
        return 2

    drawio = {path for path in changed if path.endswith(".drawio")}
    if not drawio:
        print("no staged .drawio changes")
        return 0

    problems: list[str] = []
    for source in sorted(drawio):
        png = source[: -len(".drawio")] + ".png"
        if source in deleted:
            if png not in deleted:
                problems.append(f"deleted: {source} (missing deletion of {png})")
        elif png not in changed:
            problems.append(f"changed: {source} (missing staged {png})")
        elif png in deleted:
            problems.append(f"changed: {source} (its {png} is staged as deleted)")

    if problems:
        print("staged .drawio changes require matching .png changes:", file=sys.stderr)
        for problem in problems:
            print(f"  {problem}", file=sys.stderr)
        return 1

    print(f"ok: {len(drawio)} staged .drawio change(s) have matching PNGs")
    return 0


if __name__ == "__main__":
    sys.exit(main())
