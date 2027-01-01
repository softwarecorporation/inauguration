#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR="$PWD/in-cli/target"
cli=(--manifest-path in-cli/Cargo.toml --locked)
fixture=in-cli/tests/fixtures/inuit/scene.v7.json
unset INUIT_LIB_DIR INUIT_INAUGURATION
cargo build "${cli[@]}" --features extended --bin in
# Keep the bootstrap compiler separate from the binary the hosted build writes.
mkdir -p "$CARGO_TARGET_DIR/bootstrap"
cp "$CARGO_TARGET_DIR/debug/in" "$CARGO_TARGET_DIR/bootstrap/in"
export PATH="$CARGO_TARGET_DIR/bootstrap:$PATH"

refuse() {
  local reason=$1 output
  shift
  if output=$("$@" 2>&1) || ! grep -Fq "$reason" <<<"$output"; then
    echo "expected rejection: $reason" >&2
    echo "$output" >&2
    exit 1
  fi
}

INUIT_INAUGURATION=off cargo build --manifest-path shared/inuit/host/Cargo.toml --release --locked
export INUIT_LIB_DIR="$CARGO_TARGET_DIR/release"
cargo build "${cli[@]}" --features extended,inuit --bin in
export INUIT_INAUGURATION=required
refuse 'INUIT_INAUGURATION=required' env INUIT_BIN=/usr/bin/true "$CARGO_TARGET_DIR/bootstrap/in" inuit render "$fixture"
refuse 'INUIT_INAUGURATION=required' "$CARGO_TARGET_DIR/debug/in" inuit render "$fixture"
refuse 'refuses prebuilt archives' cargo build "${cli[@]}" --features extended,inuit --bin in

unset INUIT_LIB_DIR
cargo build "${cli[@]}" --features extended,inuit --bin in
cargo test "${cli[@]}" --features extended,inuit --lib --bin in inuit
