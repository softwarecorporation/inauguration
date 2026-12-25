"""Build the three calculators and compare each stdout byte against known answers."""

import os
from pathlib import Path
import shutil
from statistics import median
import subprocess
from tempfile import TemporaryDirectory
from time import perf_counter


HERE = Path(__file__).resolve().parent
INVALID = b"error: expected integer op integer\n"
CASES = [
    (b"  \t\r\n", b""),
    (b" 42 + 8\r\n", b"50\n"),
    (b"9-12\n", b"-3\n"),
    (b"-7 / 2\n", b"-3\n"),
    (b"+6\t* -8\n", b"-48\n"),
    (b"9/0\n", b"error: division by zero\n"),
    (b"bad line\n", INVALID),
    (b"4+\n", INVALID),
    (b"2^3\n", INVALID),
    (b"1+2 extra\n", INVALID),
    (b"1000000000+1\n", INVALID),
    (b"999999999*999999999\n", b"999999998000000001\n"),
    (b"5--7\n", b"12\n"),
]
INPUT = b"".join(line for line, _ in CASES) * 1000 + b"6*7"
EXPECTED = b"".join(result for _, result in CASES) * 1000 + b"42\n"


def timed(command, directory, data=None, expected=None):
    start = perf_counter()
    result = subprocess.run(command, cwd=directory, input=data, capture_output=True, timeout=60)
    elapsed = (perf_counter() - start) * 1000
    if result.returncode:
        log = (result.stdout + result.stderr).decode(errors="replace")
        raise SystemExit(f"{command} exited {result.returncode}: {log}")
    if expected is not None and result.stdout != expected:
        for i in range(max(len(result.stdout), len(expected))):
            if result.stdout[i:i+1] != expected[i:i+1]:
                raise SystemExit(f"{command}: byte {i}: expected {expected[i:i+60]!r}, got {result.stdout[i:i+60]!r}")
    return elapsed


compiler = shutil.which(os.getenv("IN_BIN") or "in")
if not compiler:
    raise SystemExit("Set IN_BIN to an executable or put in on PATH")
builds = {
    "in": [str(Path(compiler).absolute()), "build", "--release", "--path", "main.in", "--out", "./calc-in"],
    "c": ["cc", "-O2", "calculator.c", "-o", "calc-c"],
    "v": ["v", "-prod", "-gc", "none", "-o", "calc-v", "calculator.v"],
}
samples = {name: [] for name in builds}
for i in range(6):
    with TemporaryDirectory() as directory:
        for source in ("main.in", "calculator.in", "calculator.c", "calculator.v"):
            shutil.copyfile(HERE / source, Path(directory) / source)
        for name in (builds if i % 2 else reversed(builds)):
            build = timed(builds[name], directory)
            program = [f"./calc-{name}"]
            timed(program, directory, b"", b"")
            timed(program, directory, b"1+", INVALID)
            run = timed(program, directory, INPUT, EXPECTED)
            if i:
                samples[name].append((build, run))

print(f"Exact stdout matched: {len(CASES)*1000+1} lines, {len(EXPECTED)} output bytes per run")
for name, pairs in samples.items():
    for phase, values in zip(("build", "run"), zip(*pairs)):
        print(f"{name:2} {phase:5} median {median(values):8.2f} ms; samples:", *(f"{v:.2f}" for v in values))
