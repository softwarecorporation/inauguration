#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

case "$(uname -s)/$(uname -m)" in
  Darwin/arm64|Linux/x86_64) ;;
  *) echo "native-answer-sample: skip (requires macOS arm64 or Linux x86-64)"; exit 0 ;;
esac

work=$(mktemp -d "${TMPDIR:-/tmp}/in-native-answer.XXXXXX")
trap 'rm -rf "$work"' EXIT
OUT="$work/answer-sample"
JSON="$work/compile.json"

"${IN_BIN:-in}" compile \
  --path apps/polyglot-sample/sample.in \
  --target native \
  --entry answer \
  --out "$OUT" \
  --json >"$JSON"

python3 - "$JSON" "$OUT" <<'PY'
import json
import subprocess
import sys
from pathlib import Path

data = json.loads(Path(sys.argv[1]).read_text())
binary = Path(sys.argv[2])

def require(condition, message):
    if not condition:
        raise SystemExit(message)

require(data.get("owned") is True, "compile report owned was not true")
require(
    data.get("external_invocations") == [],
    "compile external_invocations was not empty",
)
require(data.get("success") is True, f"native compile failed: {data.get('reason_code')} {data.get('reason')}")
require(binary.exists(), f"missing native executable: {binary}")

eval_exit = data.get("eval_exit_code")
status = subprocess.run([str(binary.resolve())], check=False, timeout=10).returncode
require(eval_exit in (None, 42) and status == 42,
        f"expected exit 42 (eval_exit_code={eval_exit!r}, binary={status})")
print("native-answer-sample ok: binary exited 42")
PY
