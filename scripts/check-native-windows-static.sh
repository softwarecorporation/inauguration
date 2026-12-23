#!/usr/bin/env bash
# Cross-link the original archives, then exercise the same machine code on
# x86-64 Linux. Only the relocation-free member can be rewrapped as ELF.
set -euo pipefail
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
cd "$out"
compile() {
  env in compile --path "$1.${2:-in}" --target native --target-triple x86_64-pc-windows-msvc \
    --linkage static-lib --profile lean --out "$1.lib" --json > "$1.json"
  if [[ ! -s $1.lib ]]; then cat "$1.json" >&2; return 1; fi
}
cat > scalar.in <<'EOF'
fn answer() -> Int { return 42; }
fn main() -> void { return; }
fn probe(value: f32) -> f32 { return value; }
fn twice(value: Int) -> Int { return value * 2; }
fn ten-words(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int, left: Int, right: Int) -> Int {
  left[0] = a + twice(b) + 3*c + 4*d;
  right[0] = 5*e + 6*f + 7*g + 8*h;
  return left[0] + right[0];
}
fn eight-bits(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int, out: Int) -> Int {
  out[0] = (f32_from_bits(a) + f32_from_bits(e)).to_bits();
  out[1] = (f32_from_bits(d) - f32_from_bits(h)).to_bits();
  return 1;
}
fn mixed(a: Int, b: f32, c: Float, d: f32, e: f32) -> Float {
  if a == 9 { return c + b + d + e; }
  return 0.0;
}
struct Pair { f32 x; f32 y }
struct Quad { f32 x; f32 y; f32 w; f32 h }
fn records(q: Quad, p: Pair, use: Bool) -> f32 {
  if use { return q.w + q.h + p.y; }
  return q.x;
}
fn callback(target: Int, a: Int, b: Int) -> Int { return invoke-native2(target, a, b); }
EOF
cat > imported.in <<'EOF'
extern c fn host_function(a: Int, b: Int, c: Int, d: Int) -> Int;
fn outbound(a: Int) -> Int { return 3 + host_function(a, 7, 8, 9); }
EOF
compile scalar
compile imported
# Rust skips float width recording. A double adapter would read 1.5f as zero.
echo 'pub fn answer(x: f32) -> i64 { x as i64 }' > input.rs
echo 'pub fn answer() -> f32 { 1.5f32 }' > result.rs
echo 'extern "C" { fn answer(x: f32) -> i64; }
pub fn call() -> i64 { unsafe { answer(1.5f32) } }' > foreign.rs
for fixture in input result foreign; do
  if compile "$fixture" rs 2>/dev/null; then exit 1; fi
  grep -q 'missing Microsoft x64 float width for `answer`' "$fixture.json"
done
echo 'fn bad() -> void { return; }' > bad.in
if compile bad 2>/dev/null; then exit 1; fi
grep -q 'unsupported Microsoft x64 signature for `bad`' bad.json
echo 'extern c fn main() -> void; fn answer() -> Int { return 42; }' > bad.in
if compile bad 2>/dev/null; then exit 1; fi
grep -q 'unsupported Microsoft x64 signature for `main`' bad.json
echo 'fn bad(a: String) -> String { return a; }' > bad.in
if compile bad 2>/dev/null; then exit 1; fi
grep -q 'unsupported Microsoft x64 signature' bad.json
echo 'extern c fn foreign(a: f32) -> Int;
fn bad(a: f32) -> Int { return foreign(a); }' > bad.in
if compile bad 2>/dev/null; then exit 1; fi
grep -q 'unsupported Microsoft x64 signature' bad.json
cat > caller.c <<'EOF'
typedef long long I;
typedef struct { float x,y; } Pair;
typedef struct { float x,y,w,h; } Quad;
#define MS __attribute__((ms_abi))
MS I answer(void);
MS float probe(float);
MS I ten(I,I,I,I,I,I,I,I,I*,I*) __asm__("ten-words");
MS I eight(unsigned,unsigned,unsigned,unsigned,unsigned,unsigned,unsigned,unsigned,I*) __asm__("eight-bits");
MS double mixed(I,float,double,float,float);
MS float records(Quad,Pair,_Bool);
MS I callback(I,I,I);
MS I subtract(I a,I b) { return a-b; }
#ifdef _WIN32
int _fltused;
MS I outbound(I);
MS I host_function(I a,I b,I c,I d) { return a + 2*b + 3*c + 4*d; }
#endif
int main(void) {
  if (answer()!=42) return 8;
  unsigned bits[] = {0x80000000,1,0x7f800000,0x7f812345,0xffc54321,0x3fc00000};
  for (unsigned i=0;i<sizeof(bits)/sizeof(*bits);++i) {
    union { unsigned u; float f; } value = {.u=bits[i]};
    value.f=probe(value.f);
    if (value.u!=bits[i]) return 1;
  }
  I left=0,right=0,out[2];
  out[0]=-1; out[1]=-2;
  if (ten(1,2,3,4,5,6,7,8,&left,&right)!=204 || left!=30 || right!=174) return 2;
  if (eight(0x3f800000,0,0,0x40000000,0x40400000,0,0,0x3f000000,out)!=1
      || out[0]!=0x40800000 || out[1]!=0x3fc00000) return 7;
  if (mixed(9,1.5,0.125,2.25,4.0)!=7.875) return 3;
  if (records((Quad){1,2,3,4},(Pair){5,6},1)!=13) return 4;
  if (callback((I)subtract,99,23)!=76) return 5;
#ifdef _WIN32
  if (outbound(10)!=87) return 6;
#endif
  return 0;
}
EOF
clang --target=x86_64-pc-windows-msvc -ffreestanding -c caller.c -o caller.obj
lld-link /entry:main /subsystem:console /nodefaultlib caller.obj scalar.lib imported.lib /out:caller.exe
echo 'Windows COFF cross-link passed'
if command -v wine64 >/dev/null; then wine64 caller.exe; echo 'Wine execution passed'; fi
if [[ $(uname -sm) == 'Linux x86_64' ]]; then
  ar x scalar.lib
  objcopy -O elf64-x86-64 module.obj scalar.o
  clang -O2 caller.c scalar.o -Wl,-z,noexecstack -o caller
  ./caller
  echo 'Linux ms_abi execution passed'
fi
