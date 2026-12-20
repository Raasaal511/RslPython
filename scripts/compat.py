#!/usr/bin/env python3
"""Check that programs in tests/compat behave the same in CPython and RslPython."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CASES = ROOT / "tests" / "compat"
RSL = ROOT / "target" / "release" / ("rslpython.exe" if os.name == "nt" else "rslpython")
# Differ from CPython on Windows: `\n` in files stays as it is, and `os.path` has no rules for drives.
NOT_ON_WINDOWS = {"open_files.rspy", "paths.rspy"}
# Python on Windows would otherwise print in the encoding of the console.
UTF8 = os.environ | {"PYTHONUTF8": "1"}


def run(program: str, path: Path) -> str:
    done = subprocess.run(
        [program, str(path)],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,  # where logs go
        encoding="utf-8",
        env=UTF8,
        timeout=60,
    )
    if done.returncode != 0:
        return f"{done.stdout}\nexit code {done.returncode}"
    return done.stdout


def main() -> int:
    update = "--update" in sys.argv
    if not update and not RSL.exists():
        print("build it first: cargo build --release -p rslpython", file=sys.stderr)
        return 1
    failed = 0
    for path in sorted(CASES.glob("*.rspy")):
        if os.name == "nt" and path.name in NOT_ON_WINDOWS:
            print("skip", path.name)
            continue
        expected = run(sys.executable, path)
        if update:
            path.with_suffix(".stdout").write_text(expected, encoding="utf-8", newline="\n")
            continue
        actual = run(str(RSL), path)
        print("ok  " if actual == expected else "FAIL", path.name)
        if actual == expected:
            continue
        failed += 1
        pairs = zip(expected.splitlines(), actual.splitlines())
        different = [(n, *pair) for n, pair in enumerate(pairs, 1) if pair[0] != pair[1]]
        for number, left, right in different[:20]:
            print(f"  line {number}\n    python: {left}\n    rsl:    {right}")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
