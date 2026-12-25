# Line calculator

From this directory, build a native executable and start typing expressions:

```sh
"${IN_BIN:-in}" build --release --path main.in --out ./calc-in
./calc-in
```

`main.in` reads stdin and flushes stdout after each reply. It imports
`calculator.in` for parsing, arithmetic and decimal output. Use `build`, not
JIT evaluation: the native linker supplies libc `getchar` and `fflush`.

Enter one expression per line. Press Ctrl-D on an empty line to exit.
There is no prompt, so the same program works in a pipe:

```console
$ printf '18 * 4\n-7/2\n8/0\nnot a number\n5--7' | ./calc-in
72
-3
error: division by zero
error: expected integer op integer
12
```

Each operand is a signed decimal integer of magnitude at most 999,999,999
so even products fit a signed 64-bit result. Operators are `+`, `-`, `*`
and `/` (truncates toward zero). Spaces, tabs and carriage returns may
surround tokens. Blank lines are ignored. A malformed or out-of-range
expression consumes only its own line. EOF also ends a partial line.

## Compare with C and V

```sh
cc -O2 calculator.c -o calc-c
v -prod -gc none -o calc-v calculator.v
python3 check.py
```

The check uses `IN_BIN` or `in` on PATH. It builds all three programs in
fresh directories for five rounds, checks empty and malformed EOF, then
feeds each executable the same 13,001 input lines and compares stdout
byte-for-byte with known answers. V uses `-gc none` to avoid requiring a
separate libgc installation. Build times include linking. Run times include
process startup, pipe I/O and flushing each answer, not output validation.

The checker discards one warmup round and reverses the order each round.
