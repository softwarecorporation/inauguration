#!/usr/bin/env bash
set -euo pipefail

# A program in `.in` calls a function of a crate of Rust. Cargo finds the crate
# by a folder of the same repository, by crates.io and by a repository at a
# revision, and `in build` links each with the program.
#
# crates.io is replaced by a folder, so that the check needs no network: Cargo
# resolves the crate as it does from the registry and reads its checksum file.
# Pass --online to fetch a crate from crates.io itself as well.
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
IN=${IN_BIN:-in}
tmp=$(mktemp -d "${TMPDIR:-/tmp}/in-rust-package.XXXXXXXX")
# shellcheck disable=SC2064
trap 'rm -rf "$tmp"' EXIT

fail() {
    echo "rust packages: $1" >&2
    exit 1
}

# Runs a program and requires that it ends with the second code.
exits() {
    local code=0
    "$1" || code=$?
    [[ $code == "$2" ]] || fail "$1 ended with $code, not $2"
}

program=$tmp/main.in
cat > "$program" <<'EOF'
extern c fn fixture_add(a: Int, b: Int) -> Int;

fn main() -> Int { return fixture_add(19, 23); }
EOF

mkdir "$tmp/standalone"
echo 'not a valid manifest' > "$tmp/standalone/inauguration.package"
echo 'fn main() -> Int { return 42; }' > "$tmp/standalone/main.in"
"$IN" build --path "$tmp/standalone/main.in" --out "$tmp/standalone/demo" 2> "$tmp/warning"
grep -q 'without package dependencies' "$tmp/warning" || fail 'missing standalone warning'
exits "$tmp/standalone/demo" 42

if [[ ${1:-} == --online ]]; then
    online=$tmp/online
    mkdir "$online"
    cat > "$online/inauguration.package" <<'EOF'
name: online
version: 0.1.0
entry: main.in
dependencies:
  libz-rs-sys:
    kind: rust
    version: =0.5.2
    build:
      features: export-symbols
EOF
    cat > "$online/main.in" <<'EOF'
extern c fn adler32_combine(a: Int, b: Int, len: Int) -> Int;

fn main() -> Int { return adler32_combine(19, 24, 0); }
EOF
    "$IN" build --path "$online"
    exits "$online/.build/rust/app" 42
    echo "crates.io: libz-rs-sys returned 42"

    cat > "$online/inauguration.package" <<'EOF'
name: online
version: 0.1.0
entry: main.in
dependencies:
  crc32fast:
    kind: rust
    version: =1.5.0
    build:
      bytes-u32: hash
EOF
    cat > "$online/main.in" <<'EOF'
extern c fn in_bytes_crc32fast_hash(word: Int, count: Int) -> Int;
extern c fn in_bytes16_crc32fast_hash(first: Int, second: Int, count: Int) -> Int;
extern c fn in_buffer_crc32fast_hash(address: Int, capacity: Int, count: Int) -> Int;
extern c fn malloc(size: Int) -> Int;
extern c fn free(address: Int) -> Void;
fn main() -> Int {
    if in_bytes_crc32fast_hash(16711745, 3) != 2736509288 { return 1; }
    if in_bytes16_crc32fast_hash(4050765991979987505, 57, 9) != 3421780262 { return 2; }
    if in_buffer_crc32fast_hash(0, 0, 0) != 0 { return 3; }
    let base = malloc(4098);
    if base == 0 { return 4; }
    let data = base + 1;
    let i = 0;
    while i < 4097 {
        store8(data + i, i & 255);
        i += 1;
    }
    if in_buffer_crc32fast_hash(data, 4097, 17) != 739785241 { return 5; }
    if in_buffer_crc32fast_hash(data, 24, 24) != 2190845590 { return 6; }
    if in_buffer_crc32fast_hash(data, 4097, 4097) != 3507920033 { return 7; }
    if in_buffer_crc32fast_hash(data, 23, 24) != -1 { return 8; }
    free(base);
    return 42;
}
EOF
    "$IN" build --path "$online"
    exits "$online/.build/rust/app" 42
    echo 'crates.io: crc32fast::hash matched packed and borrowed inputs through 4097 bytes'
fi

# One copy of the crate for each of the three places it is found by. The copy
# that a path names is edited below, so the fixture in the repository stays.
crate=$ROOT/fixtures/rust-crate
for place in path-crate vendor/fixture-add-0.1.0 repository; do
    mkdir -p "$tmp/$place"
    cp -R "$crate/Cargo.toml" "$crate/src" "$tmp/$place/"
