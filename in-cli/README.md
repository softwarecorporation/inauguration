# Inauguration

Inauguration is a multi-language compiler. Its `in` command runs programs with a just-in-time compiler (JIT) or builds native executables and libraries.

Install with `cargo install inauguration --locked`. Cargo builds the CLI with Rust and uses a C compiler for the Tree-sitter parsers. Once installed, `in` compiles standalone `.in` programs to machine code without translating them to C. Use `--emit c` with `in compile` to request C source.

In an empty directory on x86-64 Linux or Apple Silicon macOS, run:

```sh
cat > hello.in <<'EOF'
import std.io;
fn main() -> void { print("Hello, world!"); }
EOF
env in execute hello.in
```

The JIT prints `Hello, world!`. Build and run a standalone executable with:

```sh
env in build --path hello.in --out ./hello
./hello
```

Use `env in` because `in` is a shell keyword. Run `env in languages` to see which frontends can run code and which only read declarations. Each frontend supports a subset of its source language. The Rust frontend compiles supported `.rs` files directly. Separately, `in build` can link [Rust crates built by Cargo](https://github.com/softwarecorporation/inauguration/blob/main/docs/in-language.md#rust-crates-in-native-packages) into `.in` packages through C-compatible exports.

See the [language guide](https://github.com/softwarecorporation/inauguration/blob/main/docs/in-language.md), [frontend capabilities](https://github.com/softwarecorporation/inauguration/blob/main/docs/languages.md) and [native targets](https://github.com/softwarecorporation/inauguration/blob/main/docs/native-backend.md).
