#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
bin="${IN_BIN:-in}"

# v1 declares symbols without providing an executable entry point.
declarations=apps/icore-sample/min-v1.icore
"$bin" graph --path "$declarations" --json | python3 -c '
import json, sys
graph = json.load(sys.stdin)
symbols = {(s["kind"], s["name"]) for s in graph["symbols"]}
if graph["parser_decision"]["parser_id"] != "icore" or symbols != {("struct", "Unit"), ("function", "main")}:
    sys.exit(f"Unexpected icore v1 graph: {graph}")
'
if output=$("$bin" build --path "$declarations" --module-id App --parser auto 2>&1) ||
   [[ "$output" != *'missing entry function `main`'* ]]; then
  echo "Expected the JIT to reject the declaration-only main: $output" >&2
  exit 1
fi

# v2 includes executable bodies, including an assignment from a helper call.
"$bin" build --path apps/icore-sample/min.icore --module-id App --parser auto
