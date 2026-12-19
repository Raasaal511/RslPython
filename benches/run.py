#!/usr/bin/env python3
"""Compare RslPython and CPython. Both run the same files and must print the same result."""

from __future__ import annotations

import os
import statistics
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCH = Path(__file__).resolve().parent
RSL = ROOT / "target" / "release" / ("rslpython.exe" if os.name == "nt" else "rslpython")
RUNS = 7
# Python on Windows would otherwise print in the encoding of the console.
UTF8 = os.environ | {"PYTHONUTF8": "1"}


def measure(command: list[str]) -> tuple[float, str]:
    samples = []
    output = ""
    for _ in range(RUNS):
        start = time.perf_counter()
        output = subprocess.run(
            command, check=True, capture_output=True, encoding="utf-8", env=UTF8
        ).stdout
        samples.append((time.perf_counter() - start) * 1000)
    return statistics.median(samples), output


def main() -> int:
    if not RSL.exists():
        print("build it first: cargo build --release -p rslpython", file=sys.stderr)
        return 1
    version = sys.version.split()[0]
    print(f"{'bench':<12} {'cpython ' + version:>16} {'rslpython':>12} {'speedup':>9}")
    failed = False
    for path in sorted(BENCH.glob("*.rspy")):
        cpython, expected = measure([sys.executable, str(path)])
        rsl, actual = measure([str(RSL), str(path)])
        wrong = "" if actual == expected else "  WRONG RESULT"
        failed |= bool(wrong)
        print(f"{path.stem:<12} {cpython:13.1f} ms {rsl:9.1f} ms {cpython / rsl:8.2f}x{wrong}")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
