#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

case "$(uname -s)/$(uname -m)" in
  Darwin/arm64|Linux/x86_64) ;;
  *) echo "native-answer-polyglot-subset: skip (requires macOS arm64 or Linux x86-64)"; exit 0 ;;
esac

if [[ -n "${IN_BIN:-}" ]]; then
  IN_CMD=("$IN_BIN")
elif [[ -x "$ROOT/in-cli/target/debug/in" ]]; then
  IN_CMD=("$ROOT/in-cli/target/debug/in")
else
  IN_CMD=(in)
fi

OUT_DIR=$(mktemp -d "${TMPDIR:-/tmp}/in-native-answer-polyglot.XXXXXX")
trap 'rm -rf "$OUT_DIR"' EXIT

check_answer() {
  local path="$1"
  local out="$OUT_DIR/$(basename "$path").out"
  local json="$out.json" status=0
  "${IN_CMD[@]}" compile \
    --path "$path" \
    --target native \
    --entry answer \
    --out "$out" \
    --json >"$json" || status=$?
  python3 - "$json" "$path" "$out" "$status" "${2:-required}" <<'PY'
import json
import sys
import subprocess
from pathlib import Path

data = json.loads(Path(sys.argv[1]).read_text())
path = sys.argv[2]
binary = Path(sys.argv[3]).resolve()
status = int(sys.argv[4])

def require(condition, message):
    if not condition:
        raise SystemExit(f"{path}: {message}")

require(data.get("owned") is True, "compile report owned was not true")
require(data.get("external_invocations") == [], "external_invocations was not empty")
expected = sys.argv[5]
if status == 1 and expected != "required" and data.get("success") is False:
    reason = data.get("reason_code")
    require(reason == expected, f"expected {expected}, got {reason}: {data.get('reason')}")
    if reason == "native-lowering-failed":
        require("missing entry function `answer`" in (data.get("reason") or ""),
                f"unexpected lowering failure: {data.get('reason')}")
    require(not binary.exists(), "refused compile left an executable")
    print(f"native answer refused: {path} ({reason})")
    sys.exit(0)
require(status == 0 and data.get("success") is True,
        f"compile failed (exit {status}): {data.get('reason_code')} {data.get('reason')}")
require(data.get("eval_exit_code") in (None, 42), "incorrect known exit code")
result = subprocess.run([str(binary)], capture_output=True, timeout=10)
require(result.returncode == 42, f"expected runtime exit 42, got {result.returncode}")
if Path(path).name == "compile-effects.in":
    require(result.stdout == b"runtime-only", f"missing runtime effect: {result.stdout!r}")
print(f"native answer ok: {path}")
PY
}

check_answer apps/polyglot-sample/sample.in
check_answer apps/polyglot-sample/sample.icore
check_answer apps/polyglot-sample/sample.rs
check_answer apps/polyglot-sample/sample.c
check_answer apps/polyglot-sample/sample.cpp
check_answer apps/polyglot-sample/Sample.java
check_answer apps/polyglot-sample/sample.js
check_answer apps/polyglot-sample/sample.rb
check_answer apps/polyglot-sample/sample.ts
check_answer apps/polyglot-sample/sample.go
check_answer apps/polyglot-sample/sample.nim
# The default and extended builds both include these parsers.
check_answer apps/polyglot-sample/Sample.kt
check_answer apps/polyglot-sample/Program.cs
check_answer apps/polyglot-sample/sample.v
# Only the known diagnostic for each incomplete front is acceptable.
check_answer apps/polyglot-sample/sample.odin verify-return-type-mismatch
check_answer apps/polyglot-sample/sample.ha verify-return-type-mismatch
check_answer apps/polyglot-sample/sample.d native-lowering-failed
check_answer apps/polyglot-sample/sample.cr verify-missing-return
check_answer apps/polyglot-sample/sample.clj native-lowering-failed
check_answer apps/polyglot-sample/sample.hc
check_answer apps/polyglot-sample/sample.swift
check_answer apps/polyglot-sample/sample.zig

# Compilation must preserve JSON and defer observable effects until execution.
effect_source="$OUT_DIR/compile-effects.in"
printf '%s\n' 'fn answer() -> Int { print("runtime-only"); return 42; }' 'fn main() -> Void { return; }' > "$effect_source"
check_answer "$effect_source"
