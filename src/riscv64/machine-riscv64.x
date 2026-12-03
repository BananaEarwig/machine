/* machine-riscv64.x - an image for a RISC-V machine with no firmware
   (machine's riscv64 plat): loaded at 0x80000000, where QEMU's virt machine
   with -bios none starts every hart, and the FPGA board's boot ROM jumps;
   _start first. A kernel links with it:
     -C link-arg=-Tmachine-riscv64.x
   (machine's build.rs puts this folder on the linker's path). */

OUTPUT_ARCH("riscv")
ENTRY(_start)

SECTIONS
{
  . = 0x80000000;
  .text : {
    KEEP(*(.text.entry))
    *(.text .text.*)
  }
  .rodata : ALIGN(16) {
    *(.rodata .rodata.*)
    *(.srodata .srodata.*)
  }
  .data : ALIGN(16) {
    *(.data .data.*)
    /* gp: 2 KB into the small data, so all of it is in reach of gp */
    __global_pointer$ = . + 0x800;
    *(.sdata .sdata.*)
  }
  .bss (NOLOAD) : ALIGN(16) {
    __bss_start = .;
    *(.sbss .sbss.*)
    *(.bss .bss.*)
    *(COMMON)
    . = ALIGN(16);
    __bss_end = .;
  }
  /* the boot hart's stack, till the kernel gives itself others */
  . = ALIGN(16);
  . += 64K;
  __boot_stack_top = .;
  . = ALIGN(4096);
  _end = .;

  /DISCARD/ : { *(.eh_frame .eh_frame_hdr) }
}
