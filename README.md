# Inauguration

Inauguration is a multi-language compiler. Its `in` command runs programs with a just-in-time compiler (JIT) or builds native executables and libraries.

## Run your first program

Install the published CLI with `cargo install inauguration --locked`. To use this checkout instead, run `cargo install --path in-cli --locked` from the repository root.

Cargo builds the CLI with Rust and uses a C compiler for the Tree-sitter parsers. Once installed, `in` compiles standalone `.in` programs to machine code without translating them to C. Use `--emit c` with `in compile` to request C source.

In an empty directory on x86-64 Linux or Apple Silicon macOS, run the following. Use `env in` because `in` is a shell keyword.

```sh
cat > hello.in <<'EOF'
import std.io;
fn main() -> void { print("Hello, world!"); }
EOF
env in execute hello.in
```

The JIT prints `Hello, world!`. To run the same program without the compiler, build an executable and launch it:

```sh
env in build --path hello.in --out ./hello
./hello
```

With the CLI built from this checkout, you can also write `hello.in` without type annotations:

```in
import std.io

greet(message):
  print(message)

main:
  greet("Hello, world!")
```

Run `env in canonicalize --path hello.in` to see `greet(message: String) -> void` and the rest of the typed program. The command leaves your file unchanged. See [how inference works](docs/in-language.md#quick-start-human-readable) and [how to call Rust in a mixed `.inx` file](docs/in-language.md#call-rust-from-a-mixed-inx-file).

## Core commands

| Command | What it does |
| --- | --- |
| `env in languages` | Lists the language frontends and their capabilities. |
| `env in graph --path hello.in --json` | Shows the program's declarations and dependencies. |
| `env in execute hello.in` | Compiles and runs the entry point in memory. |
| `env in build --path hello.in --out ./hello` | Writes a native executable for the host. |
| `env in compile --help` | Lists explicit targets, linkage options and output formats. |
| `env in test` | Runs the compiler's integration checks from a source checkout. |

## Language support

Start with [the `.in` language](docs/in-language.md) or [the language matrix](docs/languages.md). Frontends translate supported code into a shared intermediate representation, Core IR. Some can read declarations without compiling function bodies. A successful parse alone does not mean a program can run.

The Rust frontend compiles a subset of `.rs` directly, including functions, structs and some generic calls. It specializes generic functions when argument types are known. For imported traits, a method call must resolve to one implementation. An unused deferred bound can go unchecked, unlike in rustc. See [Rust associated function lookup](docs/multi-frontend-ir.md#rust-associated-function-lookup). Compiling the entire compiler with itself is still work in progress.

For a call such as `compact(&item.self_ty)`, the Rust front can read a public field type from a direct Cargo dependency's source. This helps infer the generic argument even when the compiler skips building that dependency. It supplies neither the field's memory offset nor an implementation of the trait.

Packages have two distinct ways to use external code:

- For [Rust crate dependencies](docs/in-language.md#rust-crates-in-native-packages), Cargo builds a static library and `in build` links it through C-compatible exports. This requires Cargo and a system linker. It does not extend the Rust frontend or work through `in execute`.
- For [npm dependencies](docs/languages.md#npm-packages), Inauguration compiles supported JavaScript functions from the package entry file without Node.js. Packages with a declared adapter keep that adapter.

## Freestanding targets

Code that runs without a host operating system needs a target-specific entry point and memory layout. Use `in compile` with an explicit target triple and linkage to produce a linkable object, or select boot output for a supported target. The caller supplies any required runtime services. See [native output formats](docs/native-backend.md) and [the Thumbv8-M guide](docs/freestanding-thumbv8m.md).

## Procedural macros the compiler expands

The Rust frontend expands these derives itself without running the macro crate. Import the derive directly from `clap` or use its qualified name. Unsupported attributes and field types produce a diagnostic at the definition.

| Macro | What it supports |
|---|---|
| `clap::Parser` | a struct whose fields are `bool` flags, `String`, `Option<String>`, `Vec<String>`, integers, `f32` and `f64`, enums with `ValueEnum`, or one field with `#[command(subcommand)]`. `#[arg]` accepts `long`, `short`, `default_value`, `default_value_t`, `help`, `value_name`, `value_enum` and `action = clap::ArgAction::SetTrue`. `#[command]` accepts `name`, `version` and `about`. |
| `clap::Subcommand` | an enum whose variants are unit variants or struct variants with the fields `clap::Parser` accepts. `#[command]` accepts `name`, `about`, `visible_alias`, `visible_aliases` and `subcommand`. |
| `clap::ValueEnum` | an enum of unit variants. A value is the variant's name in kebab case. |

## License

[MPL-2.0](LICENSE)
