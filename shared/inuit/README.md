# Inuit from a program in `.in`

Inuit draws screens that are described in `.inui` files. It is a project of its
own, `softwarecorporation/inuit`. This directory is how a program written in
`.in` reaches it, through two interfaces:

- the hosted interface, which draws a template or View IR into a picture and an
  element tree, in the process it runs in;
- the interface of the guest, which draws into a buffer of pixels and which a
  machine without an operating system also uses.

Both are linked into `in` by one archive. Neither runs a child process.

## Build

The bindings require the opt-in `inuit` Cargo feature and a hosted 64-bit
macOS or Linux JIT. They are not available in standalone binaries or guests.

For required linkage, build the compiler from this checkout first. Keep a
copy on `PATH` so the hosted binary never overwrites its own compiler. Run
these commands from the repository root:

```sh
export CARGO_TARGET_DIR="$PWD/in-cli/target"
unset INUIT_LIB_DIR
cargo build --manifest-path in-cli/Cargo.toml --locked --features extended --bin in
mkdir -p "$CARGO_TARGET_DIR/bootstrap"
cp "$CARGO_TARGET_DIR/debug/in" "$CARGO_TARGET_DIR/bootstrap/in"
export PATH="$CARGO_TARGET_DIR/bootstrap:$PATH"
export INUIT_INAUGURATION=required
cargo build --manifest-path in-cli/Cargo.toml --locked --features extended,inuit --bin in
cargo test --manifest-path in-cli/Cargo.toml --locked --features extended,inuit --lib --bin in inuit
"$CARGO_TARGET_DIR/debug/in" inuit render --help
```

In required mode the `inuit` feature builds the locked host for the target in
a private Cargo directory. It rejects `INUIT_LIB_DIR`: a prebuilt archive
cannot prove which compiler, revision or fallback mode produced it. The
pinned Inuit build fails on missing or partial linkage. This checks linkage
only. It does not say which edge painter a frame uses at runtime.

Cargo checks the bootstrap compiler's modification time. When replacing it,
use `cp` as above without preserving timestamps, or use a fresh target directory.

To allow fallback, unset `INUIT_INAUGURATION`, build the archive separately
with `cargo build --manifest-path shared/inuit/host/Cargo.toml --release --locked`
and set `INUIT_LIB_DIR="$CARGO_TARGET_DIR/release"` in the environment of
the hosted build and tests. Default builds need neither Inuit nor the archive.
The tests use DejaVu Sans (Ubuntu) or Arial (macOS). Run `bash scripts/check-inuit-host.sh`
to exercise both rejection paths and the required host as CI does.

Only run trusted programs with these bindings. The JIT checks argument types
and counts but cannot check the memory behind a pointer.

## The hosted interface

Import the declarations:

```in
import "shared/inuit/host.in"
```

Each argument is an `Int`. It holds a pointer or a number of bytes, except
the slot of a font and the index of its face in `inuit-host-font`, which are
numbers. The caller lends a request of 216 bytes and a report of 32 bytes,
and fills the request with these functions, in this order:

| Function | Sets |
| --- | --- |
| `inuit-host-start(request)` | Every byte of the request to zero, then version 1. Call it first. |
| `inuit-host-view-ir(request)` | That the screen is View IR as JSON. Without it the screen is a template. |
| `inuit-host-screen(request, data, len)` | The screen: a UTF-8 template or View IR. |
| `inuit-host-context(request, data, len)` | One JSON object that the bindings of the screen name. |
| `inuit-host-folder(request, data, len)` | A UTF-8 directory that relative names of pictures are read from. |
| `inuit-host-font(request, slot, data, len, index)` | A font file and the face of it to draw with. |
| `inuit-host-size(request, width, height, scale)` | The size of the screen in points and the device pixels in a point. The three are `f32`. |
| `inuit-host-outputs(request, png, png-capacity, tree, tree-capacity, message, message-capacity)` | The three outputs the caller lends. |

