#!/usr/bin/env bash
# The Rust CLI seeds stage 1. Subsequent frontends see only stdin and stdout.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
seed=${IN_BIN:-$root/in-cli/target/release/in}
source_file=$root/apps/in-compiler-bootstrap/native.in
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

program division 47 '' <<'IN'
fn divide(n: Int, d: Int) -> Int { return 7 + n / d; }
fn remainder(n: Int, d: Int) -> Int { return 11 + n % d; }
fn main() -> Int {
  if divide(7, 0) != 1 || remainder(7, 0) != 1 { return 3; }
  if divide(-17, 5) != 4 || remainder(-17, 5) != 9 { return 5; }
  return divide(81, 3) + remainder(17, 5);
}
IN

reject() {
  local status=0
  printf '%s\n' "$1" | env -i PATH=/no-toolchain "$work/3/compiler" >"$work/bad.s" 2>"$work/error" || status=$?
  if [[ $status -ne 2 || -s $work/bad.s ]] || ! grep -Fq "$2" "$work/error"; then
    echo "expected rejection ($2): $1" >&2
    cat "$work/error" >&2
    exit 1
  fi
}
reject 'fn main() -> Int { if true { return 1; } }' 'missing return'
reject 'fn main() -> Int { return false; }' 'type mismatch'
reject 'fn main() -> Int { return missing(1); }' 'unknown function'
reject 'fn main() -> Int { let true = false; if true { return 1; } return 2; }' 'expected identifier'
reject 'fn test(false: Bool) -> Bool { return false; } fn main() -> Int { return 0; }' 'expected identifier'
reject 'fn main() -> Int { if true { let x = 4; } return x; }' 'unknown variable'
reject 'fn main() -> Int { return 9223372036854775808; }' 'integer out of range'
reject 'fn main() -> Int { print("unterminated); }' 'unterminated string'

# Compile a different compiler, then observe its changed semantics on new
# input. Copying an existing executable would also pass a fixed-point check.
sed 's/emit("add x0, x1, x0/emit("sub x0, x1, x0/' "$source_file" >"$work/changed.in"
compile "$work/3/compiler" "$work/changed.in" "$work/changed"
echo 'fn main() -> Int { return 77 + 13; }' >"$work/add.in"
compile "$work/3/compiler" "$work/add.in" "$work/original"
compile "$work/changed" "$work/add.in" "$work/mutated"
: >"$work/expected"
run "$work/original" 90
run "$work/mutated" 64
echo 'native .in bootstrap: identical compilers, program parity, rejections and source change verified'
