/* Keep owned offsets stable for boot exports and SCI v2 import sites. */
SECTIONS {
  .text __in_text_base : {
    KEEP(kernel.o(.text))
    *(.text .text.* .rodata .rodata.*)
  }
  /* Match boot_data_base_for_prefix, leaving the table immediately after code. */
  .data MAX(__in_data_floor, ALIGN(. + table_size, 4096)) : {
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