done
# The library is outside the system search path. It must reach cc through
# Cargo's build-script output, even when Cargo reuses the entire archive.
probe="$tmp/path-crate/native libraries"
mkdir "$probe"
cc -x c -c -o "$probe/value.o" - <<'EOF'
long probe_value(void) { return 23; }
long c_ninth(long a,long b,long c,long d,long e,long f,long g,long h,long i) { return i; }
EOF
ar crs "$probe/libin_path_probe.a" "$probe/value.o"
cat > "$tmp/path-crate/build.rs" <<'EOF'
fn main() {
    println!("cargo:rustc-link-search=native={}/native libraries", env!("CARGO_MANIFEST_DIR"));
    println!("cargo:rustc-link-lib=in_path_probe");
}
EOF
cat >> "$tmp/path-crate/src/lib.rs" <<'EOF'
extern "C" { fn probe_value() -> i64; }
#[no_mangle]
pub extern "C" fn fixture_probe() -> i64 { unsafe { probe_value() } }
EOF
echo '{"files":{},"package":null}' > "$tmp/vendor/fixture-add-0.1.0/.cargo-checksum.json"
git -C "$tmp/repository" init -q -b main
git -C "$tmp/repository" add Cargo.toml src
git -C "$tmp/repository" -c user.name=in -c user.email=in@example.invalid \
    -c commit.gpgsign=false commit -qm fixture-add
rev=$(git -C "$tmp/repository" rev-parse HEAD)

export CARGO_HOME="$tmp/cargo-home"
mkdir "$CARGO_HOME"
cat > "$CARGO_HOME/config.toml" <<EOF
[source.crates-io]
replace-with = "fixture"
[source.fixture]
directory = "$tmp/vendor"
EOF

for mode in path registry git; do
    dir=$tmp/$mode
    mkdir "$dir"
    cp "$program" "$dir/main.in"
    manifest=$dir/inauguration.package
    cat > "$manifest" <<EOF
name: demo
version: 0.1.0
entry: main.in
dependencies:
  fixture-add:
    kind: rust
    version: =0.1.0
EOF
    case $mode in
        path)
            echo "    source: path:$tmp/path-crate" >> "$manifest"
            cat > "$dir/main.in" <<'EOF'
extern c fn fixture_add(a: Int, b: Int) -> Int;
extern c fn fixture_probe() -> Int;
fn main() -> Int { return fixture_add(19, fixture_probe()); }
EOF
            ;;
        git) printf '    source: file://%s/repository\n    rev: %s\n' "$tmp" "$rev" >> "$manifest" ;;
    esac

    "$IN" build --path "$dir" --out "$dir/demo"
    exits "$dir/demo" 42

    # A second build, from the entry and to the default output, compiles no
    # Rust: Cargo kept what the first build made.
    "$IN" build --path "$dir/main.in" > "$dir/second.log" 2>&1
    if grep -E 'Compiling|Building' "$dir/second.log"; then
        fail "the second $mode build compiled Rust again"
    fi
    exits "$dir/.build/rust/app" 42
    echo "$mode: 42, and a second build compiled no Rust"
done

# The lock and intermediate files must never become executable destinations.
work=$tmp/path/.build/rust
ln -s "$work" "$tmp/work-alias"
ln -s "$work/build.lock" "$tmp/lock-alias"
for reserved in "$work/build.lock" "$work/main.o" "$work/main.a" "$work/Cargo.toml" \
                "$work/target/../build.lock" "$tmp/work-alias/main.o" "$tmp/lock-alias"; do
    if "$IN" build --path "$tmp/path" --out "$reserved" > "$tmp/reserved.log" 2>&1; then
        fail "accepted reserved destination $reserved"
    fi
    grep -q 'conflicts with Rust package build files' "$tmp/reserved.log" || fail "wrong error for $reserved"
done
exits "$work/app" 42

# A crate that changed is compiled again.
sed -i.bak 's/a + b$/a + b + 1/' "$tmp/path-crate/src/lib.rs"
"$IN" build --path "$tmp/path"
exits "$tmp/path/.build/rust/app" 43
echo "path: an edited crate returns 43"

