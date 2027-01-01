ENTRY(_start)
PHDRS { text PT_LOAD FLAGS(5); data PT_LOAD FLAGS(6); }
SECTIONS {
    . = 0x80004000;
    .text : { *(.text.start) *(.text*) . = ALIGN(32); } :text
    .data : { *(.rodata*) *(.data*) *(.sdata*) . = ALIGN(32); } :data
    .bss : { *(.bss*) *(.sbss*) . = ALIGN(32); } :data
    /DISCARD/ : { *(.comment) *(.eh_frame*) }
}
