#!/usr/bin/env bash
# Linux x86-64: execute the packed SCI jump, not a separately linked test program.
set -euo pipefail
IN=${IN_BIN:-in}
tmp=$(mktemp -d "${TMPDIR:-/tmp}/in-boot-package.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/adder/src"
nasm -f bin "$(dirname "$0")/../fixtures/freestanding-object-data/x86_64-startup.asm" -o "$tmp/trampoline"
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
#[no_mangle]
pub extern "C" fn shared(x: i64) -> i64 { x + 11 }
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
    python3 - "$tmp/kernel.bin" "$@" <<'PY'
import struct, subprocess, sys
if len(sys.argv) == 2:
    image = open(sys.argv[1], 'rb').read()
    size, table = struct.unpack_from('<QQ', image, 4096 + 32)
    assert table == 0x101100 + size
    assert b'kernel-entry\0' in image[table-0x100000:]
    base, length = struct.unpack_from('<QQ', image, 4096 + 64)
    assert base + length == 0x100000 + len(image)
else:
    image = open(sys.argv[2], 'rb').read()
    magic, _, entry, size, ne, exports, ni, imports = struct.unpack_from('<8Q', image)
    assert magic == 0x5343490000000002 and entry == 0x101000 and size == len(image)
    def records(offset, count):
        for i in range(count):
            name, site = struct.unpack_from('<QQ', image, offset + 16*i)
            yield image[name:image.index(b'\0', name)], site
    assert dict(records(exports, ne))[b'kernel-entry'] == 0
    assert ni == 1
    (name, site), = records(imports, ni)
    assert name == b'host_hook' and image[64+site:69+site] == b'\xe8\0\0\0\0'
    # The trampoline already calls 0x101000. Put the SCI text there without its header.
    open(sys.argv[1], 'wb').write(open(sys.argv[3], 'rb').read() + image[64:])
guest = subprocess.run(['qemu-system-x86_64', '-kernel', sys.argv[1], '-m', '32M',
    '-display', 'none', '-serial', 'stdio', '-monitor', 'none', '-no-reboot',
    '-device', 'isa-debug-exit,iobase=0xf4,iosize=0x04'], capture_output=True, timeout=10)
assert guest.returncode == 1 and b'PASS object data' in guest.stdout, guest
print('QEMU: kernel-entry(-9) = 14, kernel-entry(19) = 42')
PY
}
build
execute
cat > "$tmp/library.inx" <<'EOF'
extern c fn rust_add(x: Int, y: Int) -> Int;
extern c fn host_hook(x: Int) -> Int;
rust { fn add(x: i64, y: i64) -> i64 { rust_add(x, y) } }
var bias: Int = 23;
fn kernel-entry(x: Int) -> Int { return add(x, bias); }
fn hook(x: Int) -> Int { return host_hook(x); }
EOF
"$IN" compile --path "$tmp/library.inx" --entry kernel-entry --emit sci \
    --base 0x100fc0 --target native --target-triple x86_64-unknown-none --out "$tmp/library.sci"
execute "$tmp/library.sci" "$tmp/trampoline"
check_sci_binding() {
    local case_name=$1 symbol=$2 expected=$3
    cat > "$tmp/$case_name.inx" <<EOF
extern c fn $symbol(x: Int) -> Int;
rust { fn call(x: i64) -> i64 { $symbol(x) } }
fn kernel-entry(x: Int) -> Int { return call(x); }
EOF
    rm -f "$tmp/.build/sci/kernel.o" "$tmp/.build/sci/kernel.elf"
    if "$IN" compile --path "$tmp/$case_name.inx" --entry kernel-entry --emit sci \
        --base 0x100fc0 --target native --target-triple x86_64-unknown-none \
        --out "$tmp/$case_name.sci" > "$tmp/$case_name.log" 2>&1; then
        test "$expected" = success && test -s "$tmp/$case_name.sci" || {
            echo "$case_name: unexpectedly linked" >&2; return 1;
        }
    else
        cat "$tmp/$case_name.log" >&2
        test "$expected" != success && grep -Fq "$expected" "$tmp/$case_name.log" &&
            test ! -e "$tmp/$case_name.sci" && test ! -e "$tmp/.build/sci/kernel.o" &&
            test ! -e "$tmp/.build/sci/kernel.elf" || return 1
    fi
    echo "$case_name: passed"
}
check_sci_binding sci_one_argument shared success
failed=0
check_sci_binding sci_arity_mismatch rust_add 'does not match its binding' || failed=1
mkdir -p "$tmp/second/src"
sed 's/adder/second/g' "$tmp/adder/Cargo.toml" > "$tmp/second/Cargo.toml"
cat > "$tmp/second/src/lib.rs" <<'EOF'
#![no_std]
#[no_mangle]
pub extern "C" fn shared(x: i64) -> i64 { x + 42 }
EOF
cp "$tmp/inauguration.package" "$tmp/one-provider"
cat >> "$tmp/inauguration.package" <<'EOF'
  second:
    kind: rust
    version: 0.1.0
    source: path:./second
