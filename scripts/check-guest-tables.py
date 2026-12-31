"""Run a guest's .text without a linker, data mapping or loader fixups."""

import ctypes
import json
import mmap
from pathlib import Path
import re
import struct
import subprocess
import sys

root = Path(sys.argv[1])
source = root / "tables.in"
obj = root / "tables.o"
raw = root / "tables.bin"


def compile_guest(program, profile="lean", failure=None):
    if isinstance(program, str):
        source.write_text(program)
        program = source
    result = subprocess.run([
        "in", "compile", "--path", program, "--target", "native",
        "--target-triple", "x86_64-unknown-none", "--linkage", "static-lib",
        "--profile", profile, "--base", "0x20000000", "--out", obj, "--json",
    ], stdout=subprocess.PIPE, text=True)
    report = json.loads(result.stdout)
    if failure:
        assert not report["success"] and report["reason_code"] == failure, report
    else:
        result.check_returncode()
        assert report["success"] and not report.get("degradations"), report


def inspect(*args):
    return subprocess.check_output([*args, obj], text=True)


def run(text, symbols, last_pair):
    # Hold both copies live. Only the third copy has a different table word:
    # an inlined answer or a load from another copy must fail this control.
    pages = []
    addresses = set()
    for change in (False, False, True):
        page = mmap.mmap(-1, len(text), prot=mmap.PROT_READ | mmap.PROT_WRITE)
        pages.append(page)
        base = ctypes.addressof(ctypes.c_char.from_buffer(page))
        addresses.add(base)
        page.write(text)
        expected = pairs.copy()
        if change:
            expected[-1] ^= 1
            struct.pack_into("<Q", page, last_pair, expected[-1])
        if ctypes.CDLL(None).mprotect(ctypes.c_void_p(base), ctypes.c_size_t(len(text)),
                                       mmap.PROT_READ | mmap.PROT_EXEC):
            raise RuntimeError("cannot protect guest text RX")
        for symbol, values in [("key_word", names), ("font_pair", expected)]:
            read = ctypes.CFUNCTYPE(ctypes.c_int64, ctypes.c_int64)(base + symbols[symbol])
            assert [read(i) for i in range(len(values))] == values
            assert read(-1) == read(len(values)) == 1
        shadow = ctypes.CFUNCTYPE(ctypes.c_int64, ctypes.c_int64)(base + symbols["shadow"])
        assert shadow(83) == 87
    assert len(addresses) == 3
    print("guest tables: two RX copies and changed-word control passed at",
          *map(hex, sorted(addresses)))


# Packed key names and a font table large enough to cross a page boundary.
names = [int.from_bytes(s, "little") for s in (b"enter", b"escape", b"backspac")]
pairs = [0x44BE1D0E + i * 0x10001 for i in range(1025)] + [0xFD66592C]
keys = f"""const names: [Int] = {names};
fn key_word(i: Int) -> Int {{ return names[i]; }}
fn shadow(names: Int) -> Int {{ let pairs: Int = 4; return names + pairs; }}
"""
font = f"""const pairs: [Int] = {pairs};
fn font_pair(i: Int) -> Int {{ return pairs[i]; }}
"""
program = keys + font


def check_text():
    assert "R_X86_64_" not in inspect("readelf", "-rW")
    assert not re.search(r"\.data\s+[1-9]", inspect("size", "-A"))
    subprocess.run(["objcopy", "-O", "binary", "-j", ".text", obj, raw], check=True)
    text = raw.read_bytes()
    # Directory enumeration may put either table first.
    key_data, font_data = [struct.pack(f"<{len(a)+2}Q", len(a), len(a), *a) for a in (names, pairs)]
    assert text.endswith((key_data + font_data, font_data + key_data))
    # Disassemble instructions only. Font bytes can themselves decode as SIMD.
    code = inspect("objdump", "-d", f"--stop-address={len(text) - len(key_data) - len(font_data)}")
    assert "(%rip)" in code and not re.search(r"%(?:[xyz]?mm|k)\d+", code), code
    symbols = {name: int(addr, 16) for addr, kind, name in
               (line.split() for line in inspect("nm", "--defined-only").splitlines()) if kind == "T"}
    run(text, symbols, text.index(font_data) + len(font_data) - 8)


for profile in ("default", "lean", "harden"):
    compile_guest(program, profile)
    check_text()

(root / "fontpack.in").write_text(font)
compile_guest("use fontpack;\n" + keys)
check_text()
project = root / "table-project"
project.mkdir(exist_ok=True)
(project / "keys.in").write_text(keys)
(project / "font.in").write_text(font)
compile_guest(project)
check_text()

compile_guest(program.replace("const pairs", "var pairs") +
              "fn change() -> Int { pairs[0] = 71; return pairs[0]; }")
assert "R_X86_64_64" in inspect("readelf", "-rW")
mixed = root / "mixed"
subprocess.run(["cc", "-no-pie", obj, "-x", "c", "-", "-o", mixed], check=True, text=True,
               input=f"""extern long key_word(long), font_pair(long), change(void);
int main(void) {{
    return font_pair(0) != {pairs[0]} || change() != 71 || font_pair(0) != 71
        || key_word(1) != {names[1]};
}}""")
subprocess.run([mixed], check=True)
compile_guest(program + "fn write() -> Int { pairs[0] = 7; return 0; }",
              failure="verify-immutable-global")
compile_guest(program + "fn alias() -> Int { let a = pairs; return a[0]; }",
              failure="verify-immutable-global-reference")
