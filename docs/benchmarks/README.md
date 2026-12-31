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

## Compare native Rust, C and `.in` programs

On Apple Silicon, build the [self-hosting `.in` compiler](../../apps/in-compiler-bootstrap/) and compare its verified third generation with the release CLI, rustc and Clang:

```sh
IN_BIN="$PWD/in-cli/target/release/in"
IN_BIN="$IN_BIN" bash scripts/check-native-bootstrap.sh --out ./compiler
BENCH_SUITE=native-rust BENCH_BOOTSTRAP=./compiler BENCH_RUNS=12 \
  BENCH_JSON=native-rust.json "$IN_BIN" bench --compare
```

Inauguration and rustc compile the same [Rust source](../../scripts/benchmarks/native-rust/Main.rs). Clang and GCC compile [C](../../scripts/benchmarks/native-rust/Main.c). The bootstrap compiler reads [`.in`](../../scripts/benchmarks/native-rust/Main.in) without a toolchain on its `PATH`. Apple `as` and `ld` run separately. The runner includes both steps in `build_ms` and reports each step for the bootstrap. The CLI also uses the system assembler and linker on macOS. The timed builds exclude building the compilers themselves.

Each fresh executable reads a mode and a seed from stdin. It runs a 6,000,003-step integer recurrence or counts primes through 400,000 + 997 × seed. The runner checks all eight output bytes for both modes with seeds 65 and 122, including warmup. `total_ms` adds the first recurrence launch to the build. `recurrence_user_ms` and `primes_user_ms` measure separate launches with seed 122. They include startup and I/O. The runner computes the reference answers outside the timers.

Set `BENCH_BOOTSTRAP_BASELINE` to include a second verified `.in` compiler. Set `BENCH_GCC` to a GCC executable if `gcc` is an alias for Clang. The runner skips missing peers and reports which compilers ran. This workload needs macOS arm64 because the static Linux backend cannot link `getchar` and `write`.

For an even number of compilers, use a multiple of that number of rounds. For an odd number, double the multiple. In each complete block every compiler runs equally often in every position and immediately after every other compiler. The JSON records versions, input hashes, flags, answers, machine load, run order (warmup first) and individual trials.

### Direct ARM64 operands reduce loop CPU time

On an Apple M5 Pro running macOS 27.0, the new bootstrap generated a recurrence loop that used less CPU in **20 of 20** paired trials. The prime counter used less in **17 of 20**. Optimized Rust and C still had lower medians on both programs. Build plus first launch showed no clear change.

All times below are medians in milliseconds, with minimum and maximum in brackets. Build and build plus first launch measure wall time. The two loop columns measure user CPU on subsequent launches. The [samples, flags and compiler hashes](native-arm64-323.json) cover 20 balanced rounds after one warmup. All 420 executions returned the expected eight bytes. The host's `gcc` was Clang, so the run has no GNU GCC result.

| Compiler and input | Build | Build + first launch | Recurrence CPU | Primes CPU |
| --- | ---: | ---: | ---: | ---: |
| Bootstrap `9fb13725`, `.in` | 41.04 [39.91, 45.08] | 110.24 [106.79, 142.28] | 19.69 [19.47, 20.28] | 18.06 [17.02, 21.52] |
| Bootstrap `201f8dec`, `.in` | 40.82 [39.63, 43.25] | 109.94 [105.84, 171.20] | 21.21 [20.80, 21.68] | 21.00 [19.29, 21.79] |
| In CLI `201f8dec`, Rust | 45.29 [44.45, 49.47] | 114.96 [108.14, 136.53] | 19.81 [19.51, 20.38] | 20.82 [18.93, 21.61] |
| rustc 1.98.1, Rust | 68.91 [67.56, 72.65] | 142.15 [134.94, 216.00] | 18.82 [18.46, 19.51] | 17.05 [16.86, 17.30] |
| Apple Clang 21, C | 40.03 [39.21, 45.26] | 109.87 [101.73, 177.42] | 18.36 [18.21, 18.97] | 16.77 [16.62, 17.19] |