EOF
check_sci_binding sci_ambiguous_provider shared 'defines `shared` twice' || failed=1
mv "$tmp/one-provider" "$tmp/inauguration.package"
test "$failed" = 0

# A raw name that two crates define, and that no dependency states at its
# root, is refused: the linker would choose between the two.
cat > "$tmp/adder/src/lib.rs" <<'EOF'
#![no_std]
mod hidden {
    #[no_mangle]
    pub extern "C" fn shared(x: i64) -> i64 { x + 11 }
}
EOF
cat > "$tmp/second/src/lib.rs" <<'EOF'
#![no_std]
mod hidden {
    #[no_mangle]
    pub extern "C" fn shared(x: i64) -> i64 { x + 42 }
}
EOF
cp "$tmp/inauguration.package" "$tmp/one-provider"
cat >> "$tmp/inauguration.package" <<'EOF'
  second:
    kind: rust
    version: 0.1.0
    source: path:./second
EOF
check_sci_binding sci_module_symbol_twice shared 'a binding cannot choose between them' || failed=1
# The message names both packages, as Cargo identifies them.
if ! grep -q '/adder#' "$tmp/sci_module_symbol_twice.log" || ! grep -q '/second#' "$tmp/sci_module_symbol_twice.log"; then
  echo "sci_module_symbol_twice: the message names not both packages" >&2
  failed=1
fi
mv "$tmp/one-provider" "$tmp/inauguration.package"
test "$failed" = 0

# A raw name that the archive defines twice is refused, although one of its
# definitions belongs to a package of the build. The crate defines the name of
# a wrapper of the package inside a module, and the wrapper is the other
# definition. No dependency states the name at its root.
cp "$tmp/inauguration.package" "$tmp/one-provider"
cat >> "$tmp/inauguration.package" <<'EOF'
    build:
      bytes-u32: answer
EOF
cat > "$tmp/adder/src/lib.rs" <<'EOF'
#![no_std]
mod hidden {
    #[no_mangle]
    pub extern "C" fn in_bytes_adder_answer(word: i64, count: i64) -> i64 { word + count }
}
pub fn answer(bytes: &[u8]) -> u32 { if bytes == [0xF7] { 14 } else { 42 } }
EOF
cat > "$tmp/twice.in" <<'EOF'
extern c fn in_bytes_adder_answer(word: Int, count: Int) -> Int;
fn kernel-entry(x: Int) -> Int { return in_bytes_adder_answer(x, 1); }
EOF
rm -f "$tmp/.build/sci/kernel.o" "$tmp/.build/sci/kernel.elf"
if "$IN" compile --path "$tmp/twice.in" --entry kernel-entry --emit sci \
    --base 0x100fc0 --target native --target-triple x86_64-unknown-none \
    --out "$tmp/twice.sci" > "$tmp/twice.log" 2>&1; then
  echo "sci_wrapper_twice: unexpectedly linked" >&2
  failed=1
else
  # shellcheck disable=SC2016
  grep -Fq 'in_bytes_adder_answer` is defined 2 times in the archive' "$tmp/twice.log" || {
    echo 'sci_wrapper_twice: refused for another reason' >&2
    failed=1
  }
fi
test "$failed" = 0 && echo 'sci_wrapper_twice: passed'
mv "$tmp/one-provider" "$tmp/inauguration.package"
test "$failed" = 0

