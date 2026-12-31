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
  list=""
  staged_picture=""
  staged_tree=""
  staged_ir=""
  staged_source=""
  # The names of the staged files are read when the trap runs. The trap is set
  # before the first file is made, so a later one that cannot be made, or a
  # discovery that fails, leaves none behind.
  # shellcheck disable=SC2064
  trap 'rm -f -- "${list:+"$list"}" "${staged_picture:+"$staged_picture"}" "${staged_tree:+"$staged_tree"}" "${staged_ir:+"$staged_ir"}" "${staged_source:+"$staged_source"}"' EXIT
  # The list is made before any file is drawn, and a discovery that fails ends
  # the run: a failure inside a process substitution would not be reported.
  list="$(mktemp "${TMPDIR:-/tmp}/inuit-list.XXXXXX")"
  find "$TARGET" -type f -name '*.inui' -print0 | sort -z > "$list"
  while IFS= read -r -d '' file; do
    # The name is taken with parameter expansion, which keeps every byte of
    # it: a command substitution would strip a newline at the end of a name.
    base="${file##*/}"
    base="${base%.inui}"
    folder="${file%/*}"
    picture="$folder/$base.png"
    tree="$folder/$base.tree.json"
    ir="$folder/$base.view-ir.json"
    # The staged files have short names of their own: a long name of a screen
    # would not leave room for the letters `mktemp` adds.
    staged_picture="$(mktemp "$folder/.inuit-picture.XXXXXX")"
    staged_tree="$(mktemp "$folder/.inuit-tree.XXXXXX")"
    staged_ir="$(mktemp "$folder/.inuit-ir.XXXXXX")"
    # Both programs read one copy of the screen, made once, so the View IR and
    # the picture show the same version even when the file is edited meanwhile.
    # The copy stays beside the original, where Inuit looks for its pictures.
    staged_source="$(mktemp "$folder/.inuit-source.XXXXXX")"
    mv -f -- "$staged_source" "$staged_source.inui"
    staged_source="$staged_source.inui"
    cat -- "$file" > "$staged_source"
    if [[ -n "$CREPUS_BIN" ]]; then
      echo "[inuit] lower $file"
      if ! "$CREPUS_BIN" native ir "$staged_source" > "$staged_ir"; then
        echo "[inuit] crepus could not lower $file" >&2
        exit 1
      fi
    else
      rm -f -- "$staged_ir"
      staged_ir=""
    fi
    echo "[inuit] draw $file"
    if ! "$INUIT_BIN" render "$staged_source" --snap "$staged_picture" --tree "$staged_tree"; then
      echo "[inuit] could not draw $file" >&2
      exit 1
    fi
    staged=("$staged_picture" "$staged_tree")
    finals=("$picture" "$tree")
    if [[ -n "$staged_ir" ]]; then
      staged+=("$staged_ir")
      finals+=("$ir")
    fi
    # Nothing is put in place while a destination is a directory: `mv` would
    # put the staged file inside it and report success.
    for final in "${finals[@]}"; do
      if [[ -d "$final" ]]; then
        echo "[inuit] $final is a directory, so nothing was put in its place" >&2
        exit 1
      fi
    done
    for at in "${!staged[@]}"; do
      mv -f -- "${staged[$at]}" "${finals[$at]}"
    done
    rm -f -- "$staged_source"
    staged_source=""
  done < "$list"
  trap - EXIT
  rm -f -- "$list"
fi

echo "[inuit] plugin complete"
