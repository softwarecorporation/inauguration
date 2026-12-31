# Two-task nanokernel

Run `python3 examples/nanokernel/run.py` from the repository root with `in`, NASM, Clang, `ld.lld` and `qemu-system-x86_64` on PATH. Set `IN_BIN` to select a different compiler.

The `.in` and C implementations share a Multiboot entry point and linker script. Each runs without an OS or libc. Task A has three turns and B has two. On each turn the dispatcher writes the task ID and remaining turns to COM1, then yields to the next task. This is cooperative dispatch, with no interrupts or separate task stacks.

The runner requires the exact trace `A3B2A2B1A1` followed by a newline and QEMU debug-exit status 33. It discards one warmup and reports five alternating trials. Build includes assembly and linking. Image size includes ELF headers. Boot time starts at QEMU launch and ends at the last serial byte, so it measures emulator startup as well as guest work.
