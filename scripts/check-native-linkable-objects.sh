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

echo "native linkable object checks passed"
