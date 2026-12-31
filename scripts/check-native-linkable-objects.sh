#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if [[ "$(uname -s)" != "Linux" ]] || [[ "$(uname -m)" != "x86_64" ]]; then
  echo "native-linkable-objects: skip x86_64 linker runtime (requires Linux x86_64)"
  exit 0
fi

if ! command -v cc >/dev/null 2>&1; then
  echo "native-linkable-objects: skip x86_64 linker runtime (cc not installed)"
  exit 0
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# Android's scalar C ABI can be exercised on Linux without an Android SDK.
# A floating identity alone can pass by leaving the incoming XMM register alone.
cat > "$TMP/android.in" <<'SRC'
extern c fn _adjust(value: Int) -> Int;
fn adjusted(value: Int) -> Int { return _adjust(value) + 5; }
fn probe(value: f32) -> f32 { return value; }
fn difference(a: f32, b: f32) -> f32 { return probe(a) - b; }
fn mixed(a: f32, b: Int, c: f32, d: Int, e: Int, f: Int, g: f32) -> f32 {
  if b == 41 { return a - c + g; }
  return 0.0;
}
fn pair(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int, left: Int, right: Int) -> Int {
  left[0] = g + e;
  right[0] = h - f;
  return a - b;
}
SRC
env in compile --path "$TMP/android.in" --target native --target-triple x86_64-linux-android \
  --linkage static-lib --profile lean --out "$TMP/x86_64.o" --json > "$TMP/x86_64.json"

# AArch64 ELF must keep distinct C names even when they differ only by '-' and '_'.
cat >> "$TMP/android.in" <<'SRC'
extern c fn probe-one(value: Int) -> Int;
extern c fn probe_one(value: Int) -> Int;
fn dashed(value: Int) -> Int { return probe-one(value); }
fn underscored(value: Int) -> Int { return probe_one(value); }
SRC
cat > "$TMP/android.c" <<'SRC'
long _adjust(long n) { return n * 2; }
#ifdef __aarch64__
long dash(long) __asm__("probe-one");
long underscore(long) __asm__("probe_one");
long dash(long n) { return n + 7; }
long underscore(long n) { return n - 3; }
extern long dashed(long), underscored(long);
#endif
extern long adjusted(long);
extern float probe(float), difference(float, float);
extern float mixed(float, long, float, long, long, long, float);
extern long pair(long, long, long, long, long, long, long, long, long *, long *);
int main(void) {
#ifdef __aarch64__
    if (dashed(11) != 18 || underscored(11) != 8) return 4;
#endif
    static long out[] = {71, -101, 73, -203, 75};
    if (pair(1, 3, 5, 7, 9, 11, 13, 17, out + 1, out + 3) != -2 ||
        out[0] != 71 || out[1] != 22 || out[2] != 73 || out[3] != 6 || out[4] != 75) return 2;
    return adjusted(17) != 39 || probe(-1.25f) != -1.25f ||
           difference(7.25f, 3.5f) != 3.75f || mixed(1.5f, 41, 3.25f, 2, 3, 4, 8.0f) != 6.25f;
}
#ifdef __aarch64__
__asm__(".global _start\n_start: mov x18,#735\nbl main\ncmp x18,#735\nb.eq 1f\nmov x0,#3\n1: mov x8,#93\nsvc #0");
#endif
SRC
env in compile --path "$TMP/android.in" --target native --target-triple aarch64-linux-android \
  --linkage static-lib --profile lean --out "$TMP/aarch64.o" --json > "$TMP/aarch64.json"
env in compile --path "$TMP/android.in" --target native --target-triple aarch64-unknown-linux-gnu \
  --linkage static-lib --profile lean --out "$TMP/arm-linux.o" --json > "$TMP/arm-linux.json"
for object in aarch64 arm-linux; do
  for symbol in _adjust probe-one probe_one; do
    readelf -Wr "$TMP/$object.o" | grep -q "R_AARCH64_CALL26 .* $symbol + 0"
  done
done
cc -fPIC -shared -Wl,-z,text,-z,defs "$TMP/android.c" "$TMP/x86_64.o" -o "$TMP/android.so"
cc "$TMP/android.c" "$TMP/x86_64.o" -o "$TMP/android"
"$TMP/android"

