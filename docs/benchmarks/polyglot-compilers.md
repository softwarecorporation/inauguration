# Polyglot compiler wall times

Median milliseconds (min–max) for 7 alternating native/`in` pairs after 1 warm-up per tool. Expected `answer()` = 42. Failed rows show time spent attempting the work and do not count toward comparisons. A ratio below 1 means a lower `in` median. Overlapping ranges warrant caution.

## Object code

Both emit native object code. `in` packages it as a static library; Go uses its own object format. Compilers may omit unused functions such as Rust’s private `answer`.

Lower median: `in` 5, native 0, tied 0.

| Language | Native tool | Native ms | `in` ms | `in`/native | Answers (native / `in`) | Status |
|---|---|---:|---:|---:|---|---|
| C | `clang` | 20.27 (19.87–20.58) | 6.19 (5.97–6.47) | 0.305 | 42 / 42 | ok |
| C++ | `clang++` | 19.86 (19.81–20.75) | 6.20 (6.00–6.43) | 0.312 | 42 / 42 | ok |
| Rust | `rustc` | 29.26 (29.07–30.23) | 24.18 (23.62–30.30) | 0.826 | 42 / 42 | ok |
| Go | `go` | 14.07 (13.83–14.49) | 6.23 (5.97–6.56) | 0.443 | 42 / 42 | ok |
| Swift | `swiftc` | 107.54 (106.74–108.64) | 6.61 (6.47–6.79) | 0.061 | 42 / 42 | ok |
| D | `ldc2` | 27.72 (27.48–28.03) | 6.22 (5.86–6.60) | n/a | 42 / 0 | wrong answer |

## Bytecode

The native tool performs a bytecode step. `in` emits an executable. These commands do different work.

Lower median: `in` 1, native 1, tied 0.

| Language | Native tool | Native ms | `in` ms | `in`/native | Answers (native / `in`) | Status |
|---|---|---:|---:|---:|---|---|
| Python | `python3` | 27.34 (27.08–27.61) | 55.19 (54.67–56.35) | 2.019 | 42 / 42 | ok |
| Java | `javac` | 161.87 (161.11–176.76) | 56.60 (55.93–59.40) | 0.350 | 42 / 42 | ok |

## Type check

The native tool performs a type check step. `in` emits an executable. These commands do different work.

Lower median: `in` 1, native 0, tied 0.

| Language | Native tool | Native ms | `in` ms | `in`/native | Answers (native / `in`) | Status |
|---|---|---:|---:|---:|---|---|
| TypeScript | `bunx` | 247.74 (242.36–255.76) | 57.87 (56.84–60.17) | 0.234 | 42 / 42 | ok |
| Nim | `nim` | 117.20 (116.36–117.75) | 6.26 (5.97–6.53) | n/a | 42 / n/a | compile failed |

Nim (in): unresolved identifier `#unsupported-nim-discarded-value` in `main`

## Syntax check

The native tool performs a syntax check step. `in` emits an executable. These commands do different work.

Lower median: `in` 0, native 5, tied 0.

| Language | Native tool | Native ms | `in` ms | `in`/native | Answers (native / `in`) | Status |
|---|---|---:|---:|---:|---|---|
| V | `v` | 17.22 (16.67–17.84) | 55.17 (54.13–56.56) | 3.204 | 42 / 42 | ok |
| JavaScript | `node` | 21.32 (20.54–22.44) | 55.72 (54.76–57.33) | 2.614 | 42 / 42 | ok |
| Ruby | `ruby` | 8.20 (8.07–8.50) | 54.54 (54.27–55.86) | 6.654 | 42 / 42 | ok |
| Zig | `zig` | 35.87 (35.30–36.76) | 55.51 (54.80–70.19) | 1.548 | 42 / 42 | ok |
| PHP | `php` | 45.18 (44.45–46.56) | 56.25 (55.28–57.34) | 1.245 | 42 / 42 | ok |

## Reproduce

These tiny samples measure CLI startup and compilation, not project builds or runtime speed. Before warm-up, the harness calls `answer` through native drivers or interpreters, loads the emitted bytecode, and calls the `in` archive symbol or reads the executable exit code. Drivers adapt empty entry points only for verification. Type and syntax checks produce no runnable artifact, so their execution checks use separate drivers.

Each warm-up and timed command uses the unchanged sample and default optimization and cache settings. The harness deletes and recreates the output directory before every command, including sidecar files. It checks every expected artifact is nonempty. System and toolchain caches remain warm. Cleanup, verification drivers, execution and report validation are outside the timer.

`in compile --target native --entry answer --json` adds `--linkage static-lib` only for object rows. Put the listed tools (including `tsc` on PATH for Bun) on the host. See [JSON](polyglot-compilers.json) for commands, versions and individual runs.

- 2026-12-30T22:58:50Z, macOS-27.0-arm64-arm-64bit-Mach-O, Apple M5 Pro, 15 logical CPUs
- Load (1/5/15 minutes): [3.92, 6.18, 7.41] before, [3.92, 6.07, 7.35] after
- `in 0.9.322`, commit `29959a778b7aafe672f170a3924bfea88f7e8cd8`, binary SHA-256 `d24e21b3dfbc77f180f8ac17f60cd9c714899284da4c71c8f84eac7109e6ecb7`

```sh
IN_BIN=/path/to/release/in IN_COMMIT=29959a778b7aafe672f170a3924bfea88f7e8cd8 BENCH_RUNS=7 BENCH_WARMUP_RUNS=1 ./scripts/bench-polyglot-compilers.sh
```