# A call reaches the export that rustc checked. A module of the crate owns
# the raw symbol `shared`; the root of the crate re-exports another function
# of that name, and the program must reach that one.
cat > "$tmp/adder/src/lib.rs" <<'EOF'
#![no_std]
#[no_mangle]
pub extern "C" fn rust_add(x: i64, y: i64) -> i64 { x + y }
mod hidden {
    #[no_mangle]
    pub extern "C" fn shared(x: i64) -> i64 { x + 24 }
}
pub use checked::shared;
mod checked {
    pub extern "C" fn shared(x: i64) -> i64 { x + 23 }
}
EOF
cat > "$tmp/checked.inx" <<'EOF'
extern c fn shared(x: Int) -> Int;
fn kernel-entry(x: Int) -> Int { return shared(x); }
EOF
rm -f "$tmp/.build/sci/kernel.o" "$tmp/.build/sci/kernel.elf"
"$IN" compile --path "$tmp/checked.inx" --entry kernel-entry --emit sci \
    --base 0x100fc0 --target native --target-triple x86_64-unknown-none --out "$tmp/checked.sci"
python3 - "$tmp/checked.sci" "$tmp/trampoline" <<'PY'
import struct, subprocess, sys
image = open(sys.argv[1], 'rb').read()
magic, _, entry, size, ne, exports, ni, imports = struct.unpack_from('<8Q', image)
assert magic == 0x5343490000000002 and entry == 0x101000 and size == len(image)
# The bridge to the checked export is linked into the image, so nothing is
# left for the loader to import.
assert ni == 0, imports
open(sys.argv[1] + '.elf', 'wb').write(open(sys.argv[2], 'rb').read() + image[64:])
guest = subprocess.run(['qemu-system-x86_64', '-kernel', sys.argv[1] + '.elf', '-m', '32M',
    '-display', 'none', '-serial', 'stdio', '-monitor', 'none', '-no-reboot',
    '-device', 'isa-debug-exit,iobase=0xf4,iosize=0x04'], capture_output=True, timeout=10)
assert guest.returncode == 1 and b'PASS object data' in guest.stdout, guest
print('QEMU: a call reaches the export rustc checked, not the raw symbol')
PY

# A warm SCI build reads the archive after its last Cargo run. A manifest
# that gains a packed wrapper links that wrapper instead of leaving it to
# the loader as an import. The wrapper option must be gone again before a
# later step replaces the crate with one that has no such function.
cp "$tmp/inauguration.package" "$tmp/one-provider"
cat > "$tmp/adder/src/lib.rs" <<'EOF'
#![no_std]
#[no_mangle]
pub extern "C" fn rust_add(x: i64, y: i64) -> i64 { x + y }
pub fn answer(bytes: &[u8]) -> u32 { if bytes == [0xF7] { 14 } else { 42 } }
EOF
cat >> "$tmp/inauguration.package" <<'EOF'
    build:
      bytes-u32: answer
EOF
cat > "$tmp/packed.inx" <<'EOF'
extern c fn in_bytes_adder_answer(word: Int, count: Int) -> Int;
fn kernel-entry(x: Int) -> Int { return in_bytes_adder_answer(x, 1); }
EOF
"$IN" compile --path "$tmp/packed.inx" --entry kernel-entry --emit sci \
    --base 0x100fc0 --target native --target-triple x86_64-unknown-none --out "$tmp/packed.sci"
python3 - "$tmp/packed.sci" "$tmp/trampoline" <<'PY'
import struct, subprocess, sys
image = open(sys.argv[1], 'rb').read()
magic, _, entry, size, ne, exports, ni, imports = struct.unpack_from('<8Q', image)
assert magic == 0x5343490000000002 and entry == 0x101000 and size == len(image)
# The wrapper is linked into the image, not left for the loader to import.
assert ni == 0, imports
open(sys.argv[1] + '.elf', 'wb').write(open(sys.argv[2], 'rb').read() + image[64:])
guest = subprocess.run(['qemu-system-x86_64', '-kernel', sys.argv[1] + '.elf', '-m', '32M',
    '-display', 'none', '-serial', 'stdio', '-monitor', 'none', '-no-reboot',
    '-device', 'isa-debug-exit,iobase=0xf4,iosize=0x04'], capture_output=True, timeout=10)
