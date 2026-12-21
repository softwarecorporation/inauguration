# Inuit from a program in `.in`

Inuit draws screens that are described in `.inui` files. It is a project of its
own, `softwarecorporation/inuit`. Its core builds without an operating system,
and this directory is how a program written in `.in` reaches it.

## The library

`inuit.in` declares one function:

```inuit
import "shared/inuit/inuit.in"
```

`inuit-render` takes two pointers and returns a code. The name has a hyphen in
`.in`, as the language writes it, and the symbol it stands for is
`inuit_render`.

## The structures

Both structures have the layout of a C structure on a 64-bit machine. The
offsets are in bytes.

`request`:

| Offset | Field | Size | Holds |
| --- | --- | --- | --- |
| 0 | `view_ir` | 8 | A pointer to the View IR, as JSON |
| 8 | `view_ir_len` | 4 | Its length in bytes |
| 16 | `context` | 8 | A pointer to the JSON object that binds the View IR, or zero for none |
| 24 | `context_len` | 4 | Its length in bytes |
| 32 | `width` | 4 | The width of the screen, in points, as a 32-bit float |
| 36 | `height` | 4 | The height of the screen, in points |
| 40 | `scale` | 4 | Device pixels in a point |
| 48 | `font` | 8 | A pointer to a TrueType or OpenType font file |
| 56 | `font_len` | 4 | Its length in bytes |
| 60 | `font_index` | 4 | The face of the font file to draw with |
| 64 | `scratch` | 8 | A pointer to working memory |
| 72 | `scratch_len` | 4 | Its length in bytes |
| 80 | `pixels` | 8 | A pointer to the pixel buffer |
| 88 | `stride` | 4 | The bytes from the start of one row of pixels to the next |

`report`:

| Offset | Field | Size | Holds |
| --- | --- | --- | --- |
| 0 | `code` | 4 | The code of the result |
| 4 | `node` | 4 | The position in the screen of the node that was refused |
| 8 | `needed` | 4 | How many bytes of working memory the call needed |
| 12 | `records` | 4 | How many drawing records the screen has |
| 16 | `warnings` | 4 | How many warnings the screen has |

A pixel is four bytes: blue, green, red and an unused byte. The caller owns
every buffer and keeps them until the call returns.

## The codes

| Code | Meaning |
| --- | --- |
| 0 | The screen was drawn |
| 1 | A pointer was null or a length was impossible |
| 2 | The View IR or its context is not valid, or is written for another version |
| 3 | A node is of a kind Inuit does not draw, or binds with an expression that is not a plain name |
| 4 | The working memory was too small. `needed` says how much it must be |
| 5 | The font could not be read |

## The command and the plugin

The command-line tool has a command for Inuit:

```sh
in inuit render screen.inui --snap screen.png --tree screen.json
```

It runs Inuit's own `inuit` program, which it finds through `INUIT_BIN` or on the
`PATH`. The plugin `in plugin run inuit` does the same for every `.inui` file in
a directory, and also writes the View IR of each file when a `crepus` program is
available.

## What is not done

- Linking Inuit's core into the tool itself. The command runs the program
  instead. Linking the core behind a feature of the tool is the next step, and
  it needs Inuit's interface crate to be published in its repository.
- A program in the freestanding guest that calls `inuit-render`. On a hosted
  target the symbol must be registered for the JIT. In a guest it becomes an
  import record that the guest's loader has to resolve. Neither is done here.