# The slice function requires an explicit feature and no hosted defaults.
cat >> "$tmp/path-crate/Cargo.toml" <<'EOF'

[features]
default = ["hosted"]
hosted = []
checksum = []
EOF
cat >> "$tmp/path-crate/src/lib.rs" <<'EOF'
#[cfg(all(feature = "checksum", not(feature = "hosted")))]
pub fn sum(bytes: &[u8]) -> u32 { bytes.iter().map(|&b| u32::from(b)).sum() }
EOF
cat >> "$tmp/path/inauguration.package" <<'EOF'
    build:
      default-features: false
      features: checksum
      bytes-u32: sum
EOF
cat > "$tmp/path/main.in" <<'EOF'
extern c fn in_bytes_fixture_add_sum(word: Int, count: Int) -> Int;
extern c fn in_bytes16_fixture_add_sum(first: Int, second: Int, count: Int) -> Int;
extern c fn in_buffer_fixture_add_sum(address: Int, capacity: Int, count: Int) -> Int;
extern c fn malloc(size: Int) -> Int;
extern c fn free(address: Int) -> Void;
fn main() -> Int {
    if in_bytes_fixture_add_sum(513, 1) != 1 { return 1; }
    if in_bytes_fixture_add_sum(513, 0) != 0 { return 2; }
    if in_bytes_fixture_add_sum(-1, 8) != 2040 { return 3; }
    if in_bytes_fixture_add_sum(513, 9) != -1 { return 4; }
    if in_bytes_fixture_add_sum(513, -1) != -1 { return 5; }
    if in_bytes16_fixture_add_sum(513, 1027, 9) != 6 { return 6; }
    if in_bytes16_fixture_add_sum(-1, -1, 16) != 4080 { return 7; }
    if in_bytes16_fixture_add_sum(0, 0, 17) != -1 { return 8; }
    if in_bytes16_fixture_add_sum(0, 0, -1) != -1 { return 9; }
    if in_buffer_fixture_add_sum(0, 0, 0) != 0 { return 10; }
    if in_buffer_fixture_add_sum(0, 1, 1) != -1 { return 11; }
    if in_buffer_fixture_add_sum(0, -1, 0) != -1 { return 12; }
    if in_buffer_fixture_add_sum(-1, 1, 1) != -1 { return 13; }
    if in_buffer_fixture_add_sum(9223372036854775806, 2, 1) != -1 { return 14; }
    let data = malloc(24);
    if data == 0 { return 15; }
    store64(data, 1);
    store64(data + 8, 2);
    store64(data + 16, -1);
    if in_buffer_fixture_add_sum(data, 24, -1) != -1 { return 16; }
    if in_buffer_fixture_add_sum(data, 23, 24) != -1 { return 17; }
    if in_buffer_fixture_add_sum(data, 24, 17) != 258 { return 18; }
    if in_buffer_fixture_add_sum(data, 24, 24) != 2043 { return 19; }
    free(data);
    return 42;
}
EOF
"$IN" build --path "$tmp/path"
exits "$tmp/path/.build/rust/app" 42
echo 'slice: packed words and borrowed buffers accepted, invalid arguments rejected'

# The mixed entry calls a local Rust function and a Cargo dependency. Only
# the native package build links the latter, even after the archive exists.
cat > "$tmp/path/mixed.INX" <<'EOF'
rust {
    fn twice(x: i64) -> i64 { x * 2 }
}
extern c fn in_bytes16_fixture_add_sum(first: Int, second: Int, count: Int) -> Int;
main:
    return in_bytes16_fixture_add_sum(513, twice(513) + 1, 9)
EOF
sed -i.bak 's/entry: main.in/entry: mixed.INX/' "$tmp/path/inauguration.package"
for path in "$tmp/path" "$tmp/path/mixed.INX"; do
    "$IN" build --path "$path" --out "$tmp/mixed"
    exits "$tmp/mixed" 6
done
for path in "$tmp/registry/main.in" "$tmp/path/mixed.INX"; do
    if "$IN" execute "$path" > "$tmp/execute.log" 2>&1; then
        fail "executed $path without its crate"
    fi
    grep -q 'in build --path' "$tmp/execute.log" || fail "missing build instructions for $path"
    if "$IN" compile --path "$path" --target jit --entry main --out "$tmp/jit" --json > "$tmp/jit.log" 2>&1; then
        fail "compiled $path for JIT without its crate"
    fi
    grep -q 'jit-rust-package-unsupported' "$tmp/jit.log" || fail "wrong JIT refusal for $path"
    grep -Eq '"execution_started":[[:space:]]*false' "$tmp/jit.log" || fail "JIT ran $path"
