"""Measure process wall time; never include verification or cleanup in samples."""

import argparse
import hashlib
import json
import os
import platform
import shlex
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

GROUPS = {
    "object": "Object code",
    "bytecode": "Bytecode",
    "typecheck": "Type check",
    "syntax": "Syntax check",
}
CASES = [
    ("C", "c", "object", "clang -c {src} -o {out}"),
    ("C++", "cpp", "object", "clang++ -c {src} -o {out}"),
    ("Rust", "rs", "object", "rustc --emit=obj {src} -o {out}"),
    ("Go", "go", "object", "go tool compile -o {out} {src}"),
    ("Swift", "swift", "object", "swiftc -parse-as-library -c {src} -o {out}"),
    ("D", "d", "object", "ldc2 -c {src} -of={out}"),
    (
        "Python",
        "py",
        "bytecode",
        'python3 -c "import py_compile,sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)" {src} {out}',
    ),
    ("Java", "java", "bytecode", "javac -d {dir} {src}"),
    ("TypeScript", "ts", "typecheck", "bunx --no-install --bun tsc --noEmit --allowJs false {src}"),
    ("Nim", "nim", "typecheck", "nim check --hints:off {src}"),
    ("V", "v", "syntax", "v -check-syntax {src}"),
    ("JavaScript", "js", "syntax", "node --check {src}"),
    ("Ruby", "rb", "syntax", "ruby -c {src}"),
    ("Zig", "zig", "syntax", "zig ast-check {src}"),
    ("PHP", "php", "syntax", "php -l {src}"),
]


def run(*args):
    return subprocess.run(args, capture_output=True, text=True, check=True).stdout.strip()


def native_answer(src, out, work):
    # The examples define answer but their main functions typically do nothing.
    ext = src.suffix[1:]
    if ext == "py":
        return run(
            "python3", "-c", "import runpy,sys; print(runpy.run_path(sys.argv[1])['answer']())", out
        )
    if ext == "java":
        probe = work / "Probe.java"
        probe.write_text(
            "class Probe { public static void main(String[] args) { System.out.println(Sample.answer()); } }"
        )
        run("javac", "-cp", work, probe)
        return run("java", "-cp", work, "Probe")

    text = src.read_text()
    probe = work / f"probe.{ext}"
    exe = work / "probe"
    if ext in ("c", "cpp"):
        probe.write_text(
            f'#define main unused_main\n#include "{src.resolve()}"\n#undef main\n'
            '#include <stdio.h>\nint main(void) { printf("%d\\n", answer()); }'
        )
        run("clang" if ext == "c" else "clang++", probe, "-o", exe)
    elif ext == "rs":
        probe.write_text(
            "mod sample {\n"
            + text
            + '\npub fn probe() { println!("{}", answer()); } }\nfn main() { sample::probe() }'
        )
        run("rustc", probe, "-o", exe)
    elif ext == "go":
        probe.write_text(
            text.replace("package main", 'package main\nimport "fmt"').replace(
                "func main()", "func unused()"
            )
            + "\nfunc main() { fmt.Println(answer()) }"
        )
        run("go", "build", "-o", exe, probe)
    elif ext == "swift":
        probe.write_text(text + "\nprint(answer())")
        run("swiftc", probe, "-o", exe)
    elif ext == "d":
        probe.write_text(
            text.replace("void main()", "void unused()")
            + "\nvoid main() { import std.stdio; writeln(answer()); }"
        )
        run("ldc2", probe, f"-of={exe}")
    elif ext == "v":
        probe.write_text(
            text.replace("fn main()", "fn unused()") + "\nfn main() { println(answer()) }"
        )
        run("v", "-o", exe, probe)
    elif ext == "zig":
        probe.write_text(
            text.replace("pub fn main()", "fn unused()")
            + '\npub fn main() void { @import("std").debug.print("{d}", .{answer()}); }'
        )
        run("zig", "build-exe", probe, f"-femit-bin={exe}")
        return subprocess.run([exe], capture_output=True, text=True, check=True).stderr.strip()
    else:
        tool, statement = {
            "nim": ("nim", "echo answer()"),
            "rb": ("ruby", "puts answer"),
            "php": ("php", "echo answer();"),
            "js": ("node", "console.log(answer());"),
            "ts": ("bun", "console.log(answer());"),
        }[ext]
        probe.write_text(text + "\n" + statement + "\n")
        if ext == "nim":
            return run(tool, "r", "--hints:off", probe)
        return run(tool, probe)
    return run(exe)


def in_answer(out):
    if out.suffix != ".a":
        result = subprocess.run([out], capture_output=True)
        if result.stdout:
            raise ValueError(f"unexpected stdout: {result.stdout[:80]!r}")
        return str(result.returncode)
    # The archive also exports main. Load it separately from the probe's main.
    lib = out.with_suffix(".dylib")
    flags = (
        [f"-Wl,-force_load,{out}"]
        if sys.platform == "darwin"
        else ["-Wl,--whole-archive", out, "-Wl,--no-whole-archive"]
    )
    run("cc", "-shared", *flags, "-o", lib)
    return run(
        sys.executable, "-c", "import ctypes,sys; print(ctypes.CDLL(sys.argv[1]).answer())", lib
    )


