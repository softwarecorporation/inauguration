#!/usr/bin/env python3
"""Run with [IN_BIN=/path/to/in] python3 examples/nanokernel/run.py.

Requires NASM, Clang, ld.lld and qemu-system-x86_64. Build includes assembly,
compilation and linking. Boot spans QEMU launch through the final serial byte,
not VM teardown. Image size is the entire Multiboot ELF, including headers.
"""

import os
from pathlib import Path
import select
import shutil
from statistics import median
import subprocess
import tempfile
from time import monotonic

HERE = Path(__file__).resolve().parent
EXPECTED = b"A3B2A2B1A1\n"


def boot(image):
    command = ["qemu-system-x86_64", "-accel", "tcg", "-kernel", image,
               "-display", "none", "-monitor", "none", "-serial", "stdio",
               "-no-reboot", "-device", "isa-debug-exit,iobase=0xf4,iosize=4"]
    start = monotonic()
    deadline = start + 5
    with subprocess.Popen(command, stdout=subprocess.PIPE, bufsize=0) as vm:
        trace = b""
        try:
            while len(trace) < len(EXPECTED):
                if not select.select([vm.stdout], [], [], max(0, deadline - monotonic()))[0]:
                    raise SystemExit(f"{image.name}: serial timeout after {trace!r}")
                chunk = vm.stdout.read(len(EXPECTED) - len(trace))
                if not chunk:
                    break
                trace += chunk
            elapsed = monotonic() - start
            vm.wait(timeout=max(0, deadline - monotonic()))
            trace += vm.stdout.read()
        except subprocess.TimeoutExpired:
            raise SystemExit(f"{image.name}: exit timeout after {trace!r}")
        finally:
            if vm.poll() is None:
                vm.kill()
        if vm.returncode != 33 or trace != EXPECTED:
            raise SystemExit(f"{image.name}: exit={vm.returncode}, serial={trace!r}; "
                             f"expected exit=33, serial={EXPECTED!r}")
        return elapsed, trace


def run(directory, language, compiler):
    obj = directory / f"{language}.o"
    startup = directory / "start.o"
    image = directory / f"{language}.elf"
    start = monotonic()
    for command in (["nasm", "-f", "elf32", HERE / "start.asm", "-o", startup],
                    [*compiler, obj],
                    ["ld.lld", "-m", "elf_i386", "-T", HERE / "kernel.ld",
                     startup, obj, "-o", image]):
        subprocess.run(command, cwd=directory, check=True, timeout=60, stdout=subprocess.PIPE)
    build = monotonic() - start
    elapsed, trace = boot(image)
    return build * 1000, elapsed * 1000, image.stat().st_size


if __name__ == "__main__":
    compiler = shutil.which(os.environ.get("IN_BIN") or "in")
    if not compiler:
        raise SystemExit("Cannot find compiler; set IN_BIN to an executable path")
    builds = {
        'in': [Path(compiler).absolute(), 'compile', '--path', 'kernel.in', '--entry', 'main',
               '--target', 'native', '--target-triple', 'i386-unknown-none', '--linkage', 'static-lib', '--out'],
        'c': ['clang', '--target=i386-unknown-none', '-ffreestanding', '-O2', '-c', HERE / 'kernel.c', '-o'],
    }
    samples = {name: [] for name in builds}
    for i in range(6):
        with tempfile.TemporaryDirectory() as tmp:
            shutil.copyfile(HERE / 'kernel.in', Path(tmp) / 'kernel.in')
            for name in (builds if i % 2 else reversed(builds)):
                result = run(Path(tmp), name, builds[name])
                if i:
                    samples[name].append(result)
    print(f'Both kernels emitted {EXPECTED!r} and exited with status 33')
    for name, rows in samples.items():
        for phase, values in zip(('build_ms', 'boot_to_result_ms', 'image_bytes'), zip(*rows)):
            print(f'{name} {phase} median {median(values):.2f} [{min(values):.2f}..{max(values):.2f}]')