# The Inuit clip helper passes packed records by value. With seven SSE
# arguments a quad spills intact, leaving xmm7 free for the trailing scalar.
cat > "$TMP/records.in" <<'SRC'
struct Quad { f32 a; f32 b; f32 c; f32 d }
struct Point { f32 x; f32 y }
fn ordered(p: Point) -> Int {
  if p.x < p.y { return 1; }
  return 0;
}
fn clip(q: Quad, p: Point, flag: Int) -> f32 {
  if flag == 41 { return q.a - q.b + q.c - q.d + p.x - p.y; }
  return 0.0;
}
SRC
cp "$TMP/records.in" "$TMP/hfa.in"
cat >> "$TMP/hfa.in" <<'SRC'
fn tag(p: Point) -> Int { return p.y.to_bits(); }
fn nested(left: f32, q: Quad, flag: Int, p: Point, right: f32, check: Int) -> f32 {
  if check == 17 { return left + clip(q, p, flag + ordered(p)) - right; }
  return 0.0;
}
SRC
cat >> "$TMP/records.in" <<'SRC'
fn spill(a: f32, b: f32, c: f32, d: f32, e: f32, f: f32, g: f32, q: Quad, h: f32) -> f32 {
  return g + q.b - q.d + h;
}
SRC
cat > "$TMP/records.c" <<'SRC'
typedef struct { float a, b, c, d; } Quad;
typedef struct { float x, y; } Point;
extern long ordered(Point);
extern float clip(Quad, Point, long);
#ifdef __aarch64__
extern long tag(Point);
extern float nested(float, Quad, long, Point, float, long);
#else
extern float spill(float, float, float, float, float, float, float, Quad, float);
#endif
int main(void) {
    Quad q = {1.25f, 2, 4, 8};
    if (!ordered((Point){-1, 2}) || ordered((Point){3, 1})) return 2;
    if (clip(q, (Point){16, 32}, 41) != -20.75f) return 1;
#ifdef __aarch64__
    if (tag((Point){3, -9.5f}) != 0xc1180000L) return 3;
    return nested(10, q, 40, (Point){16, 32}, 0.5f, 17) != -11.25f;
#else
    return spill(1, 2, 3, 4, 5, 6, 7, q, 9.5f) != 10.5f;
#endif
}
#ifdef __aarch64__
__asm__(".global _start\n_start: bl main\nmov x8,#93\nsvc #0");
#endif
SRC
env in compile --path "$TMP/records.in" --target native --target-triple x86_64-linux-android \
  --linkage static-lib --profile lean --out "$TMP/records.o"
cc "$TMP/records.c" "$TMP/records.o" -o "$TMP/records"
"$TMP/records"

# SysV only defines the low byte of a Bool argument. Use unsigned long at
# the C call site to put known garbage above it, including in stack slots.
cat > "$TMP/bool.in" <<'SRC'
struct Point { f32 x; f32 y }
fn take(p: Point, flag: Bool) -> Int {
  if flag { return 1; }
  if p.x < p.y { return 0; }
  return -2;
}
fn take_stack(p: Point, a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, flag: Bool) -> Int {
  if p.x >= p.y { return -2; }
  if flag == false { return 0; }
  if flag == true { return 1; }
  return -1;
}
fn plain(flag: Bool) -> Int {
  if flag == false { return 0; }
  if flag == true { return 1; }
  return -1;
}
fn plain_stack(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, flag: Bool) -> Int {
  if flag == false { return 0; }
  if flag == true { return 1; }
  return -1;
}
SRC
cat > "$TMP/bool.c" <<'SRC'
#include <stdio.h>
typedef struct { float x, y; } Point;
extern long take(Point, unsigned long), plain(unsigned long);
extern long take_stack(Point, long, long, long, long, long, long, unsigned long);
extern long plain_stack(long, long, long, long, long, long, unsigned long);
int main(void) {
    const Point p = {-1, 2};
    int failed = 0;
    for (long expected = 0; expected <= 1; ++expected) {
        unsigned long word = expected ? 0x101UL : 0x100000000UL;
        long a = take(p, word), b = take_stack(p, 1, 2, 3, 4, 5, 6, word);
        long c = plain(word), d = plain_stack(1, 2, 3, 4, 5, 6, word);
        if (a != expected || b != expected || c != expected || d != expected) {
            fprintf(stderr, "SysV Bool %#lx: Point reg/stack=%ld/%ld plain reg/stack=%ld/%ld expected=%ld\n",
                    word, a, b, c, d, expected);
            failed = 1;
        }
    }
    return failed;
}
SRC
env in compile --path "$TMP/bool.in" --target native --target-triple x86_64-linux-android \
  --linkage static-lib --profile lean --out "$TMP/bool.o"