def compile_once(cmd, out, side, work, measure=False):
    # Only the private per-case directory is disposable, including assembler and ABI sidecars.
    if work.exists():
        shutil.rmtree(work)
    work.mkdir()
    if measure:
        start = time.perf_counter_ns()
    result = subprocess.run(cmd, capture_output=True)
    elapsed = (time.perf_counter_ns() - start) / 1e6 if measure else None
    if result.returncode:
        detail = (result.stderr or result.stdout).decode(errors="replace").strip()
        if side == "in":
            detail = detail.replace(str(cmd[0]), "$IN_BIN")
        return elapsed, f"exit {result.returncode}" + (f": {detail}" if detail else "")
    if side == "in":
        report = json.loads(result.stdout)
        if not report["success"]:
            return elapsed, report.get("error") or report["reason_code"]
    if out and (not out.is_file() or not out.stat().st_size):
        return elapsed, "missing or empty artifact"
    return elapsed, None


def prepare(case, binary, work):
    language, ext, mode, template = case
    src = Path("apps/polyglot-sample") / ("Sample.java" if ext == "java" else f"sample.{ext}")
    native = work / {"java": "Sample.class", "py": "sample.pyc"}.get(ext, "native.o")
    owned = work / ("owned.a" if mode == "object" else "owned")
    cmd = [arg.format(src=src, out=native, dir=work) for arg in shlex.split(template)]
    in_cmd = [
        binary,
        "compile",
        "--target",
        "native",
        "--entry",
        "answer",
        "--path",
        src,
        "--out",
        owned,
        "--json",
    ]
    if mode == "object":
        in_cmd.extend(["--linkage", "static-lib"])
    display_binary = '"$IN_BIN"'
    if binary.is_relative_to(Path.cwd()):
        relative = str(binary.relative_to(Path.cwd()))
        display_binary = shlex.quote(relative if os.sep in relative else f"./{relative}")
    row = dict(
        language=language,
        example=str(src),
        mode=mode,
        compiler=cmd[0],
        native_command=shlex.join(cmd),
        in_command=display_binary + " " + shlex.join(map(str, in_cmd[1:])),
        status="ok",
        expected="42",
    )
    if not shutil.which(cmd[0]) or (ext == "ts" and not shutil.which("tsc")):
        row["status"] = "skipped"
        return row, {}
    version = [cmd[0], "version" if ext in ("go", "zig") else "--version"]
    if ext == "ts":
        version = cmd[:4] + ["--version"]
    try:
        row["compiler_version"] = run(*version).splitlines()[0]
        if ext == "ts":
            row["bun_version"] = run("bun", "--version")
    except (OSError, subprocess.CalledProcessError, IndexError):
        row["compiler_version"] = "unavailable"
    commands = {
        "native": (cmd, native if mode in ("object", "bytecode") else None),
        "in": (in_cmd, owned),
    }
    for side, (args, out) in commands.items():
        try:
            _, failure = compile_once(args, out, side, work)
            if failure:
                raise ValueError(failure)
            if out:
                row[side + "_artifact_bytes"] = out.stat().st_size
            answer = native_answer(src, native, work) if side == "native" else in_answer(owned)
            row[side + "_answer"] = answer
            if answer != row["expected"]:
                row["status"] = "wrong answer"
        except (OSError, ValueError, subprocess.CalledProcessError) as error:
            row["status"] = "check failed"
            row[side + "_error"] = str(getattr(error, "stderr", "") or error)[:400].replace(
                str(work), "<work>"
            )
    return row, commands


def measure(row, commands, work, runs, warmups):
    samples = {"native": [], "in": []}
    for i in range(-warmups, runs):
        for side, (cmd, out) in commands.items():
            try:
                elapsed, failure = compile_once(cmd, out, side, work, i >= 0)
                if i >= 0:
                    samples[side].append(elapsed)
                if failure:
                    raise ValueError(failure)
            except (OSError, ValueError, subprocess.CalledProcessError) as error:
                row["status"] = "compile failed"
                row[side + "_error"] = str(getattr(error, "stderr", "") or error)[:400]
    for side, values in samples.items():
        row[side + "_samples_ms"] = values
        if len(values) == runs:
            row[side + "_ms"] = statistics.median(values)
            row[side + "_ms_min"] = min(values)
            row[side + "_ms_max"] = max(values)
    if row["status"] == "ok":
        row["speed_ratio_in_over_native"] = row["in_ms"] / row["native_ms"]


def timing(row, side):
    key = side + "_ms"
    if key not in row:
        return "n/a"
    return f"{row[key]:.2f} ({row[key+'_min']:.2f}–{row[key+'_max']:.2f})"


