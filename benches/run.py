#!/usr/bin/env python3
"""Compare RslPython and CPython on the fixed speed gates."""

from __future__ import annotations

import statistics
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCH = Path(__file__).resolve().parent
RSL = ROOT / "target" / "release" / "rslpython"
RUNS = 5

CASES = [
    ("loop", "loop.rspy", "loop.py", False),
    ("fib", "fib.rspy", "fib.py", False),
    ("calls", "calls.rspy", "calls.py", False),
    ("loop_typed", "loop_typed.rspy", "loop.py", True),
    ("fib_typed", "fib_typed.rspy", "fib.py", True),
    ("calls_typed", "calls_typed.rspy", "calls.py", True),
]


def median_ms(command: list[str]) -> float:
    samples = []
    for _ in range(RUNS):
        start = time.perf_counter()
        completed = subprocess.run(command, check=True, capture_output=True, text=True)
        samples.append((time.perf_counter() - start) * 1000)
        if completed.returncode != 0:
            raise RuntimeError(completed.stderr)
    return statistics.median(samples)


def main() -> int:
    if not RSL.exists():
        print("build target/release/rslpython first", file=sys.stderr)
        return 1
    print(f"{'bench':<12} {'cpython_ms':>12} {'rsl_ms':>12} {'rsl/cpy':>10} gate")
    failed = False
    for name, rspy, py, typed in CASES:
        cpython = median_ms([sys.executable, str(BENCH / py)])
        rsl = median_ms([str(RSL), str(BENCH / rspy)])
        ratio = cpython / rsl if rsl else 0.0
        if typed:
            gate = "2x" if ratio >= 2.0 else "need 2x"
            if ratio < 2.0:
                failed = True
        else:
            gate = "parity" if rsl <= cpython else "need parity"
            if rsl > cpython:
                failed = True
        print(f"{name:<12} {cpython:12.1f} {rsl:12.1f} {ratio:10.2f} {gate}")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