done
sed -i.bak 's/entry: mixed.INX/entry: main.in/' "$tmp/path/inauguration.package"
echo 'mixed: Cargo and local Rust returned 6; neither JIT entry executed a package'

sed -i.bak 's/bytes-u32: sum/bytes-u32: fixture_add/' "$tmp/path/inauguration.package"
if "$IN" build --path "$tmp/path" > "$tmp/signature.log" 2>&1; then
    fail 'accepted an integer adder as a slice function'
fi
grep -q 'mismatched types' "$tmp/signature.log" || fail 'missing Rust signature diagnostic'
sed -i.bak '/^    build:/,$d' "$tmp/path/inauguration.package"
cp "$program" "$tmp/path/main.in"

# A dependency must name one commit of a repository.
sed -i.bak "s/rev: .*/rev: main/" "$tmp/git/inauguration.package"
if "$IN" build --path "$tmp/git" > "$tmp/git/refused.log" 2>&1; then
    fail "a revision that is not a commit was accepted"
fi
grep -q 'all 40 digits of a commit' "$tmp/git/refused.log" ||
    fail "a revision that is not a commit was refused without saying why"
echo "git: a revision that is not a commit is refused"

# A failed link must leave the last working program intact.
cp "$tmp/path/.build/rust/app" "$tmp/previous"
sed -i.bak "s/fixture_add/fixture_subtract/g" "$tmp/path/main.in"
if "$IN" build --path "$tmp/path" > "$tmp/path/unlinked.log" 2>&1; then
    fail "a function that no crate exports was linked"
fi
grep -Eq 'Undefined symbols|undefined reference' "$tmp/path/unlinked.log" ||
    fail "the linker did not name the missing function"
cmp "$tmp/previous" "$tmp/path/.build/rust/app" || fail "link failure replaced the executable"
exits "$tmp/path/.build/rust/app" 42
echo "link: a missing export leaves the previous executable intact"

# Both symbols exist, so a linker error cannot stand in for an ABI diagnostic.
cat >> "$tmp/path-crate/src/lib.rs" <<'EOF'
#[no_mangle]
pub extern "C" fn eighth(_: i64, _: i64, _: i64, _: i64, _: i64, _: i64, _: i64, n: i64) -> i64 { n }
#[no_mangle]
pub extern "C" fn ninth(_: i64, _: i64, _: i64, _: i64, _: i64, _: i64, _: i64, _: i64, n: i64) -> i64 { n }
EOF
cat > "$tmp/path/main.in" <<'EOF'
extern c fn eighth(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int) -> Int;
extern c fn c_ninth(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int, i: Int) -> Int;
extern c fn ninth(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int, i: Int) -> Int;
fn main() -> Int { return eighth(1, 2, 3, 4, 5, 6, 7, 42); }
EOF
"$IN" build --path "$tmp/path"
exits "$tmp/path/.build/rust/app" 42
if [[ $(uname -s) == Linux ]]; then
    sed -i.bak 's/return eighth(1, 2, 3, 4, 5, 6, 7, 42)/return c_ninth(1, 2, 3, 4, 5, 6, 7, 8, 42)/' "$tmp/path/main.in"
    "$IN" build --path "$tmp/path"
    exits "$tmp/path/.build/rust/app" 42
    echo 'mixed: external C argument nine returned 42; unused Rust declaration allowed'
fi
cat > "$tmp/path/main.in" <<'EOF'
extern c fn ninth(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int, i: Int) -> Int;
fn main() -> Int { return ninth(1, 2, 3, 4, 5, 6, 7, 8, 42); }
EOF
if "$IN" build --path "$tmp/path" --out "$tmp/refused" > "$tmp/arity.log" 2>&1; then
    fail "accepted nine arguments to ninth"
fi
[[ ! -e "$tmp/refused" ]] || fail 'published an invalid executable'
grep -Eq 'ninth.*(at most|more than) eight arguments' "$tmp/arity.log" || fail "missing arity diagnostic for ninth"
echo "ABI: eighth returned 42 and ninth was refused"

echo "rust packages: a crate by path, by crates.io and by a revision each returns 42"