def render(env, rows):
    lines = [
        "# Polyglot compiler wall times",
        "",
        f"Median milliseconds (min–max) for {env['bench_runs']} alternating native/`in` pairs after {env['warmup_runs']} warm-up per tool. Expected `answer()` = 42. Failed rows show time spent attempting the work and do not count toward comparisons. A ratio below 1 means a lower `in` median. Overlapping ranges warrant caution.",
        "",
    ]
    for mode, title in GROUPS.items():
        group = [r for r in rows if r["mode"] == mode]
        ratios = [r["speed_ratio_in_over_native"] for r in group if r["status"] == "ok"]
        lines += [
            f"## {title}",
            "",
            (
                "Both emit native object code. `in` packages it as a static library; Go uses its own object format. Compilers may omit unused functions such as Rust’s private `answer`."
                if mode == "object"
                else f"The native tool performs a {title.lower()} step. `in` emits an executable. These commands do different work."
            ),
            "",
            f"Lower median: `in` {sum(x < 1 for x in ratios)}, native {sum(x > 1 for x in ratios)}, tied {ratios.count(1)}.",
            "",
            "| Language | Native tool | Native ms | `in` ms | `in`/native | Answers (native / `in`) | Status |",
            "|---|---|---:|---:|---:|---|---|",
        ]
        for r in group:
            ratio = f"{r['speed_ratio_in_over_native']:.3f}" if r["status"] == "ok" else "n/a"
            lines.append(
                f"| {r['language']} | `{r['compiler']}` | {timing(r, 'native')} | {timing(r, 'in')} | {ratio} | {r.get('native_answer', 'n/a')} / {r.get('in_answer', 'n/a')} | {r['status']} |"
            )
        lines.append("")
        for r in group:
            for side in ("native", "in"):
                if reason := r.get(side + "_error"):
                    lines += [f"{r['language']} ({side}): {reason}", ""]
    lines += [
        "## Reproduce",
        "",
        "These tiny samples measure CLI startup and compilation, not project builds or runtime speed. Before warm-up, the harness calls `answer` through native drivers or interpreters, loads the emitted bytecode, and calls the `in` archive symbol or reads the executable exit code. Drivers adapt empty entry points only for verification. Type and syntax checks produce no runnable artifact, so their execution checks use separate drivers.",
        "",
        "Each warm-up and timed command uses the unchanged sample and default optimization and cache settings. The harness deletes and recreates the output directory before every command, including sidecar files. It checks every expected artifact is nonempty. System and toolchain caches remain warm. Cleanup, verification drivers, execution and report validation are outside the timer.",
        "",
        "`in compile --target native --entry answer --json` adds `--linkage static-lib` only for object rows. Put the listed tools (including `tsc` on PATH for Bun) on the host. See [JSON](polyglot-compilers.json) for commands, versions and individual runs.",
        "",
        f"- {env['generated_at_utc']}, {env['host']}, {env['cpu']}, {env['cores']} logical CPUs",
        f"- Load (1/5/15 minutes): {env['load_before']} before, {env['load_after']} after",
        f"- `{env['version']}`, commit `{env['commit']}`, binary SHA-256 `{env['sha256']}`",
        "",
        "```sh",
        f"IN_BIN=/path/to/release/in IN_COMMIT={env['commit']} BENCH_RUNS={env['bench_runs']} BENCH_WARMUP_RUNS={env['warmup_runs']} ./scripts/bench-polyglot-compilers.sh",
        "```",
    ]
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--check-only", action="store_true")
    args = parser.parse_args()
    binary = Path(os.environ["IN_BIN"]).resolve(strict=True)
    runs = int(os.getenv("BENCH_RUNS", "7"))
    warmups = int(os.getenv("BENCH_WARMUP_RUNS", "1"))
    if runs < 7 or warmups < 1:
        parser.error("need at least seven pairs and one warm-up")
    env = dict(
        version=run(binary, "--version"),
        commit=os.environ["IN_COMMIT"],
        sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
        host=platform.platform(),
        cpu=(
            run("sysctl", "-n", "machdep.cpu.brand_string")
            if sys.platform == "darwin"
            else platform.machine()
        ),
        cores=os.cpu_count(),
        bench_runs=runs,
        warmup_runs=warmups,
    )
    Path("target").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir="target", prefix="polyglot-") as tmp:
        cases = []
        for case in CASES:
            work = Path(os.path.relpath(tmp)) / case[1]
            row, commands = prepare(case, binary, work)
            print(
                row["language"],
                row["status"],
                row.get("native_answer"),
                row.get("in_answer"),
                row.get("native_error", ""),
                row.get("in_error", ""),
                flush=True,
            )
            cases.append((row, commands, work))
        rows = [row for row, _, _ in cases]
        if not args.check_only:
            env["generated_at_utc"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
            env["load_before"] = [round(value, 2) for value in os.getloadavg()]
            for row, commands, work in cases:
                if commands:
                    measure(row, commands, work, runs, warmups)
            env["load_after"] = [round(value, 2) for value in os.getloadavg()]
            output = Path("docs/benchmarks/polyglot-compilers")
            output.with_suffix(".json").write_text(
                json.dumps(dict(env=env, rows=rows), indent=2) + "\n"
            )
            output.with_suffix(".md").write_text(render(env, rows))
        return int(any(r["status"] not in ("ok", "skipped") for r in rows))


if __name__ == "__main__":
    sys.exit(main())
