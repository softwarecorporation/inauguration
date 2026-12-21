#!/usr/bin/env bash
# inauguration `in plugin run inuit` — draws `.inui` screens with Inuit
#
# For every `.inui` file under the target it writes a picture and an element
# tree beside the file, and the View IR of the file when a `crepus` program is
# available. Running it again writes the same files.
set -euo pipefail
TARGET="${1:-.}"
ROOT="${2:-$(pwd)}"
INUIT_BIN="${INUIT_BIN:-$(command -v inuit || true)}"
CREPUS_BIN="${CREPUS_BIN:-$(command -v crepus || true)}"

echo "[inuit] plugin target=$TARGET root=$ROOT"

if [[ -z "$INUIT_BIN" ]]; then
  echo "[inuit] the inuit program was not found; build Inuit, or name it with INUIT_BIN" >&2
  exit 1
fi

if [[ -d "$TARGET" ]]; then
  find "$TARGET" -name '*.inui' 2>/dev/null | sort | while IFS= read -r file; do
    base="$(basename "$file" .inui)"
    folder="$(dirname "$file")"
    if [[ -n "$CREPUS_BIN" ]]; then
      echo "[inuit] lower $file"
      "$CREPUS_BIN" native ir "$file" > "$folder/$base.view-ir.json.part" \
        && mv "$folder/$base.view-ir.json.part" "$folder/$base.view-ir.json"
    fi
    echo "[inuit] draw $file"
    "$INUIT_BIN" render "$file" --snap "$folder/$base.png" --tree "$folder/$base.tree.json"
  done
fi

echo "[inuit] plugin complete"
