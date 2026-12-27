#!/usr/bin/env bash
# Run the same C caller against Apple Swift on macOS and Space's ELF on Linux.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
fixture="$root/fixtures/swift-interop"
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
cc -c "$fixture/caller.c" -o "$build/caller.o"
case $(uname -s)-$(uname -m) in
    Darwin-*)
        swiftc -parse-as-library "$fixture/Span.swift" "$build/caller.o" -o "$build/span" ;;
    Linux-x86_64)
        compile=("${IN_BIN:-$root/in-cli/target/release/in}" compile --path "$fixture/Span.swift"
            --entry space_span --target native --target-triple x86_64-unknown-none --linkage static-lib)
        "${compile[@]}" --out "$build/span.o" --json
        undefined=$(nm -u "$build/span.o")
        test -z "$undefined"
        python3 - "$build/span.abi.json" "$build/span.o" <<'PY'
import json, subprocess, sys
with open(sys.argv[1]) as f:
    symbols = json.load(f)["symbols"]
exports = subprocess.check_output(["nm", "-g", "--defined-only", sys.argv[2]], text=True)
assert sorted(s["name"] for s in symbols) == sorted(line.split()[-1] for line in exports.splitlines())
entry = next(s for s in symbols if s["name"] == "space_span")
assert entry["calling_convention"] == "c" and entry["signature_hash"]
PY
        "${compile[@]}" --emit sci --base 0x20000000 --out "$build/span.sci"
        # SCI v2 places the entry immediately after its 64-byte manifest.
        objcopy -O binary -j .text "$build/span.o" "$build/span.text"
        cmp -i 0:64 -n "$(stat -c%s "$build/span.text")" "$build/span.text" "$build/span.sci"
        cc -no-pie "$build/caller.o" "$build/span.o" -o "$build/span" ;;
    *) echo 'Requires macOS or x86_64 Linux' >&2; exit 1 ;;
esac
"$build/span"