assert guest.returncode == 1 and b'PASS object data' in guest.stdout, guest
print('QEMU: a packed wrapper added to a warm build is linked')
PY
mv "$tmp/one-provider" "$tmp/inauguration.package"
cat >> "$tmp/inauguration.package" <<'EOF'
  adjust:
    kind: cpp
    version: 0.1.0
    source: path:./adjust.cpp
EOF
cat > "$tmp/adjust.cpp" <<'EOF'
// Force writable data above the usual 2 MiB address and read across sections.
static const unsigned char offsets[1 << 20] = { 1, 2 };
static volatile long bias = 7;
static volatile long scratch;
extern "C" long adjust(long x) {
    scratch = x + bias + offsets[x & 0xfffff];
    return scratch;
}
EOF
cat > "$tmp/kernel.in" <<'EOF'
extern c fn rust_add(x: Int, y: Int) -> Int;
extern c fn adjust(x: Int) -> Int;
fn kernel-entry(x: Int) -> Int { return rust_add(adjust(x), 16); }
EOF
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

# An archive alone needs neither Cargo nor the stale Rust build products.
g++ -ffreestanding -mno-red-zone -c "$tmp/adjust.cpp" -o "$tmp/adjust.o"
ar rcs "$tmp/adjust.a" "$tmp/adjust.o"
sed -i '/^  adder:/,/^    source: path:.*adder/d;s/adjust.cpp/adjust.a/' "$tmp/inauguration.package"
cat > "$tmp/kernel.in" <<'EOF'
extern c fn adjust(x: Int) -> Int;
fn kernel-entry(x: Int) -> Int { return adjust(x) + 16; }
EOF
build
execute
sed -i 's/adjust.a/adjust.cpp/' "$tmp/inauguration.package"
echo 'extern "C" long adjust(long x) { return reinterpret_cast<long>(new long(x)); }' > "$tmp/adjust.cpp"
if build > "$tmp/error" 2>&1; then exit 1; fi
grep 'operator new' "$tmp/error"

# The Rust code of a crate calls a function that no library of the build
# defines. A shared library image imports it through a stub that calls the
# provider: the Rust code reaches the stub, and a loader binds its call.
# The item of the crate has a name of its own and a link name, since a
# declaration of the program may not name a private item of a dependency.
cat > "$tmp/inauguration.package" <<'EOF'
name: kernel
version: 0.1.0
dependencies:
  adder:
    kind: rust
    version: 0.1.0
    source: path:./adder
EOF
cat > "$tmp/adder/src/lib.rs" <<'EOF'
#![no_std]
extern "C" {
    #[link_name = "host_hook"]
    fn loader_hook(x: i64) -> i64;
}
#[no_mangle]
pub extern "C" fn report(x: i64) -> i64 {
    unsafe { loader_hook(x) }
}
EOF
cat > "$tmp/guest.in" <<'EOF'
extern c fn host_hook(x: Int) -> Int;
extern c fn report(x: Int) -> Int;
fn kernel-entry(x: Int) -> Int { return report(x); }
EOF
rm -f "$tmp/.build/sci/kernel.o" "$tmp/.build/sci/kernel.elf"
"$IN" compile --path "$tmp/guest.in" --entry kernel-entry --emit sci \
    --base 0x100fc0 --target native --target-triple x86_64-unknown-none --out "$tmp/guest.sci"
python3 - "$tmp/guest.sci" "$tmp/trampoline" <<'PY'
import struct, subprocess, sys
image = bytearray(open(sys.argv[1], 'rb').read())
magic, _, entry, size, ne, exports, ni, imports = struct.unpack_from('<8Q', image)
assert magic == 0x5343490000000002 and entry == 0x101000 and size == len(image)
def records(offset, count):
    for i in range(count):
        name, site = struct.unpack_from('<QQ', image, offset + 16*i)
        yield image[name:image.index(b'\0', name)], site
assert sorted(records(exports, ne)) == [(b'kernel-entry', 0)], ne
(name, site), = records(imports, ni)
assert name == b'host_hook', (name, ni)
# The stub pushes the register of the frame, sets its frame, calls the provider and returns. The loader writes the displacement of the call.
assert image[60+site:71+site] == b'\x55\x48\x89\xe5\xe8\0\0\0\0\x5d\xc3', site
# Play the loader: a provider that answers its argument and 23 follows the
# image, which starts at the base of the library.
provider = entry - 64 + len(image)
image += b'\x48\x89\xf8\x48\x83\xc0\x17\xc3'
struct.pack_into('<i', image, 65+site, provider - (0x101000 + site) - 5)
open(sys.argv[1] + '.elf', 'wb').write(open(sys.argv[2], 'rb').read() + image[64:])
guest = subprocess.run(['qemu-system-x86_64', '-kernel', sys.argv[1] + '.elf', '-m', '32M',
    '-display', 'none', '-serial', 'stdio', '-monitor', 'none', '-no-reboot',
    '-device', 'isa-debug-exit,iobase=0xf4,iosize=0x04'], capture_output=True, timeout=10)