cc "$TMP/bool.c" "$TMP/bool.o" -o "$TMP/bool"
"$TMP/bool"

for target in aarch64-linux-android aarch64-unknown-linux-gnu; do
  env in compile --path "$TMP/hfa.in" --target native --target-triple "$target" \
    --linkage static-lib --profile lean --out "$TMP/$target.o"
  if command -v clang >/dev/null && command -v ld.lld >/dev/null && command -v qemu-aarch64 >/dev/null; then
    clang --target="$target" -fuse-ld=lld -nostdlib -static -fno-stack-protector \
      "$TMP/records.c" "$TMP/$target.o" -o "$TMP/$target"
    qemu-aarch64 "$TMP/$target"
  fi
done

if command -v clang >/dev/null && command -v ld.lld >/dev/null && command -v qemu-aarch64 >/dev/null; then
  clang --target=aarch64-linux-android24 -fuse-ld=lld -nostdlib -static -fno-stack-protector \
    "$TMP/android.c" "$TMP/aarch64.o" -o "$TMP/android-arm64"
  qemu-aarch64 "$TMP/android-arm64"
  clang --target=aarch64-unknown-linux-gnu -fuse-ld=lld -nostdlib -static -fno-stack-protector \
    "$TMP/android.c" "$TMP/arm-linux.o" -o "$TMP/linux-arm64"
  qemu-aarch64 "$TMP/linux-arm64"
fi

# SysV requires rsp % 16 == 8 at entry, including calls made with a spilled
# left operand. Read rsp before any C compiler prologue can change it.
cat > "$TMP/alignment.in" <<'SRC'
extern C fn entry_offset() -> Int
extern C fn register_offset(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int) -> Int
fn standalone() -> Int { return entry_offset(); }
fn nested() -> Int { return 1 + entry_offset(); }
fn registers() -> Int { return 1 + register_offset(1, 2, 3, 4, 5, 6); }
fn main() -> void { return; }
SRC
cat > "$TMP/alignment.S" <<'SRC'
.text
.globl entry_offset, register_offset
entry_offset:
    mov %rsp, %rax
    and $15, %rax
    ret
register_offset:
    mov %rsp, %rax
    and $15, %rax
    add %rdi, %rax
    add %rsi, %rax
    add %rdx, %rax
    add %rcx, %rax
    add %r8, %rax
    add %r9, %rax
    ret
.section .note.GNU-stack,"",@progbits
SRC
cat > "$TMP/alignment.c" <<'SRC'
#include <stdio.h>
extern long standalone(void), nested(void), registers(void);
int main(void) {
    long a = standalone(), b = nested(), c = registers();
    printf("SysV alignment: standalone=%ld nested=%ld registers=%ld\n", a, b, c);
    return a != 8 || b != 9 || c != 30;
}
SRC
env in compile --path "$TMP/alignment.in" --target native --target-triple x86_64-unknown-linux-gnu --linkage static-lib --entry standalone --out "$TMP/alignment.o" --json > "$TMP/alignment.json"
cc -no-pie "$TMP/alignment.c" "$TMP/alignment.S" "$TMP/alignment.o" -o "$TMP/alignment"
"$TMP/alignment"

cat > "$TMP/answer.in" <<'SRC'
fn answer() -> Int { return 42; }
fn main() -> void { return; }
SRC

cat > "$TMP/harness.c" <<'SRC'
extern long answer(void);
int main(void) { return (int)answer(); }
SRC