The slot of a font is 0 for the default font, which is the font of the system
when no file is given, 1 for the bold weight, 2 for monospace and 3 for the
glyphs that another font lacks. Any other slot stores nothing and returns 1.
A length of zero means that nothing is given. The bits of each size are stored
as a number of four bytes, so no float passes in a register.

Each output needs writable memory of its own, apart from the inputs, the
request and the report. A capacity of zero measures:

1. Call `inuit-host-render(request, report)` with nothing lent for the picture
   and the element tree. It returns 4, and the report gives the exact number of
   bytes each needs.
2. Lend two buffers of those sizes and call it again. It returns 0.

The report is read with `inuit-host-code(report)`,
`inuit-host-png-length(report)`, `inuit-host-tree-length(report)` and
`inuit-host-message-length(report)`.

| Code | Meaning |
| --- | --- |
| 0 | The picture and the element tree are written, and the two lengths say how many bytes each takes. |
| 1 | Inuit refused the screen or could not draw it. The message says why. |
| 4 | The buffers lent are too small, or nothing was lent to measure. The lengths give the sizes. |

The message of a refusal is UTF-8. Its length is the whole message even when
the buffer lent for it is shorter: lend that many bytes and call again to
read all of it.

For View IR, and for a template with no `include` and no component file
beside it, the picture and the element tree are the bytes that Inuit's
`inuit render` writes for the same screen, context, fonts and size. The
hosted interface lowers a template from its text alone, so it cannot read an
`include` or a component from a file beside the screen, where Inuit's own
program reads both.

## The interface of the guest

Import the declarations:

```in
import "shared/inuit/inuit.in"
```

Each argument is an `Int` holding a pointer or a number of 32 bits. Each
function returns an `Int` result code. The `.in` names use hyphens where the
C symbols use underscores.

| Function | Arguments in call order | Action |
| --- | --- | --- |
| `inuit-render` | `RenderRequest`, `RenderReport` | Draw over the current background |
| `inuit-export-scene` | `RenderRequest`, `SceneExport` | Lay out a scene in scratch, ignoring `pixels` and `stride` |
| `inuit-paint` | `PaintRequest`, `uint32_t` or zero | Paint records and optionally write their count |
| `inuit-edit` | `EditRequest`, `EditReport` | Apply a keyboard edit to one text field |
| `inuit-render-cached` | `RenderRequest`, `RenderReport`, `RenderCache` | Reuse work across frames on a retained surface |
| `inuit-controls` | `RenderRequest`, `ControlExport`, `focused` | Lay out the screen and write the tree of controls. Nothing is painted. |
| `inuit-key` | `KeyRequest`, `KeyReport` | Answer a key event |

`RenderRequest` and `RenderReport` are laid out below. The structures of the
other functions are laid out as Inuit's ABI v1 and its headers `inuit_controls.h`
and `inuit_keys.h` say.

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
describes it. The fixture `fixtures/rust-package` draws a field survey
this way.

The package links `inuit-abi` into the program itself. The CLI's `inuit`
feature enables the hosted JIT bindings. The `in inuit` command is available
with or without that feature, as described below.

## The command and the plugin

The command-line tool has a command for Inuit:

```sh
in inuit render screen.inui --snap screen.png --tree screen.json
```

With the `inuit` feature, the command draws through the hosted interface in its
own process. It gives the same picture and the same element tree as Inuit's
`inuit render` for the same screen, context, font and size, when the screen is
View IR or a template with no `include` and no component file beside it. It
does not print the count of nodes and of drawing records that Inuit's program
prints.

With `INUIT_INAUGURATION=required` at runtime, `in inuit render` refuses
both external programs and hosts built without required mode. Use the
hosted binary at `in-cli/target/debug/in`, not the bootstrap copy on `PATH`.

Otherwise, without the feature, the command runs Inuit's own `inuit` program, which it
finds through `INUIT_BIN` or on the `PATH`. The plugin `in plugin run inuit`
does the same for every `.inui` file in a directory, and also writes the View
IR of each file when a `crepus` program is available.
