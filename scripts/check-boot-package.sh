#!/usr/bin/env bash
# Linux x86-64: execute the packed SCI jump, not a separately linked test program.
set -euo pipefail
IN=${IN_BIN:-in}
tmp=$(mktemp -d "${TMPDIR:-/tmp}/in-boot-package.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/adder/src"
truncate -s 4096 "$tmp/trampoline"
cat > "$tmp/inauguration.package" <<'EOF'
name: kernel
version: 0.1.0
dependencies:
  adder:
    kind: rust
    version: 0.1.0
    source: path:./adder
EOF
cat > "$tmp/adder/Cargo.toml" <<'EOF'
[package]
name = "adder"
version = "0.1.0"
edition = "2021"
EOF
cat > "$tmp/adder/src/lib.rs" <<'EOF'
#![no_std]
#[no_mangle]
pub extern "C" fn rust_add(x: i64, y: i64) -> i64 { x + y }
EOF
cat > "$tmp/kernel.in" <<'EOF'
extern c fn rust_add(x: Int, y: Int) -> Int;
var bias: Int = 23;
fn kernel-entry(x: Int) -> Int { return rust_add(x, bias); }
EOF
build() {
    "$IN" compile --path "$tmp/kernel.in" --entry kernel-entry --emit boot \
        --trampoline "$tmp/trampoline" --target native --target-triple x86_64-unknown-none \
        --linkage static-lib --out "$tmp/kernel.bin"
}
execute() {
    python3 - "$tmp/kernel.bin" <<'PY'
import ctypes as c, struct, sys
image = open(sys.argv[1], 'rb').read()
size, table = struct.unpack_from('<QQ', image, 4096 + 32)
assert table == 0x101100 + size
assert b'kernel-entry\0' in image[table-0x100000:]
base, length = struct.unpack_from('<QQ', image, 4096 + 64)
assert base + length == 0x100000 + len(image)
libc = c.CDLL(None)
libc.mmap.restype = c.c_void_p
# Anonymous private mapping, MAP_FIXED_NOREPLACE. Never overwrite an existing mapping.
assert libc.mmap(0x100000, len(image), 7, 0x100022, -1, 0) == 0x100000
c.memmove(0x100000, image, len(image))
entry = c.CFUNCTYPE(c.c_int64, c.c_int64)(0x101000)
assert entry(19) == 42 and entry(-9) == 14
PY
}
build
execute
cp "$tmp/kernel.bin" "$tmp/good"
cat > "$tmp/adder/src/lib.rs" <<'EOF'
#![no_std]
extern "C" { fn missing_runtime(x: i64) -> i64; }
#[no_mangle]
pub extern "C" fn rust_add(x: i64, y: i64) -> i64 { unsafe { missing_runtime(x + y) } }
EOF
if build > "$tmp/error" 2>&1; then exit 1; fi
grep missing_runtime "$tmp/error"
cmp "$tmp/good" "$tmp/kernel.bin"
