# Benchmarks

Comparison docs for compile time, binary size, and runtime. Regenerate before publishing numbers.

## Compare programs that produce the same answer

From this checkout, run `in bench --compare` with a release build of `in` and Python 3.9+ on macOS or Linux. The command uses the exact compiler you invoked. Missing peer tools are listed as skips. A failed build, wrong answer or timeout stops the comparison.

| Workload | Command | Check |
| --- | --- | --- |
| Trial division | `in bench --compare` | 41,538 primes through 500,000 |
| Recursion and sorting | Same command | Fibonacci(30) seeds 4,000 insertion sorts of 64 integers. Final state 41,512, weighted checksum 360,774,808,576. |
| [Terminal calculator](../../examples/terminal/) | `python3 examples/terminal/check.py` | `.in`, C and V must return identical bytes for 13,001 lines, including malformed expressions. |
| [Multiboot nanokernel](../../examples/nanokernel/) | `python3 examples/nanokernel/run.py` | `.in` and C must boot, dispatch two tasks, print the expected serial trace and exit QEMU. |

The last two use `IN_BIN` or `in` on PATH. The calculator needs `cc` and V. The kernel needs NASM, Clang, `ld.lld` and `qemu-system-x86_64`. Its boot time includes emulator startup, not just dispatch.

The [comparison runner](../../scripts/benchmarks/compare.py) reverses order each round, drops one warmup and reports medians and ranges for five rounds. It removes each output before building, forcing Inauguration to emit a new executable. OS and toolchain caches stay warm. Go and Zig can reuse compiled work. C++ compiles the same C-compatible source as C.

- `build_ms` includes linking for native programs. Java produces bytecode. `bytes` excludes external libraries and runtimes.
- `total_ms` adds the first launch to the build. `run_ms` times another launch of the same output. `user_ms` and `rss_kib` measure that second process's user CPU time and peak resident memory.
- In-JIT, Bun and Python start a new process and load source on every run. Java starts a new JVM. These times include startup and any just-in-time compilation.

Set `BENCH_JSON=measurements.json` to save versions and individual samples, `BENCH_RUNS=7` to change repetitions, or `BENCH_IN_BASELINE=/path/to/previous/in` to compare two compilers in the same run. With at least five samples the runner flags non-overlapping ranges as leads for investigation, not statistical proof.

## Other measurements

| Guide | Comparison |
| --- | --- |
| [JIT](jit.md) | Cold / warm / daemon compile latency on macOS ARM64 |
| [Polyglot compilers](polyglot-compilers.md) | **`in compile`** median wall time vs **native compiler** per language (`in/native` ratio) |
| [Self-host vs native](self-host-vs-native.md) | **Owned Rust front** (`in build` on `main.rs`) vs **`cargo build --release`** (full crate) |
| [Scoped normalization](scoped-normalization-320.md) | Debug-only nested value fixtures with matching IR and machine-code hashes |

```bash
./scripts/bench-self-host.sh && python3 scripts/render-self-host-bench-md.py
./scripts/bench_polyglot_compilers.v
in bench   # JIT samples (see jit.md)
```

**How to read ratios:** On polyglot rows, **`in/native < 1`** means inauguration finished faster than that native check for the same sample. On self-host, the front-only `in build` wall time is compared to an incremental **Cargo release** rebuild (not a clean `cargo clean` cold build).
