#!/usr/bin/env bash
# Run on Linux with clang, lld, llvm-dlltool and rustup target x86_64-pc-windows-msvc.
# Pass android for x86_64-linux-android with the hosted NDK instead.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
target=x86_64-pc-windows-msvc
rev=fd10dd6184791726a89a027e87673c837191322b
export CARGO_TARGET_DIR="$root/in-cli/target"
cargo build --manifest-path "$root/in-cli/Cargo.toml" --locked --bin in -j 6
export PATH="$CARGO_TARGET_DIR/debug:$PATH"

# Rebuild Inuit even when only the compiler changed.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
curl -fsSL --retry 3 "https://codeload.github.com/softwarecorporation/inuit/tar.gz/$rev" -o inuit.tar.gz
echo 'b946e0e9cb75979c8bb29203dba894d217d466d3bf43d121347b86c5ec54830d  inuit.tar.gz' | sha256sum -c -
mkdir inuit
tar -xzf inuit.tar.gz --strip-components=1 -C inuit
cp -r "$root/scripts/windows-painter" painter
cd painter

if [[ ${1:-} == android ]]; then
    target=x86_64-linux-android
    export INUIT_INAUGURATION=required
    export CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER="${CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER:-$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin/x86_64-linux-android35-clang}"
    CARGO_TARGET_DIR="$work/target" cargo build --locked -j 6 --target "$target"
    cp "$work/target/$target/debug/paintwin" "$CARGO_TARGET_DIR/paint-android"
    exit 0
fi

# Import the no_std client's runtime symbols without a Windows SDK or CRT startup.
imports() {
    local dll=$1
    shift
    printf '%s\n' "LIBRARY $dll.dll" EXPORTS "$@" > "$dll.def"
    llvm-dlltool -m i386:x86-64 -d "$dll.def" -l "$dll.lib"
}
imports msvcrt memcpy memset memmove memcmp fmodf
imports kernel32 ExitProcess
imports ntdll __chkstk
imports vcruntime140 __CxxFrameHandler3
echo 'int _fltused;' | clang --target="$target" -x c -c - -o flt.obj
export INUIT_INAUGURATION=required CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=lld-link
CARGO_TARGET_DIR="$work/target" cargo rustc --locked -j 6 --target "$target" -- \
    -C link-args='/entry:run /subsystem:console /nodefaultlib flt.obj msvcrt.lib kernel32.lib ntdll.lib vcruntime140.lib'
cp "$work/target/$target/debug/paintwin.exe" "$CARGO_TARGET_DIR/paintwin.exe"