assert guest.returncode == 1 and b'PASS object data' in guest.stdout, guest
print('QEMU: the Rust code of a crate reaches an import through its stub')
PY

# The same call in a boot image, which has no loader, is still refused.
cat > "$tmp/kernel.in" <<'EOF'
extern c fn report(x: Int) -> Int;
fn kernel-entry(x: Int) -> Int { return report(x); }
EOF
if build > "$tmp/error" 2>&1; then echo "boot_guest_import: unexpectedly linked" >&2; exit 1; fi
grep -F 'host_hook' "$tmp/error"

# Hooks with seven to ten integer arguments place their last arguments on the
# stack, at eight bytes above the return address of the provider. The stubs of
# their imports must move those arguments to that place, and every other
# argument must arrive. Each provider weighs its arguments differently, so a
# misplaced argument shows. Another provider checks the alignment of the stack
# and returns the register of the frame, which the stub must keep.
cat > "$tmp/adder/src/lib.rs" <<'RUST'
#![no_std]
extern "C" {
    #[link_name = "wide-hook-7"]
    fn hook7(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64) -> i64;
    #[link_name = "wide-hook-8"]
    fn hook8(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64, h: i64) -> i64;
    #[link_name = "wide-hook-9"]
    fn hook9(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64, h: i64, i: i64) -> i64;
    #[link_name = "wide-hook-10"]
    fn hook10(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64, h: i64, i: i64, j: i64) -> i64;
    #[link_name = "frame-hook"]
    fn frame_hook(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64) -> i64;
}
#[no_mangle]
pub extern "C" fn report(x: i64) -> i64 {
    unsafe {
        let seven = hook7(1, 2, 3, 4, 5, 6, 7);
        let eight = hook8(10, 20, 30, 40, 50, 60, 70, 80);
        let nine = hook9(2, 4, 6, 8, 10, 12, 14, 16, 18);
        let ten = hook10(1, 2, 3, 5, 8, 13, 21, 34, 55, 89);
        // The frame register lies in the stack of the startup when the
        // stack is aligned where the provider was entered.
        let frame = frame_hook(0, 0, 0, 0, 0, 0, x);
        if frame > 0x80000 && frame < 0x100000 {
            seven + eight + nine + ten - 4683 + x
        } else {
            0
        }
    }
}
RUST
cat > "$tmp/wide.in" <<'IN'
extern c fn wide-hook-7(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int) -> Int;
extern c fn wide-hook-8(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int) -> Int;
extern c fn wide-hook-9(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int, i: Int) -> Int;
extern c fn wide-hook-10(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int, i: Int, j: Int) -> Int;
extern c fn frame-hook(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int) -> Int;
extern c fn report(x: Int) -> Int;
fn kernel-entry(x: Int) -> Int { return report(x); }
IN
# Each hook answers the sum of its arguments, each weighed by its position,
# from 1 for the first to n for the last. The four sums are 140, 2040, 570 and
# 1956. The frame hook answers the register of the frame when the stack is
# aligned as a call leaves it, and -1 otherwise.
cat > "$tmp/provider7.asm" <<'ASM'
bits 64
mov rax, rdi
lea rax, [rax + rsi*2]
imul r10, rdx, 3
add rax, r10
lea rax, [rax + rcx*4]
imul r10, r8, 5
add rax, r10
imul r10, r9, 6
add rax, r10
mov r11, [rsp+8]
imul r11, r11, 7
add rax, r11
ret
ASM
cat > "$tmp/provider8.asm" <<'ASM'
bits 64
mov rax, rdi
lea rax, [rax + rsi*2]
imul r10, rdx, 3
add rax, r10
lea rax, [rax + rcx*4]
imul r10, r8, 5
add rax, r10
imul r10, r9, 6
add rax, r10
mov r11, [rsp+8]
imul r11, r11, 7
add rax, r11
mov r11, [rsp+16]
imul r11, r11, 8
add rax, r11
ret
ASM
cat > "$tmp/provider9.asm" <<'ASM'
bits 64
mov rax, rdi
lea rax, [rax + rsi*2]
imul r10, rdx, 3
add rax, r10
lea rax, [rax + rcx*4]
imul r10, r8, 5
add rax, r10
imul r10, r9, 6
add rax, r10
mov r11, [rsp+8]
imul r11, r11, 7
add rax, r11
mov r11, [rsp+16]
imul r11, r11, 8
add rax, r11
mov r11, [rsp+24]
imul r11, r11, 9
add rax, r11
ret
ASM
cat > "$tmp/provider10.asm" <<'ASM'
bits 64
mov rax, rdi
lea rax, [rax + rsi*2]
imul r10, rdx, 3
add rax, r10
lea rax, [rax + rcx*4]
imul r10, r8, 5
add rax, r10
imul r10, r9, 6
add rax, r10
mov r11, [rsp+8]
imul r11, r11, 7
add rax, r11
mov r11, [rsp+16]
imul r11, r11, 8
add rax, r11
mov r11, [rsp+24]
imul r11, r11, 9
add rax, r11
mov r11, [rsp+32]
imul r11, r11, 10
add rax, r11
ret
ASM
cat > "$tmp/providerframe.asm" <<'ASM'
bits 64
mov rax, rsp
and rax, 15
cmp rax, 8
jne misaligned
mov rax, rbp
ret
misaligned:
mov rax, -1
ret
ASM
for provider in 7 8 9 10 frame; do
    nasm -f bin "$tmp/provider$provider.asm" -o "$tmp/provider$provider.bin"
