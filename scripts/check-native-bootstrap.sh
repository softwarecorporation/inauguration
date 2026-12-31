#!/usr/bin/env bash
# The Rust CLI seeds stage 1. Subsequent frontends see only stdin and stdout.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
seed=${IN_BIN:-$root/in-cli/target/release/in}
source_file=$root/apps/in-compiler-bootstrap/native.in
if [[ $# -ne 0 && ( $# -ne 2 || $1 != --out || -z ${2:-} ) ]]; then
  echo 'usage: check-native-bootstrap.sh [--out compiler]' >&2
  exit 2
fi
if [[ $(uname -sm) != 'Darwin arm64' ]]; then
  echo 'native bootstrap requires macOS arm64' >&2
  exit 1
fi
work=$(mktemp -d "${TMPDIR:-/tmp}/in-native-bootstrap.XXXXXX")
trap 'rm -rf "$work"' EXIT
unset IN_SKIP_VERIFY IN_PARSER
export IN_STRICT_LOWERING=1 IN_COMPILE_CACHE=0 MACOSX_DEPLOYMENT_TARGET=14.0
sdk=$(xcrun --sdk macosx --show-sdk-path)
assembler=$(xcrun --find as)
linker=$(xcrun --find ld)
echo "seed: $seed; assembler: $assembler; linker: $linker; SDK: $sdk"
shasum -a 256 "$seed" "$source_file"

# Keep the basename fixed for the Mach-O ad-hoc signature. Compare whole
# executables, not just disassembly with the addresses or data removed.
compile() {
  local compiler=$1 input=$2 out=$3
  env -i PATH=/no-toolchain "$compiler" <"$input" >"$out.s"
  "$assembler" -arch arm64 -o "$out.o" "$out.s"
  "$linker" -arch arm64 -macos_version_min "$MACOSX_DEPLOYMENT_TARGET" -syslibroot "$sdk" \
    -e _main -lSystem -no_uuid -o "$out" "$out.o"
}

mkdir "$work/1" "$work/2" "$work/3"
"$seed" build --path "$source_file" --out "$work/1/compiler"
compile "$work/1/compiler" "$source_file" "$work/2/compiler"
compile "$work/2/compiler" "$source_file" "$work/3/compiler"
for suffix in .s .o ''; do
  cmp "$work/2/compiler$suffix" "$work/3/compiler$suffix"
done
env -i PATH=/no-toolchain "$work/3/compiler" <"$source_file" | cmp - "$work/2/compiler.s"
shasum -a 256 "$work"/{1,2,3}/compiler "$work/3/compiler.s"
otool -L "$work/3/compiler"
nm -uj "$work/3/compiler" | LC_ALL=C sort >"$work/imports"
printf '%s\n' _bcmp _calloc _exit _memcmp _memcpy _memmove _read _write | diff -u - "$work/imports"

run() {
  local exe=$1 expected=$2 status=0
  env -i PATH=/no-toolchain "$exe" </dev/null >"$exe.stdout" || status=$?
  if [[ $status -ne $expected ]]; then
    echo "$exe: expected exit $expected, got $status" >&2
    exit 1
  fi
  cmp "$work/expected" "$exe.stdout"
}

program() {
  local name=$1 expected=$2 stdout=$3 src="$work/$1.in"
  cat >"$src"
  printf '%s' "$stdout" >"$work/expected"
  "$seed" build --path "$src" --out "$work/$name"
  run "$work/$name" "$expected"
  for n in 1 2 3; do
    compile "$work/$n/compiler" "$src" "$work/$n/$name"
    run "$work/$n/$name" "$expected"
    cmp "$work/1/$name.s" "$work/$n/$name.s"
  done
}

program utf8 42 'λ€😀' <<'IN'
fn main() -> Int { print("λ€😀"); return 42; }
IN

program recursion 43 $'ok!\n' <<'IN'
fn main() -> Int {
  let n = 0;
  let sum = 0;
  while n < 5 { sum = sum + n; n = n + 1; }
  if sum == 10 && fib(9) == 34 { print("ok!\n"); return 3 * sum + 13; }
  return 7;
}
fn fib(n: Int) -> Int {
  if n < 2 { return n; }
  return fib(n - 1) + fib(n - 2);
}
IN

program effects 157 '' <<'IN'
var trace: Int = 0;
fn mark(n: Int) -> Int { trace = trace * 10 + n; return n; }
fn pair(a: Int, b: Int) -> Int { return a * 7 + b; }
fn main() -> Int {
  if false && mark(8) != 0 { return 12; }
  let v = pair(mark(1), pair(mark(2), mark(3)));
  if true || mark(9) != 0 { return trace + v + 10; }
  return 17;
}
IN

program operands 68 '' <<'IN'
var offset: Int = 7;
fn f(x: Int) -> Int { return x + offset; }
fn main() -> Int {
  let y = 3;
  if y < offset { return 90 - 2 * f(y + 1); }
  return 5;
}
IN

program comparisons 42 '' <<'IN'
var calls: Int = 0;
fn limit() -> Int { calls += 1; return 4096; }
fn main() -> Int {
  let x = -1;
  let negative = x < 0;
  if negative != true { return 3; }
  if x >= 4095 { return 5; }
  if x < 0 || limit() == 4096 { x = 4095; }
  while x <= 4095 { x += 1; }
  if x > 4096 { return 7; }
  if x == limit() { return 41 + calls; }
  return 9;
}
IN

program slots 42 '' <<'IN'
fn combine(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int) -> Int {
  let x = b + a * c;
  h = h + 1;
  return x + d + e + f + g + h + 4095 - 4096;
}
fn main() -> Int {
  let keep = 7;
  let x = combine(1, 2, 3, 4, 5, 6, 7, 8);
  return x + keep;
}
IN

program locals 42 '' <<'IN'
fn mix(x: Int, shift: Int, mask: Int, y: Int) -> Int {
  if x < y || y <= shift { return 1; }
  if x - y * shift != 14 { return 2; }
  if ((x << shift) >> shift) != x { return 3; }
  if x % y != 2 || x / y != 4 { return 4; }
  let lower = x & mask;
  if true {
    let mask = y + 1;
    if (x & mask) != 2 { return 5; }
  }
  return (lower ^ y) + (x | y);
}
fn main() -> Int { return mix(26, 2, 15, 6); }
IN

program masks 42 '' <<'IN'
fn bits(x: Int, y: Int) -> Int {
  if (x >> 63) != -1 || (x >> 0) != x { return 1; }
  if (x & 0) != 0 || (x & 0x7fffffffffffffff) != 0x7fffffffffffffff { return 2; }
  if ((x & 0x7f800000) >> 23) != 255 { return 3; }
  if (y | 0x80000000) != 0x8000002a || (y ^ 0x8080) != 0x80aa { return 4; }
  if (y << 1 + 2) != 336 || y * 65535 + 42 != y * 65536 { return 5; }
  return (y << 32) >> 32;
}
fn main() -> Int { return bits(-1, 42); }
IN

program memory 86 '' <<'IN'
extern c fn calloc(count: Int, size: Int) -> Int;
fn main() -> Int {
  let p = calloc(2, 8);
  if p == 0 { return 1; }
  store64(p, 4294967351);
  store8(p + 8, 27);
  return load64(p) % 65536 + load8(p + 8) + str-len("a\nb!");
}
IN

program narrow-memory 42 '' <<'IN'
extern c fn calloc(count: Int, size: Int) -> Int;
fn main() -> Int {
  let p = calloc(2, 8);
  if p == 0 { return 1; }
  store64(p, -1);
  store16(p + 1, 0x180AB);
  if load16(p + 1) != 0x80AB || load32(p) != 0xFF80ABFF { return 2; }
  store32(p + 3, 0x18000002A);
  if load32(p + 3) != 0x8000002A || load16(p + 6) != 0xFF80 { return 3; }
  if load16(p + 1) != 0x80AB { return 4; }
  return load8(p + 3);
}
IN

program address-words 42 '' <<'IN'
extern c fn calloc(count: Int, size: Int) -> Int;
fn fill(p: Int, i: Int) -> Int {
  p[0] = 0;
  p[i] = 38;
  p[i] += 4;
  return p[i];
}
fn main() -> Int {
  let p = calloc(4, 8);
  if p == 0 { return 1; }
  store64(p + 8, 93);
  store64(p + 24, 27);
  if fill(p, 2) != 42 || p[1] != 93 || p[3] != 27 { return 2; }
  return load64(p + 16);
}
IN

program constants 42 '' <<'IN'
package example.words
const MASK = 0xFFFFFFFF
const LOW: Int = -0x8000000000000000
var offset = -3
fn choose(x: Int) -> Int {
  if x < 0 { return 3 }
  else if x == 0o52 { return x }
  else if x > 255 { return 5 }
  else { return 7 }
}
fn main() -> Int {
  if LOW != -9223372036854775808 || MASK != 4294967295 { return 1 }
  if (0X7fffFFFFffffFFFF >> 32) != 2147483647 { return 9 }
  if true { let MASK = 0b101; offset += MASK }; // keep the outer constant
  let values = [
    40,
    41
  ]
  if MASK != 4294967295 || choose(256) != 5 || choose(0) != 7 { return 11 }
  return choose(values[0] + offset)
}
IN

program division 47 '' <<'IN'
fn divide(n: Int, d: Int) -> Int { return 7 + n / d; }
fn remainder(n: Int, d: Int) -> Int { return 11 + n % d; }
fn main() -> Int {
  if divide(7, 0) != 1 || remainder(7, 0) != 1 { return 3; }
  if divide(-17, 5) != 4 || remainder(-17, 5) != 9 { return 5; }
  return divide(81, 3) + remainder(17, 5);
}
IN

program constant-divisors 42 '' <<'IN'
fn check-divisions(x: Int, divisor: Int) -> Bool {
  if x / 7 != x / divisor || x % 7 != x % divisor { return false; }
  return x / 8 == x / (divisor + 1) && x % 8 == x % (divisor + 1);
}
fn main() -> Int {
  let max = 9223372036854775807;
  let min = -9223372036854775807 - 1;
  if !check-divisions(min, 7) || !check-divisions(max, 7) { return 2; }
  if !check-divisions(-56, 7) || !check-divisions(-55, 7) { return 3; }
  if min / 1 != min || max % 1 != 0 || min % 9223372036854775807 != -1 { return 4; }
  if min / 4611686018427387905 != -1 || max % 2147483647 != 1 { return 5; }
  return 300 / 7;
}
IN

program shadow 102 '' <<'IN'
fn main() -> Int {
  let x = 9;
  let y = 0;
  if true { let x: Int = x + 3; y = x; }
  return 10 * x + y;
}
IN

program compounds 42 '' <<'IN'
fn main() -> Int {
  var enabled: Bool = false;
  enabled |= true; enabled &= true; enabled ^= false;
  var n = 13;
  n -= 3; n *= 9; n /= 2; n %= 39;
  n <<= 4; n >>= 1; n |= 3; n &= 47; n ^= 9;
  if enabled { return n; }
  return 0;
}
IN

# Feed repository examples to each compiler without rewriting their source.
for example in antidecomp_sample:20 collatz:111 even_odd:1 factorial:120 fib:109 gcd:6 primes:10 sum:186; do
  program "${example%:*}" "${example#*:}" '' <"$root/examples/compile/${example%:*}.in"
done
for example in nested-range-jumps:6 range-bound-effects:15 range-inclusive:20 range-open-effects:8 \
               continue-compound:5 in-shift-precedence:42 compound-ops:25 array-continue:23 \
               array-bounds-effects:42 in-index-compound-effects:42 in-bit-compound-effects:42 \
               array-repeat-effects:42; do
  program "${example%:*}" "${example#*:}" '' <"$root/conformance/control-flow/${example%:*}.in"
done
for example in basic:4 direct-argument:42 length-effects:14 literal-index:42 local-return:42 return-writable:42; do
  program "array-${example%:*}" "${example#*:}" '' <"$root/conformance/types/array-${example%:*}.in"
done
program array-ops 3 '' <"$root/conformance/runtime/array-ops.in"

program array-alias 42 '' <<'IN'
fn main() -> Int {
  let xs = [11, 38, 99];
  let ys = xs;
  let sum = 0;
  for item in xs {
    if item == 99 { break; }
    sum += item;
    ys[1] = 31;
  }
  let empty: [Int] = [];
  return sum + array-len(empty);
}
IN

program writes 42 '' <<'IN'
var trace: Int = 0;
fn index() -> Int { trace = trace * 10 + 1; return -1; }
fn value() -> Int { trace = trace * 10 + 2; return 4; }
fn assign(xs: [Int]) -> Int { xs[index()] = value(); return 99; }
fn modify(xs: [Int]) -> Int { xs[index()] += value(); return 99; }
fn main() -> Int {
  let xs = [42];
  if assign(xs) != 1 || trace != 12 { return 3; }
  trace = 0;
  if modify(xs) != 1 || trace != 1 { return 5; }
  return xs[0];
}
IN

# Link a separate caller. The private helper takes Bool and must never appear
# in the C symbol table. Both public names retain their original spelling.
cat >"$work/words.in" <<'IN'
module example.words;
var bias = 0;
fn set-bias(n: Int) -> void { bias = n; }
fn choose(ok: Bool, x: Int) -> Int { if ok { return x; } return 0; }
fn total_words(a: Int, b: Int) -> Int { return choose(a < b, a + b + bias); }
IN
cat >"$work/caller.c" <<'C'
extern void set_bias(long) __asm__("_set-bias");
extern long total_words(long, long);
int main(void) {
    set_bias(0x10000000bL);
    if (total_words(2, -5) != 0) return 1;
    return total_words(-0x100000003L, 34) == 42 ? 42 : 2;
}
C
for n in 1 2 3; do
  env -i PATH=/no-toolchain "$work/$n/compiler" <"$work/words.in" >"$work/$n/words.s"
  cmp "$work/1/words.s" "$work/$n/words.s"
done
"$assembler" -arch arm64 -o "$work/words.o" "$work/3/words.s"
nm -gUj "$work/words.o" | LC_ALL=C sort >"$work/exports"
printf '%s\n' _set-bias _total_words | diff -u - "$work/exports"
xcrun clang -arch arm64 -isysroot "$sdk" "$work/caller.c" "$work/words.o" -o "$work/caller"
: >"$work/expected"
run "$work/caller" 42

reject() {
  local status=0
  printf '%s\n' "$1" | env -i PATH=/no-toolchain "$work/3/compiler" >"$work/bad.s" 2>"$work/error" || status=$?
  if [[ $status -ne 2 || -s $work/bad.s ]] || ! grep -Fq "$2" "$work/error"; then
    echo "expected rejection ($2): $1" >&2
    cat "$work/error" >&2
    exit 1
  fi
}
reject $'fn main() -> Int { print("\xff"); return 0; }' 'native.in: byte 26: invalid UTF-8'
reject $'fn main() -> Int { return 0; } // \x80' 'native.in: byte 34: invalid UTF-8'
status=0
printf 'fn main() -> Int { return 0; } // \xe2\x82' | env -i PATH=/no-toolchain "$work/3/compiler" >"$work/bad.s" 2>"$work/error" || status=$?
[[ $status -eq 2 && ! -s $work/bad.s ]]
printf 'native.in: byte 34: invalid UTF-8\n' | cmp - "$work/error"
reject 'fn f() -> Int { return 42; }' 'missing main'
reject 'module only; fn f(x: Bool) -> Int { return 42; }' 'module has no word exports'
reject 'module only; fn f() -> String { return "x"; }' 'module has no word exports'
reject 'fn main() -> Int { if true { return 1; } }' 'missing return'
reject 'fn main() -> Int { return false; }' 'type mismatch'
reject 'fn main() -> Int { if true == 1 { return 1; } return 0; }' 'type mismatch'
reject 'fn main() -> Int { let b = true; return 42 + b; }' 'type mismatch'
reject 'fn main() -> Int { return missing(1); }' 'unknown function'
reject 'fn main() -> Int { return load16(true); }' 'type mismatch'
reject 'fn main() -> Int { store32(0, "x"); return 0; }' 'type mismatch'
reject 'fn main() -> Int { let true = false; if true { return 1; } return 2; }' 'expected identifier'
reject 'fn test(false: Bool) -> Bool { return false; } fn main() -> Int { return 0; }' 'expected identifier'
reject 'fn test(x: Int, x: Int) -> Int { return x; } fn main() -> Int { return 0; }' 'duplicate parameter'
reject 'package a.; fn main() -> Int { return 0; }' 'expected identifier'
reject 'module a; module b; fn main() -> Int { return 0; }' 'duplicate module'
reject 'fn main() -> Int { var flag = true; flag += false; return 1; }' 'type mismatch'
reject 'fn main() -> Int { for i in 1..= { break; } return 1; }' 'missing range end'
reject 'fn main() -> Int { for i in 0..true {} return 1; }' 'type mismatch'
reject 'fn main() -> Int { for i in 0..3 {} return i; }' 'unknown variable'
reject 'fn main() -> Int { while true { break; } continue; return 0; }' 'outside loop'
reject 'fn main() -> Int { break; return 0; }' 'outside loop'
reject 'fn main() -> Int { if true { let x = 4; } return x; }' 'unknown variable'
reject 'fn main() -> Int { return array-len("abc"); }' 'type mismatch'
reject 'fn main() -> Int { let xs = [1, true]; return xs[0]; }' 'type mismatch'
reject 'fn main() -> Int { let xs = [1]; return xs[true]; }' 'type mismatch'
reject 'fn main() -> Int { let xs = [1]; xs[0] = false; return xs[0]; }' 'type mismatch'
reject 'fn main() -> Int { return [][0]; }' 'expected [Int]'
reject 'fn main() -> Int { let s = "abc"; return s[0]; }' 'expected [Int] or Int address'
reject 'fn main() -> Int { let p = 0; p[true] = 2; return 0; }' 'type mismatch'
reject 'fn main() -> Int { return array-len(array-repeat(1, 4097)); }' 'array size limit'
reject 'fn main() -> Int { return 9223372036854775808; }' 'integer out of range'
reject 'fn main() -> Int { return 0x8000000000000000 }' 'integer out of range'
reject 'fn main() -> Int { return -0X8000000000000001 }' 'integer out of range'
reject 'fn main() -> Int { return 0b2 }' 'invalid integer digit'
reject 'fn main() -> Int { return 0o }' 'missing integer digits'
reject 'fn main() -> Int { let a = 12 return a }' 'expected statement separator'
reject 'fn main() -> Int { if true { return 2 } else if false { return 3 } }' 'missing return'
reject 'const N = 5; fn main() -> Int { N += 2; return N }' 'cannot assign to constant'
reject 'const N = 5; fn main() -> Int { return N() }' 'unknown function'
reject 'fn main() -> Int { print("unterminated); }' 'unterminated string'

# Compile a different compiler, then observe its changed semantics on new
# input. Copying an existing executable would also pass a fixed-point check.
sed 's/emit("add")/emit("sub")/' "$source_file" >"$work/changed.in"
compile "$work/3/compiler" "$work/changed.in" "$work/changed"
: >"$work/expected"
for operand in 13 value; do
  echo "fn main() -> Int { let value = 13; return 77 + $operand; }" >"$work/add.in"
  compile "$work/3/compiler" "$work/add.in" "$work/original"
  compile "$work/changed" "$work/add.in" "$work/mutated"
  run "$work/original" 90
  run "$work/mutated" 64
done
if [[ $# -eq 2 ]]; then
  cp "$work/3/compiler" "$2"
  cmp "$work/3/compiler" "$2"
fi
echo 'native .in bootstrap: identical compilers, program parity, rejections and source change verified'
