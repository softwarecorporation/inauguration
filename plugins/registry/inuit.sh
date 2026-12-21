#!/usr/bin/env bash
# inauguration `in plugin run inuit` — draws `.inui` screens with Inuit
#
# For every `.inui` file under the target it writes a picture and an element
# tree beside the file, and the View IR of the file when a `crepus` program is
# available. Each file's results are written to private temporary files first
# and put in place only when all of them were made, so a run that stops leaves
# no half-made result and running it again writes the same files.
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
  while IFS= read -r -d '' file; do
    base="$(basename "$file" .inui)"
    folder="$(dirname "$file")"
    picture="$folder/$base.png"
    tree="$folder/$base.tree.json"
    staged_picture="$(mktemp "$folder/.inuit-$base-picture.XXXXXX")"
    staged_tree="$(mktemp "$folder/.inuit-$base-tree.XXXXXX")"
    staged_ir="$(mktemp "$folder/.inuit-$base-ir.XXXXXX")"
    # shellcheck disable=SC2064  # the names are fixed for this turn of the loop
    trap 'rm -f "$staged_picture" "$staged_tree" "$staged_ir"' EXIT
    if [[ -n "$CREPUS_BIN" ]]; then
      echo "[inuit] lower $file"
      if ! "$CREPUS_BIN" native ir "$file" > "$staged_ir"; then
        echo "[inuit] crepus could not lower $file" >&2
        exit 1
      fi
    else
      rm -f "$staged_ir"
      staged_ir=""
    fi
    echo "[inuit] draw $file"
    if ! "$INUIT_BIN" render "$file" --snap "$staged_picture" --tree "$staged_tree"; then
      echo "[inuit] could not draw $file" >&2
      exit 1
    fi
    [[ -n "$staged_ir" ]] && mv -f "$staged_ir" "$folder/$base.view-ir.json"
    mv -f "$staged_picture" "$picture"
    mv -f "$staged_tree" "$tree"
    trap - EXIT
  done < <(find "$TARGET" -type f -name '*.inui' -print0 | sort -z)
fi

echo "[inuit] plugin complete"