env in compile --path "$TMP/answer.in" --target native --target-triple x86_64-unknown-linux-gnu --linkage static-lib --entry answer --out "$TMP/answer.o" --json > "$TMP/answer.json"

python3 - "$TMP" <<'PY'
from pathlib import Path
import json
import sys

tmp = Path(sys.argv[1])
data = json.loads((tmp / "answer.json").read_text())
obj = (tmp / "answer.o").read_bytes()

def require(condition, message):
    if not condition:
        raise SystemExit(message)

require(data.get("success") is True, "compile failed")
require(data.get("reason_code") == "native-object-subset", "object reason mismatch")
require(obj[:4] == b"\x7fELF", "object missing ELF magic")
require(obj[4] == 2, "object class mismatch")
require(int.from_bytes(obj[16:18], "little") == 1, "object type mismatch")
require(int.from_bytes(obj[18:20], "little") == 62, "object machine mismatch")
PY

cc "$TMP/harness.c" "$TMP/answer.o" -o "$TMP/harness"
set +e
"$TMP/harness"
code=$?
set -e
if [[ "$code" -ne 42 ]]; then
  echo "native-linkable-objects: linked harness exit mismatch: $code" >&2
  exit 1
fi

cat > "$TMP/global.in" <<'SRC'
var count: Int = 41
extern C fn host_adjust(value: Int) -> Int
fn answer() -> Int { count = host_adjust(count); return count; }
fn main() -> void { return; }
SRC
cat > "$TMP/global-harness.c" <<'SRC'
extern long answer(void);
long host_adjust(long value) { return value + 1; }
int main(void) { return (int)answer(); }
SRC
for profile in default lean harden; do
  env in compile --path "$TMP/global.in" --target native --target-triple x86_64-unknown-linux-gnu --linkage static-lib --entry answer --profile "$profile" --out "$TMP/global.o" --json > "$TMP/global.json"
  python3 - "$TMP/global.json" <<'PYREPORT'
import json
import sys
report = json.load(open(sys.argv[1]))
assert report.get("success") and not report.get("degradations"), report
PYREPORT
  # These owned object bodies use absolute references rather than PIC.
  cc -no-pie "$TMP/global-harness.c" "$TMP/global.o" -o "$TMP/global-harness"
  set +e
  "$TMP/global-harness"
  code=$?
  set -e
  if [[ "$code" -ne 42 ]]; then
    echo "native-linkable-objects: $profile global/external-call exit mismatch: $code" >&2
    exit 1
  fi
done

cat > "$TMP/graphics.h" <<'SRC'
#pragma once
typedef struct { long width, height; } Surface;
const Surface *current_surface(void);
long pixel_index(const Surface *, long x, long y);
SRC
cat > "$TMP/frame.in" <<'SRC'
import "graphics.h";
fn frame() -> Int { return current_surface(); }
SRC
cat > "$TMP/graphics.in" <<'SRC'
import "./frame.in";
import "./graphics.h";
fn sample() -> Int { return pixel_index(frame(), 7, 3); }
fn main() -> void { return; }
SRC
cat > "$TMP/graphics.c" <<'SRC'
#include "graphics.h"
static const Surface frame = { 13, 5 };
const Surface *current_surface(void) { return &frame; }
long pixel_index(const Surface *surface, long x, long y) {
    if (surface != &frame || y >= surface->height) return -1;
    return y * surface->width + x;
}
extern long sample(void);
int main(void) { return sample() == 46 ? 0 : 1; }
SRC
env in compile --path "$TMP/graphics.in" --target native --target-triple x86_64-unknown-linux-gnu --linkage static-lib --entry sample --out "$TMP/graphics.o" --json > "$TMP/graphics.json"
python3 - "$TMP/graphics.json" <<'PY'
import json, sys
report = json.load(open(sys.argv[1]))
assert report.get("success") and not report.get("degradations"), report
PY
cc -no-pie "$TMP/graphics.c" "$TMP/graphics.o" -o "$TMP/graphics"
"$TMP/graphics"

python3 scripts/check-guest-tables.py "$TMP"

