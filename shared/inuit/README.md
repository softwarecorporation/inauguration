# Inuit from a program in `.in`

Inuit draws screens that are described in `.inui` files. It is a project of its
own, `softwarecorporation/inuit`. Its core builds without an operating system,
and this directory is how a program written in `.in` reaches it.

## The library

The bindings require the opt-in `inuit` Cargo feature and a hosted 64-bit
macOS or Linux JIT. They are not available in standalone binaries or guests.

From the repository root, build the static archive and link it into `in`:

```sh
export CARGO_TARGET_DIR="$PWD/in-cli/target"
cargo build --manifest-path shared/inuit/host/Cargo.toml --release --locked
export INUIT_LIB_DIR="$CARGO_TARGET_DIR/release"
cargo build --manifest-path in-cli/Cargo.toml --features inuit --locked --bin in
cargo test --manifest-path in-cli/Cargo.toml --features inuit --locked --lib inuit_render_draws
```

The archive builds from a pinned revision of `inuit-abi`. Cargo fetches it
only for the separate host build. Default builds need neither Inuit nor the
archive. The test uses the checked-in `examples/scene` inputs from that
revision and the system's DejaVu Sans (Ubuntu) or Arial (macOS).

Only run trusted programs with these bindings. The JIT checks argument types
and counts but cannot check the memory behind a pointer. Import the declarations:

```in
import "shared/inuit/inuit.in"
```

Each argument is an `Int` holding a pointer. Each function returns an `Int`
result code. The `.in` names use hyphens where the C symbols use underscores.

| Function | Pointers in call order | Action |
| --- | --- | --- |
| `inuit-render` | `RenderRequest`, `RenderReport` | Draw over the current background |
| `inuit-export-scene` | `RenderRequest`, `SceneExport` | Lay out a scene in scratch, ignoring `pixels` and `stride` |
| `inuit-paint` | `PaintRequest`, `uint32_t` or zero | Paint records and optionally write their count |
| `inuit-edit` | `EditRequest`, `EditReport` | Apply a keyboard edit to one text field |
| `inuit-render-cached` | `RenderRequest`, `RenderReport`, `RenderCache` | Reuse work across frames on a retained surface |

## The structures

Offsets and sizes are in bytes. See [Inuit ABI v1](https://github.com/softwarecorporation/inuit/blob/main/docs/design/abi.md)
for the scene, paint and edit layouts. In the render structures, pointers are
64 bits, `width`, `height` and `scale` are 32-bit floats, and all remaining
fields are unsigned 32-bit integers.

`RenderRequest` (88 bytes, aligned to 8):

| Offset | Field | Size | Holds |
| --- | --- | --- | --- |
| 0 | `view_ir` | 8 | A pointer to the View IR, as JSON |
| 8 | `view_ir_len` | 4 | Its length in bytes |
| 16 | `context` | 8 | A pointer to the JSON object that binds the View IR, or zero for none |
| 24 | `context_len` | 4 | Its length in bytes |
| 28 | `width` | 4 | The width of the screen, in points |
| 32 | `height` | 4 | The height of the screen, in points |
| 36 | `scale` | 4 | Device pixels in a point |
| 40 | `font` | 8 | A pointer to a TrueType or OpenType font file |
| 48 | `font_len` | 4 | Its length in bytes |
| 52 | `font_index` | 4 | The face of the font file to draw with |
| 56 | `scratch` | 8 | A pointer to working memory |
| 64 | `scratch_len` | 4 | Its length in bytes |
| 72 | `pixels` | 8 | A pointer to the pixel buffer |
| 80 | `stride` | 4 | The bytes from the start of one row of pixels to the next |

`RenderReport` (20 bytes, aligned to 4):

| Offset | Field | Size | Holds |
| --- | --- | --- | --- |
| 0 | `code` | 4 | The code of the result |
| 4 | `node` | 4 | The position in the screen of the node that was refused |
| 8 | `needed` | 4 | How many bytes of working memory the call needed |
| 12 | `records` | 4 | How many drawing records the screen has |
| 16 | `warnings` | 4 | How many warnings the screen has |

A pixel is four bytes: blue, green, red and an unused byte. The caller owns
every buffer and keeps them until the call returns.

## Stack, scratch and cache

Inuit uses the calling thread's stack. On a 64-bit release build with hardware
floating point, Inuit's sample screens rendered and exported with 20,480 bytes
of stack but overflowed at 16,384. Allow extra space for the caller. These
measurements are not a guaranteed minimum for every build.

Supply a separate scratch buffer for layout, records and images. Inuit's sample
screens used between 30,700 and 748,600 bytes. `SceneExport.used` gives actual
usage. An exported scene is valid only until you reuse its scratch buffer.

For `inuit-render-cached`, see the [48-byte RenderCache layout](https://github.com/softwarecorporation/inuit/blob/main/docs/design/guest-cache.md).
Give `cache.data` its own zeroed buffer. Keep its address, length and contents
and the destination pixels intact between calls. Zero the cache bytes after
resizing, changing renderers or repurposing the surface. Set `font_revision`
to zero unless the font bytes are immutable for that revision.

On `NO_ROOM` (4), grow and zero the cache if `cache.needed` is nonzero.
Otherwise grow scratch to at least `RenderReport.needed` or `SceneExport.needed`.
Retry the call. Each size is a lower bound, so a later allocation may need more.

## The codes

| Code | Meaning |
| --- | --- |
| 0 | The call succeeded |
| 1 | A pointer was null or a length was impossible |
| 2 | The View IR or its context is not valid, or is written for another version |
| 3 | A node is of a kind Inuit does not draw, or binds with an expression that is not a plain name |
| 4 | A buffer was too small (`NO_ROOM`) |
| 5 | The font could not be read |

## A package that depends on the crate

A program in a package with an `inauguration.package` can depend on `inuit-abi`
as a crate of Rust. `in build` has Cargo fetch the crate at the revision the
package pins, compile it, and link it with the program. That route needs no
feature of `in` and no archive built by hand, and it is not limited to Inuit:
[Rust crates in native packages](../../docs/in-language.md#rust-crates-in-native-packages)
describes it. The fixture `fixtures/rust-package` draws Rover's companion screen
this way.

`in inuit` still runs the `inuit` executable selected by `INUIT_BIN` or `PATH`.
It accepts Crepus source and forwards the renderer's options. The pinned C ABI
takes lowered View IR and caller-owned buffers, so substituting it would change
which renderer runs and what inputs the command accepts.

## The command and the plugin

The command-line tool has a command for Inuit:

```sh
in inuit render screen.inui --snap screen.png --tree screen.json
```

It runs Inuit's own `inuit` program, which it finds through `INUIT_BIN` or on the
`PATH`. The plugin `in plugin run inuit` does the same for every `.inui` file in
a directory, and also writes the View IR of each file when a `crepus` program is
available.