The new assembly reads the loop index and divisor directly from their registers. It drops three register moves per recurrence iteration and six on the prime loop's continuing path. The median paired CPU reduction was 6.6% for the recurrence and 14.6% for primes. The prime result depended on order: 15.5% when the new binary ran first and 5.7% when it ran second. The frontend took 2.90 ms; assembling and linking took 19.93 ms and 18.21 ms. A faster loop does little to shorten that build.

## Apple M5 Pro, 0.9.323

The prime loop used less CPU time than the previous main build. The mixed workload did not improve. Optimized C, Rust and V used less CPU time than In on both workloads.

These are medians of five trials on macOS 27.0. Build is wall time in milliseconds. CPU is user time in milliseconds on the second launch, including process startup and any JIT work. Other builds and tests were running. Some first launches took over 30 seconds, so **do not use this run to rank build or launch latency**. See [all samples and tool versions](comparison-323.json) for the spread.

| Tool | Primes build | Primes CPU | Mixed build | Mixed CPU |
| --- | ---: | ---: | ---: | ---: |
| In 0.9.323 | 324.84 | 34.92 | 219.27 | 17.84 |
| In 0.9.322 (main at `7c8e9093`) | 265.35 | 40.36 | 282.83 | 17.73 |
| In JIT | — | 38.02 | — | 23.10 |
| C | 442.86 | 24.73 | 295.11 | 6.24 |
| C++ | 389.53 | 24.48 | 254.82 | 6.37 |
| Rust | 276.99 | 24.66 | 304.00 | 7.06 |
| Go | 1339.83 | 25.02 | 841.47 | 8.82 |
| V | 1226.38 | 23.19 | 2319.67 | 8.43 |
| Swift | 2262.64 | 32.40 | 2557.66 | 13.21 |
| Zig | 904.10 | 24.65 | 1021.46 | 7.04 |
| Java | 1064.36 | 59.81 | 1254.78 | 54.50 |
| JavaScript (Bun) | — | 175.32 | — | 162.98 |
| Python | — | 1102.27 | — | 252.14 |

ARM64 integer conditions now branch on the comparison flags directly. Previously the compiler made a Boolean and compared it with zero. In five alternating `/usr/bin/time -lp` runs, the median prime process retired 542 million instructions instead of 749 million and used 119 million cycles instead of 138 million. The mixed workload retired fewer instructions too (262 million versus 286 million), but its cycle ranges overlapped. These counters cover the whole executable. The candidate emitted the same assembly as the pre-release build used for the counters.

The terminal calculators produced identical output (234,003 bytes). Median wall times were 38.65 ms for In, 25.00 ms for C and 27.38 ms for V. Both kernels returned `A3B2A2B1A1` and status 33. The In image was 4,992 bytes and the C image was 4,784 bytes. Their QEMU boot ranges overlapped.

## Other measurements

| Guide | Comparison |
| --- | --- |
| [JIT](jit.md) | Cold / warm / daemon compile latency on macOS ARM64 |
| [Polyglot compilers](polyglot-compilers.md) | **`in compile`** median wall time vs **native compiler** per language (`in/native` ratio) |
| [Self-host vs native](self-host-vs-native.md) | **Owned Rust front** (`in build` on `main.rs`) vs **`cargo build --release`** (full crate) |
| [Scoped normalization](scoped-normalization-320.md) | Debug-only nested value fixtures with matching IR and machine-code hashes |

```bash
./scripts/bench-self-host.sh && python3 scripts/render-self-host-bench-md.py
./scripts/bench-polyglot-compilers.sh  # set IN_BIN and IN_COMMIT as shown in the polyglot report
```

`in bench` summarizes local hot-reload events. Run `in run` and edit a watched file to record events in `.brisk/hotreload/metrics/latest.ndjson`, or use `in bench --metrics <path>` with an existing NDJSON log. The command exits non-zero if the file is missing or contains no valid rows. The JSON comparison reports in this directory use different fields.

**How to read ratios:** On polyglot rows, **`in/native < 1`** means inauguration finished faster than that native check for the same sample. On self-host, the front-only `in build` wall time is compared to an incremental **Cargo release** rebuild (not a clean `cargo clean` cold build).
