/* Keep owned offsets stable for the SCI v1 jump and export table. */
SECTIONS {
  .text 0x101100 : {
    KEEP(kernel.o(.text))
    *(.text .text.* .rodata .rodata.*)
  }
  /* Match boot_data_base_for_prefix, leaving the table immediately after code. */
  .data MAX(0x200000, ALIGN(. + table_size, 4096)) : {
    KEEP(kernel.o(.data))
    *(.data .data.* .got .got.* .bss .bss.* COMMON)
    BYTE(0) /* materialize zero-fill even for BSS-only kernels */
  }
  .unsupported : {
    KEEP(*(.init_array* .fini_array* .ctors* .dtors* .tdata* .tbss*))
    *(.iplt .igot.plt .rela.iplt .rela.got)
  }
  ASSERT(SIZEOF(.unsupported) == 0, "boot libraries cannot require constructors, destructors, TLS or dynamic relocations")
  /DISCARD/ : { *(.comment .note.* .eh_frame* .debug* .llvm_addrsig) }
}
