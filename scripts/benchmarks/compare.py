"""Run from `in bench --compare` on macOS or Linux. No third-party packages."""

import json
import os
from pathlib import Path
import platform
import shutil
import signal
from statistics import median
import subprocess
import sys
import tempfile
import time


def measure(command, directory):
    start = time.perf_counter_ns()
    with subprocess.Popen(command, cwd=directory, stdout=subprocess.DEVNULL) as child:
        # wait4 collects per-process RSS without polling or timing a wrapper.
        signal.alarm(120)
        try:
            _, status, usage = os.wait4(child.pid, 0)
        except TimeoutError:
            child.kill()
            raise SystemExit(f'Timeout: {command}')
        finally:
            signal.alarm(0)
        elapsed = (time.perf_counter_ns() - start) / 1e6
        child.returncode = os.waitstatus_to_exitcode(status)
        if child.returncode:
            raise subprocess.CalledProcessError(child.returncode, command)
    return elapsed, usage.ru_utime * 1000, usage.ru_maxrss / (1024 if sys.platform == 'darwin' else 1)


def sample(directory, build, run):
    result = {}
    if build:
        artifact = directory / ('Main.class' if build[0] == 'javac' else 'program')
        artifact.unlink(missing_ok=True)
        result['build_ms'] = measure(build, directory)[0]
        result['bytes'] = artifact.stat().st_size
    first = measure(run, directory)[0]
    result['total_ms'] = result.get('build_ms', 0) + first
    result['run_ms'], result['user_ms'], result['rss_kib'] = measure(run, directory)
    return result


def compare(compiler):
    runs = int(os.getenv('BENCH_RUNS', '5'))
    if runs < 1:
        sys.exit('BENCH_RUNS must be positive')
    native = ['./program']
    tools = {
        'In': ([compiler, 'build', '--release', '--path', 'Main.in', '--out', 'program'], native),
        'In-JIT': ([], [compiler, 'execute', 'Main.in']),
        'C': (['clang', '-O3', 'Main.c', '-o', 'program'], native),
        'C++': (['clang++', '-O3', 'Main.cpp', '-o', 'program'], native),
        'Rust': (['rustc', '-O', 'Main.rs', '-o', 'program'], native),
        'Go': (['go', 'build', '-o', 'program', 'Main.go'], native),
        'V': (['v', '-prod', '-gc', 'none', '-o', 'program', 'Main.v'], native),
        'Swift': (['swiftc', '-O', 'Main.swift', '-o', 'program'], native),
        'Zig': (['zig', 'build-exe', 'Main.zig', '-O', 'ReleaseFast', '-femit-bin=program'], native),
        'Java': (['javac', 'Main.java'], ['java', '-cp', '.', 'Main']),
        'JS/Bun': ([], ['bun', 'Main.js']),
        'Python': ([], [sys.executable, 'Main.py']),
    }
    if 'BENCH_IN_BASELINE' in os.environ:
        tools['In-base'] = ([str(Path(os.environ['BENCH_IN_BASELINE']).resolve()), *tools['In'][0][1:]], native)
    versions = {}
    for name, (build, run) in list(tools.items()):
        tool = (build or run)[0]
        if name not in ('In', 'In-base') and (not shutil.which(tool) or (name == 'Java' and not shutil.which('java'))):
            print(f'Skip {name}: missing toolchain')
            del tools[name]
            continue
        flag = 'version' if name in ('Go', 'V', 'Zig') else '--version'
        versions[name] = subprocess.check_output([tool, flag], text=True, stderr=subprocess.STDOUT).splitlines()[0]
        print(name, versions[name], flush=True)

    report = dict(host=platform.platform(), versions=versions, runs=runs, samples={})
    for workload in ('primes', 'mixed'):
        print(f'\n{workload}: median [min..max], {runs} runs', flush=True)
        samples = {name: [] for name in tools}
        report['samples'][workload] = samples
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / workload
            shutil.copytree(Path(__file__).parent / workload, directory)
            names = list(tools)
            for i in range(runs + 1):
                order = names if i % 2 else reversed(names)
                for name in order:
                    row = sample(directory, *tools[name])
                    if i:  # Discard one complete warmup per toolchain.
                        samples[name].append(row)
        for name, rows in samples.items():
            print(f'{name:8}', end='')
            for key in rows[0]:
                values = [row[key] for row in rows]
                print(f' {key}={median(values):.2f} [{min(values):.2f}..{max(values):.2f}]', end='')
            print(flush=True)
        if 'In-base' in samples:
            for key in ('build_ms', 'user_ms', 'total_ms'):
                before = [row[key] for row in samples['In-base']]
                after = [row[key] for row in samples['In']]
                if min(before) > 0 and runs >= 5:
                    change = median(after) / median(before) - 1
                    verdict = 'possible regression' if min(after) > max(before) else (
                        'improved' if max(after) < min(before) else 'ranges overlap')
                    print(f'In vs baseline {key}: {change:+.1%} ({verdict})')
    if 'BENCH_JSON' in os.environ:
        Path(os.environ['BENCH_JSON']).write_text(json.dumps(report, indent=2) + '\n')


if __name__ == '__main__':
    def timeout(signum, frame):
        raise TimeoutError

    signal.signal(signal.SIGALRM, timeout)
    compare(sys.argv[1])
