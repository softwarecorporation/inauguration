#!/usr/bin/env bash
set -euo pipefail

# A program in `.in` draws Rover's companion screen through the C interface of
# Inuit. Every pixel must be the same as in the picture that `inuit render` writes.
#
# Needs `in` on the PATH (or named by IN_BIN), Cargo and Python with Pillow.
# Cargo fetches Inuit at the revision that the package pins. The `inuit` program
# that writes the reference is compiled from that same checkout, so both
# renderers are one revision of Inuit.
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
IN=${IN_BIN:-in}
package=$ROOT/fixtures/rust-package
work=$package/.build/comparison
mkdir -p "$work"

"$IN" build --release --path "$package" --out "$work/render"

# The root of the checkout that Cargo made: the folder of the crate `inuit-abi`
# is walked up to the manifest of the workspace.
crate=$(cargo metadata --format-version 1 --manifest-path "$package/.build/rust/Cargo.toml" |
    python3 -c 'import json, sys
packages = json.load(sys.stdin)["packages"]
print(next(p["manifest_path"] for p in packages if p["name"] == "inuit-abi"))')
inuit_root=$(dirname "$crate")
while ! grep -q '^\[workspace\]' "$inuit_root/Cargo.toml" 2>/dev/null; do
    parent=$(dirname "$inuit_root")
    [[ $parent != "$inuit_root" ]] || { echo "inuit: no workspace holds $crate" >&2; exit 1; }
    inuit_root=$parent
done
# The ABI takes one face. A variable font lets the CLI select extra weights.
font="$inuit_root/examples/fonts/Geist-Regular.ttf"
cargo build --release --locked -p inuit \
    --manifest-path "$inuit_root/Cargo.toml" --target-dir "$work/inuit-target"
inuit=$work/inuit-target/release/inuit

# The C interface reads View IR. The program of Inuit lowers the screen to it.
"$inuit" ir --for-inuit "$package/CompanionScreen.crepus" > "$work/view.json"
"$inuit" render "$package/CompanionScreen.crepus" \
    --context "$package/context.json" --font "$font" \
    --width 390 --height 844 --scale 2 --snap "$work/reference.png"

"$work/render" 3< "$work/view.json" 4< "$package/context.json" 5< "$font" > "$work/frame.bgrx"
python3 - "$work" <<'PY'
import sys
from pathlib import Path
from PIL import Image, ImageChops

out = Path(sys.argv[1])
reference = Image.open(out / 'reference.png').convert('RGB')
data = (out / 'frame.bgrx').read_bytes()
if len(data) != 780 * 1688 * 4:
    sys.exit(f'inuit_render: unexpected frame length: {len(data)}')
frame = Image.frombytes('RGB', (780, 1688), data, 'raw', 'BGRX')
frame.save(out / 'companion.png')
if frame.size != reference.size:
    sys.exit(f'inuit_render: the frame is {frame.size} and inuit render wrote {reference.size}')
difference = ImageChops.difference(frame, reference)
if difference.getbbox():
    changed = sum(1 for pixel in difference.getdata() if pixel != (0, 0, 0))
    sys.exit(f'inuit_render: {changed} of {frame.width * frame.height} pixels differ; '
             f'see companion.png and reference.png in {out}')
print(f'inuit_render: all {frame.width * frame.height} pixels match inuit render')
PY