# The guest x86_64-unknown-none has no vector registers. Its floats are
# computed in software and give the bits that the registers of this machine
# give.
cat > "$TMP/floats.in" <<'SRC'
// Floats as their bits, for a program in C.
fn inauguration_add(a: Int, b: Int) -> Int {
    return (f64_from_bits(a) + f64_from_bits(b)).to_bits();
}

fn inauguration_multiply(a: Int, b: Int) -> Int {
    return (f64_from_bits(a) * f64_from_bits(b)).to_bits();
}

fn inauguration_divide(a: Int, b: Int) -> Int {
    return (f64_from_bits(a) / f64_from_bits(b)).to_bits();
}

fn inauguration_less(a: Int, b: Int) -> Int {
    if f64_from_bits(a) < f64_from_bits(b) {
        return 1;
    }
    return 0;
}
SRC

cat > "$TMP/floats-harness.c" <<'SRC'
#include <stdint.h>
#include <stdio.h>
#include <string.h>
extern int64_t inauguration_add(int64_t, int64_t), inauguration_multiply(int64_t, int64_t),
    inauguration_divide(int64_t, int64_t), inauguration_less(int64_t, int64_t);

static double value(int64_t bits) {
    double result;
    uint64_t pattern = (uint64_t)bits;
    memcpy(&result, &pattern, 8);
    return result;
}

static int64_t bits(double value) {
    uint64_t pattern;
    memcpy(&pattern, &value, 8);
    return (int64_t)pattern;
}

/* Two results agree when their bits are equal, or when both are not numbers. */
static int agree(double expected, int64_t got) {
    double result = value(got);
    return bits(expected) == got || (expected != expected && result != result);
}

int main(void) {
    const int64_t values[] = {
        0, 1, -1, 0x3ff0000000000000LL, 0xbfe0000000000000LL, 0x0000000000000001LL,
        0x000fffffffffffffLL, 0x7fefffffffffffffLL, 0x7ff0000000000000LL, 0xfff0000000000000LL,
        0x7ff8000000000000LL, 0x7ff0000000000001LL, 0x3e7ad7f29abca9LL, 0x400921fb54442d18LL,
    };
    long checked = 0;
    for (unsigned i = 0; i < sizeof values / sizeof *values; i++) {
        for (unsigned j = 0; j < sizeof values / sizeof *values; j++) {
            int64_t a = values[i], b = values[j];
            double x = value(a), y = value(b);
            if (!agree(x + y, inauguration_add(a, b))
                || !agree(x * y, inauguration_multiply(a, b))
                || !agree(x / y, inauguration_divide(a, b))
                || inauguration_less(a, b) != (x < y)) {
                fprintf(stderr, "native-linkable-objects: software floats differ for %016llx and %016llx\n",
                        (unsigned long long)a, (unsigned long long)b);
                return 1;
            }
            checked++;
        }
    }
    printf("native-linkable-objects: %ld pairs of floats give the same bits in software\n", checked);
    return 0;
}
SRC

env in compile --path "$TMP/floats.in" --target native --target-triple x86_64-unknown-none \
  --linkage static-lib --profile lean --out "$TMP/floats.o" --json > "$TMP/floats.json"
python3 - "$TMP/floats.json" <<'PYREPORT'
import json
import sys
report = json.load(open(sys.argv[1]))
assert report.get("success") and not report.get("degradations"), report
PYREPORT
cc -O1 -ffp-contract=off -static "$TMP/floats-harness.c" "$TMP/floats.o" -o "$TMP/floats-harness"
"$TMP/floats-harness"

# Memory the caller lends: a function takes bytes from a block that the caller
# gives, allocates nothing, and says how much was needed when it runs out.
cat > "$TMP/lends.in" <<'SRC'
// Takes `want` bytes aligned to `align` from the block that starts at `block`
// and has `len` bytes, of which `used[0]` are taken already. Returns the
// address of the bytes and counts them as taken. When the room is too small
// it writes the size the block needed into `needed[0]` and returns 0.
fn inauguration_take(block: Int, len: Int, used: Int, want: Int, align: Int, needed: Int) -> Int {
    if align <= 0 || (align & (align - 1)) != 0 {
        needed[0] = -1;
        return 0;
    }
    let next: Int = used[0];
    let skip: Int = (0 - (block + next)) & (align - 1);
    let total: Int = next + skip + want;
    if want < 0 || total > len {
        needed[0] = total;
        return 0;
    }
    used[0] = total;
    return block + next + skip;
}
SRC