done
rm -f "$tmp/.build/sci/kernel.o" "$tmp/.build/sci/kernel.elf"
"$IN" compile --path "$tmp/wide.in" --entry kernel-entry --emit sci \
    --base 0x100fc0 --target native --target-triple x86_64-unknown-none --out "$tmp/wide.sci"
python3 - "$tmp/wide.sci" "$tmp/trampoline" "$tmp" <<'PYTHON'
import struct, subprocess, sys
image = bytearray(open(sys.argv[1], 'rb').read())
magic, _, entry, size, ne, exports, ni, imports = struct.unpack_from('<8Q', image)
assert magic == 0x5343490000000002 and entry == 0x101000 and size == len(image)
def records(offset, count):
    for i in range(count):
        name, site = struct.unpack_from('<QQ', image, offset + 16*i)
        yield bytes(image[name:image.index(b'\0', name)]), site
assert sorted(records(exports, ne)) == [(b'kernel-entry', 0)], ne
sites = dict(records(imports, ni))
hooks = [b'wide-hook-7', b'wide-hook-8', b'wide-hook-9', b'wide-hook-10', b'frame-hook']
# Each hook has one record of its own. A name that the image listed twice
# would hide in the dictionary.
assert ni == len(hooks), ni
assert sorted(sites) == sorted(hooks), sites
# Play the loader: each provider follows the image, which starts at its base.
at = entry - 64 + len(image)
for name, path in zip(hooks, ['provider7.bin', 'provider8.bin', 'provider9.bin', 'provider10.bin', 'providerframe.bin']):
    site = sites[name]
    assert image[64+site] == 0xe8, (name, site)
    code = open(sys.argv[3] + '/' + path, 'rb').read()
    struct.pack_into('<i', image, 65+site, at - (entry + site) - 5)
    at += len(code)
    image += code
open(sys.argv[1] + '.elf', 'wb').write(open(sys.argv[2], 'rb').read() + image[64:])
guest = subprocess.run(['qemu-system-x86_64', '-kernel', sys.argv[1] + '.elf', '-m', '32M',
    '-display', 'none', '-serial', 'stdio', '-monitor', 'none', '-no-reboot',
    '-device', 'isa-debug-exit,iobase=0xf4,iosize=0x04'], capture_output=True, timeout=10)
assert guest.returncode == 1 and b'PASS object data' in guest.stdout, guest
print('QEMU: the stubs of imports with seven to ten arguments forward every argument and keep the frame')
PYTHON
