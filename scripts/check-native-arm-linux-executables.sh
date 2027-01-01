#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

SRC="apps/native-artifact-sample/answer.in"
OUT="target/in/native-arm-linux-executables"
mkdir -p "$OUT"

env in compile --path "$SRC" --target native --target-triple aarch64-unknown-linux-gnu --linkage executable --entry answer --out "$OUT/answer-aarch64" --json > "$OUT/aarch64.json"
env in compile --path "$SRC" --target native --target-triple armv7-unknown-linux-gnueabihf --linkage executable --entry answer --out "$OUT/answer-armv7" --json > "$OUT/armv7.json"

python3 - "$OUT" <<'PY'
from pathlib import Path
import json
import sys

out = Path(sys.argv[1])

def report(name):
    return json.loads((out / name).read_text())

def require(condition, message):
    if not condition:
        raise SystemExit(message)

aarch64 = (out / "answer-aarch64").read_bytes()
armv7 = (out / "answer-armv7").read_bytes()
require(report("aarch64.json").get("reason_code") == "native-aarch64-linux-exit-subset", "aarch64 reason mismatch")
require(aarch64[:4] == b"\x7fELF", "aarch64 missing ELF magic")
require(aarch64[4] == 2, "aarch64 class mismatch")
require(int.from_bytes(aarch64[16:18], "little") == 2, "aarch64 type mismatch")
require(int.from_bytes(aarch64[18:20], "little") == 183, "aarch64 machine mismatch")
require(report("armv7.json").get("reason_code") == "native-armv7-linux-exit-subset", "armv7 reason mismatch")
require(armv7[:4] == b"\x7fELF", "armv7 missing ELF magic")
require(armv7[4] == 1, "armv7 class mismatch")
require(int.from_bytes(armv7[16:18], "little") == 2, "armv7 type mismatch")
require(int.from_bytes(armv7[18:20], "little") == 40, "armv7 machine mismatch")
PY

skipped=0
check_runtime() {
  local platform=$1 binary=$2 qemu=$3 code=0 probe=0 runner
  if command -v "$qemu" >/dev/null 2>&1; then
    runner=$qemu
    chmod +x "$OUT/$binary"
    "$qemu" "$OUT/$binary" || code=$?
  elif command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
    runner="docker $platform"
    local run=(docker run --rm --platform "$platform" -v "$ROOT/$OUT:/work:ro" alpine:3.20)
    "${run[@]}" /bin/sh -c 'exit 42' || probe=$?
    if [[ $probe -ne 42 ]]; then
      echo "$platform skipped (Docker probe status $probe)"
      skipped=1
      return 0
    fi
    chmod +x "$OUT/$binary"
    "${run[@]}" "/work/$binary" || code=$?
  else
    echo "$platform skipped ($qemu and Docker unavailable)"
    skipped=1
    return 0
  fi
  if [[ $code -ne 42 ]]; then
    echo "$runner exit mismatch: $code" >&2
    exit 1
  fi
  echo "$platform ran (exit 42)"
}

check_runtime linux/arm64 answer-aarch64 qemu-aarch64
check_runtime linux/arm/v7 answer-armv7 qemu-arm

if [[ $skipped == 0 ]]; then
  echo "native ARM Linux executable checks passed"
elif [[ ${IN_REQUIRE_ARM_LINUX_RUNTIME:-0} == 1 ]]; then
  echo "both ARM Linux runtimes are required" >&2
  exit 1
fi