cat > "$TMP/lends-harness.c" <<'SRC'
#include <stdint.h>
#include <stdio.h>
#include <string.h>
extern int64_t inauguration_take(int64_t block, int64_t len, int64_t used, int64_t want, int64_t align, int64_t needed);

/* The same rule in C, beside it. */
static int64_t take(unsigned char *block, int64_t len, int64_t *used, int64_t want, int64_t align, int64_t *needed) {
    if (align <= 0 || (align & (align - 1)) != 0) {
        *needed = -1;
        return 0;
    }
    int64_t next = *used;
    int64_t skip = (-(int64_t)(uintptr_t)(block + next)) & (align - 1);
    int64_t total = next + skip + want;
    if (want < 0 || total > len) {
        *needed = total;
        return 0;
    }
    *used = total;
    return (int64_t)(uintptr_t)(block + next + skip);
}

static uint32_t state = 20261222u;
static uint32_t next_random(void) {
    state = state * 1664525u + 1013904223u;
    return state >> 8;
}

int main(void) {
    _Alignas(64) unsigned char block[4096];
    int64_t used_inauguration = 0, used_c = 0;
    long taken = 0, refused = 0, refused_for_room = 0;
    for (int i = 0; i < 4000; i++) {
        int64_t want = next_random() % 16 == 0 ? -(int64_t)(next_random() % 9) : (int64_t)(next_random() % 700);
        int64_t aligns[] = {0, 1, 2, 3, 4, 8, 16, 32, 64, 128};
        int64_t align = aligns[next_random() % (sizeof aligns / sizeof *aligns)];
        int64_t needed_inauguration = -12345, needed_c = -12345;
        int64_t got = inauguration_take((int64_t)(uintptr_t)block, (int64_t)sizeof block, (int64_t)(uintptr_t)&used_inauguration, want, align, (int64_t)(uintptr_t)&needed_inauguration);
        int64_t expected = take(block, (int64_t)sizeof block, &used_c, want, align, &needed_c);
        if (got != expected || needed_inauguration != needed_c || used_inauguration != used_c) {
            fprintf(stderr, "native-linkable-objects: memory the caller lends differs at take %d: %lld against %lld\n", i, (long long)got, (long long)expected);
            return 1;
        }
        if (got == 0) {
            refused++;
            /* The block has no room left for a request that is valid. The
               caller then lends a fresh block, and the takes go on. */
            if (want >= 0 && (align & (align - 1)) == 0) {
                refused_for_room++;
                used_inauguration = used_c = 0;
            }
        } else {
            taken++;
        }
    }
    if (refused_for_room == 0) {
        fprintf(stderr, "native-linkable-objects: no valid take was refused for lack of room\n");
        return 1;
    }
    printf("native-linkable-objects: %ld takes from memory the caller lends agree, and %ld refusals name the size needed, %ld of them for lack of room\n", taken, refused, refused_for_room);
    return 0;
}
SRC

env in compile --path "$TMP/lends.in" --target native --target-triple x86_64-unknown-none \
  --linkage static-lib --profile lean --out "$TMP/lends.o" --json > "$TMP/lends.json"
python3 - "$TMP/lends.json" "$TMP/lends.o" <<'PYREPORT'
import json
import subprocess
import sys
report = json.load(open(sys.argv[1]))
assert report.get("success") and not report.get("degradations"), report
# Nothing is allocated: the code calls no function outside itself.
undefined = [line for line in subprocess.run(["nm", sys.argv[2]], capture_output=True, text=True).stdout.splitlines() if line.startswith("                 U ")]
assert not undefined, undefined
PYREPORT
cc -O1 -ffp-contract=off -static "$TMP/lends-harness.c" "$TMP/lends.o" -o "$TMP/lends-harness"
"$TMP/lends-harness"

echo "native linkable object checks passed"
