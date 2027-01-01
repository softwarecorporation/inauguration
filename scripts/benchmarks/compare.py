"""Run from `in bench --compare` on macOS or Linux. No third-party packages."""

import hashlib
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


def measure(command, directory, *, stdin=None, stdout=subprocess.DEVNULL, env=None):
    start = time.perf_counter_ns()
    with subprocess.Popen(command, cwd=directory, stdin=stdin, stdout=stdout, env=env) as child:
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


def native_answers():
    # Compute both references outside the timers. Use a sieve rather than the
    # programs' trial division, and check all eight output bytes.
    answers = {}
    for seed in (65, 122):
        x = seed
        for i in range(6000003):
            x = (48271 * x + i) % 2147483647
        answers[bytes((0, seed))] = x
        limit = 400000 + seed * 997
        prime = bytearray([1]) * (limit + 1)
        for d in range(2, int(limit ** 0.5) + 1):
            if prime[d]:
                prime[d*d::d] = bytes((limit - d*d) // d + 1)
        answers[bytes((1, seed))] = sum(prime[2:])
    return answers


def native_sample(directory, build, run, answers, link):
    for path in directory.glob('program*'):
        path.unlink()
    row = {}
    if link:
        # The self-hosted frontend produces assembly. Include the external
        # assembler and linker in its build time; they run sequentially.
        with (directory / 'Main.in').open('rb') as src, (directory / 'program.s').open('wb') as asm:
            front = measure(build, directory, stdin=src, stdout=asm, env={'PATH': '/no-toolchain'})
        steps = [front, *(measure(cmd, directory) for cmd in link)]
        row['frontend_ms'], row['assemble_ms'], row['link_ms'] = (step[0] for step in steps)
        row['build_ms'] = sum(step[0] for step in steps)
        row['build_user_ms'] = sum(step[1] for step in steps)
        row['build_rss_kib'] = max(step[2] for step in steps)
    else:
        with tempfile.TemporaryFile() as report:
            row['build_ms'], row['build_user_ms'], row['build_rss_kib'] = measure(build, directory, stdout=report)
            if '--json' in build:
                report.seek(0)
                info = json.load(report)
                # An owned Darwin build still assembles and links with as and ld.
                if not (info['success'] and info['owned'] and info['target'] == 'native'
                        and info['linkage'] == 'executable' and not info.get('degradations')
                        and info['backend_level'] == 'owned-native-subset'
                        and info['entry'] == 'main' and not info['external_invocations']
                        and not info['cache_hit'] and (directory / info['executable_path']).samefile(directory / 'program')):
                    sys.exit(f'Expected a fresh owned native executable: {info}')
    row['bytes'] = (directory / 'program').stat().st_size
    for key, data in [('first', b'\x00A'), ('recurrence', b'\x00z'), ('primes', b'\x01z'), ('control', b'\x01A')]:
        with tempfile.TemporaryFile() as inp, tempfile.TemporaryFile() as out:
            inp.write(data)
            inp.seek(0)
            wall, user, rss = measure(run, directory, stdin=inp, stdout=out)
            out.seek(0)
            actual = out.read(9)
        if actual != answers[data].to_bytes(8, sys.byteorder, signed=True):
            sys.exit(f'{build[0]} input {data.hex()}: got {actual.hex()}, expected {answers[data]}')
        if key != 'control':
            row[f'{key}_ms'], row[f'{key}_user_ms'], row[f'{key}_rss_kib'] = wall, user, rss
    row['total_ms'] = row['build_ms'] + row['first_ms']
    return row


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
    suite = os.getenv('BENCH_SUITE', 'polyglot')
    workloads = ('primes', 'mixed')
    bootstrap = {}
    if suite == 'native-rust':
        if (platform.system(), platform.machine()) != ('Darwin', 'arm64'):
            sys.exit('native-rust requires macOS arm64: the static Linux runtime lacks getchar and write')
        workloads = (suite,)
        if 'BENCH_BOOTSTRAP_BASELINE' in os.environ and 'BENCH_BOOTSTRAP' not in os.environ:
            sys.exit('BENCH_BOOTSTRAP_BASELINE requires BENCH_BOOTSTRAP')
        os.environ.update(IN_COMPILE_CACHE='0', IN_STRICT_LOWERING='1')
        os.environ.pop('IN_SKIP_VERIFY', None)
        os.environ.pop('IN_PARSER', None)
        tools = {
            'In': ([compiler, 'compile', '--path', 'Main.rs', '--target', 'native', '--entry', 'main',
                    '--profile', 'lean', '--out', 'program', '--json'], native),
            'rustc': (['rustc', '--edition=2024', '-C', 'opt-level=3', 'Main.rs', '-o', 'program'], native),
            'Clang': tools['C'],
            'GCC': ([os.getenv('BENCH_GCC', 'gcc'), '-O3', 'Main.c', '-o', 'program'], native),
        }
        if 'BENCH_BOOTSTRAP' in os.environ:
            sdk = subprocess.check_output(['xcrun', '--sdk', 'macosx', '--show-sdk-path'], text=True).strip()
            assembler, linker = [subprocess.check_output(['xcrun', '--find', tool], text=True).strip()
                                 for tool in ('as', 'ld')]
            os.environ['MACOSX_DEPLOYMENT_TARGET'] = '14.0'
            for name, key in [('Bootstrap', 'BENCH_BOOTSTRAP'), ('Bootstrap-base', 'BENCH_BOOTSTRAP_BASELINE')]:
                if key in os.environ:
                    tools[name] = ([os.environ[key]], native)
                    bootstrap[name] = [[assembler, '-arch', 'arm64', '-o', 'program.o', 'program.s'],
                                       [linker, '-arch', 'arm64', '-macos_version_min', '14.0', '-syslibroot', sdk,
                                        '-e', '_main', '-lSystem', '-no_uuid', '-o', 'program', 'program.o']]
    elif suite != 'polyglot':
        sys.exit('BENCH_SUITE must be polyglot or native-rust')
    if 'BENCH_IN_BASELINE' in os.environ:
        baseline = os.environ['BENCH_IN_BASELINE']
        if suite != 'native-rust':
            baseline = str(Path(baseline).resolve())
        tools['In-base'] = ([baseline, *tools['In'][0][1:]], native)
    versions = {}
    for name, (build, run) in list(tools.items()):
        tool = (build or run)[0]
        if suite == 'native-rust':
            # Resolve relative paths before entering the sample directory. Keep
            # the invocation name: tools such as rustup dispatch on argv[0].
            path = shutil.which(tool)
            if path:
                build[0] = tool = os.path.abspath(path)
            elif name.startswith('In') or name in bootstrap:
                sys.exit(f'Missing {name} compiler: {tool}')
        if name in bootstrap:
            versions[name] = 'sha256:' + hashlib.sha256(Path(tool).read_bytes()).hexdigest()
            print(name, versions[name], flush=True)
            continue
        if name not in ('In', 'In-base') and (not shutil.which(tool) or (name == 'Java' and not shutil.which('java'))):
            print(f'Skip {name}: missing toolchain')
            del tools[name]
            continue
        flag = 'version' if name in ('Go', 'V', 'Zig') else '--version'
        version = subprocess.check_output([tool, flag], text=True, stderr=subprocess.STDOUT).splitlines()[0]
        if name == 'GCC' and 'clang' in version.lower():
            print('Skip GCC: gcc is Clang on this host')
            del tools[name]
            continue
        versions[name] = version
        print(name, versions[name], flush=True)

    report = dict(host=platform.platform(), versions=versions, runs=runs, samples={})
    if suite == 'native-rust':
        answers = native_answers()
        report.update(answers={data.hex(): value for data, value in answers.items()},
                      byte_order=sys.byteorder, runner_sha256=hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
                      sources={p.name: hashlib.sha256(p.read_bytes()).hexdigest()
                               for p in sorted((Path(__file__).parent / suite).glob('Main.*'))},
                      flags={name: build[1:] for name, (build, _) in tools.items()},
                      bootstrap_link=bootstrap,
                      compilers={name: hashlib.sha256(Path(build[0]).read_bytes()).hexdigest()
                                 for name, (build, _) in tools.items() if name.startswith('In')},
                      cpu_count=os.cpu_count(), load=[], order=[], compile_cache=False, warmups=1)
    for workload in workloads:
        print(f'\n{workload}: median [min..max], {runs} runs', flush=True)
        samples = {name: [] for name in tools}
        report['samples'][workload] = samples
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / workload
            shutil.copytree(Path(__file__).parent / workload, directory)
            names = list(tools)
            for i in range(runs + 1):
                if suite == 'native-rust':
                    # A Williams design rotates every tool through every position
                    # and balances its predecessor over n rounds (2n for odd n).
                    n = len(names)
                    order = [names[(i - 1 + ((j+1)//2 if j%2 else -j//2)) % n] for j in range(n)]
                    if n % 2 and (i-1) // n % 2:
                        order.reverse()
                    report['order'].append(order)
                    report['load'].append(os.getloadavg())
                else:
                    order = names if i % 2 else reversed(names)
                for name in order:
                    row = (native_sample(directory, *tools[name], answers, bootstrap.get(name)) if suite == 'native-rust'
                           else sample(directory, *tools[name]))
                    if i:  # Discard one complete warmup per toolchain.
                        samples[name].append(row)
        for name, rows in samples.items():
            print(f'{name:8}', end='')
            for key in rows[0]:
                values = [row[key] for row in rows]
                print(f' {key}={median(values):.2f} [{min(values):.2f}..{max(values):.2f}]', end='')
            print(flush=True)
        for name in ('In', 'Bootstrap'):
            if name + '-base' not in samples:
                continue
            cpu = ('recurrence_user_ms', 'primes_user_ms') if suite == 'native-rust' else ('user_ms',)
            for key in ('build_ms', *cpu, 'total_ms'):
                before = [row[key] for row in samples[name + '-base']]
                after = [row[key] for row in samples[name]]
                if min(before) > 0 and runs >= 5:
                    change = median(after) / median(before) - 1
                    verdict = 'possible regression' if min(after) > max(before) else (
                        'improved' if max(after) < min(before) else 'ranges overlap')
                    print(f'{name} vs baseline {key}: {change:+.1%} ({verdict})')
    if 'BENCH_JSON' in os.environ:
        Path(os.environ['BENCH_JSON']).write_text(json.dumps(report, indent=2) + '\n')


if __name__ == '__main__':
    def timeout(signum, frame):
        raise TimeoutError

    signal.signal(signal.SIGALRM, timeout)
    compare(sys.argv[1])
