//! The start of the image, the other harts, the trap vector, and running a
//! node on a stack of its own.
//!
//! With no firmware every hart starts at `_start` at once, with its hart
//! id in a0 and the device tree in a1 (QEMU's -bios none; the board's boot
//! ROM does the same). Hart 0 clears the BSS and goes on to the kernel, on
//! the boot stack; each other one waits in `wfi`, its software interrupt
//! enabled to wake it, till `start_cpus` gives it a stack and its CPU
//! number in `HART_GO`, then goes on in Rust to `smp::cpu_main`. Each has
//! the trap vector from its first instruction, so a fault even before the
//! kernel's main is reported.

use super::csrw;
use crate::cpu;
use crate::smp::{self, CPUS, MAX_CPUS};
use core::arch::global_asm;
use core::sync::atomic::{AtomicU64, Ordering};

/// For each hart, by its id: the stack its CPU starts on, 0 till it is
/// started, and its CPU number. Read by a hart before Rust runs on it.
#[unsafe(no_mangle)]
static HART_GO: [[AtomicU64; 2]; MAX_CPUS] = [const { [AtomicU64::new(0), AtomicU64::new(0)] }; MAX_CPUS];

global_asm!(
    ".pushsection .text.entry, \"ax\"",
    ".global _start",
    "_start:",
    "csrw mie, zero",
    // the trap vector first, so a fault from here on is reported, not lost
    // at mtvec's 0 (the console's place is QEMU virt's till the device tree
    // says otherwise)
    "la t0, machine_trap_entry",
    "csrw mtvec, t0",
    // the FPU on, if the CPU has one (misa's F or D), before any Rust: a
    // kernel built for riscv64gc, the hard-float ABI, may use its
    // registers anywhere, its own code or the compiler's
    "csrr t0, misa",
    "andi t0, t0, (1 << 3) | (1 << 5)",
    "beqz t0, 6f",
    "li t0, 1 << 13",
    "csrs mstatus, t0",
    "csrw fcsr, zero",
    "6:",
    ".option push",
    ".option norelax",
    "la gp, __global_pointer$",
    ".option pop",
    "csrr t0, mhartid",
    "bnez t0, 2f",
    // the boot hart: its stack, the BSS cleared, then Rust, a0 and a1 as
    // given
    "la sp, __boot_stack_top",
    "la t1, __bss_start",
    "la t2, __bss_end",
    "1:",
    "bgeu t1, t2, 3f",
    "sd zero, 0(t1)",
    "addi t1, t1, 8",
    "j 1b",
    "3:",
    "call machine_board_start",
    "4:",
    "wfi",
    "j 4b",
    // another hart: woken by its software interrupt, it waits for its stack
    "2:",
    "li t1, {max}",
    "bgeu t0, t1, 4b",
    "li t1, 8",
    "csrw mie, t1",
    "la t1, HART_GO",
    "slli t2, t0, 4",
    "add t1, t1, t2",
    "5:",
    "wfi",
    "ld t3, 0(t1)",
    "beqz t3, 5b",
    "fence",
    "ld a0, 8(t1)",
    "mv sp, t3",
    "call machine_secondary",
    "j 4b",
    ".popsection",
    max = const MAX_CPUS,
);

/// Hart 0, from `_start`: the device tree kept, then the kernel's main
/// (`board_entry!`).
#[unsafe(no_mangle)]
extern "C" fn machine_board_start(_hart: u64, dtb: u64) -> ! {
    crate::boot::set_device_tree(dtb as usize);
    unsafe extern "C" {
        fn machine_kernel_main() -> !;
    }
    unsafe { machine_kernel_main() }
}

/// Every hart's own: its trap vector and its devices. (Its FPU was turned
/// on in `_start`, where it has one.)
pub(crate) fn init_hart() {
    install_vectors();
    super::hart_devices();
}

/// Another hart, given its stack and number: in Rust now, it waits for a
/// job like the others.
#[unsafe(no_mangle)]
extern "C" fn machine_secondary(n: usize) -> ! {
    super::set_this_cpu(n);
    init_hart();
    smp::cpu_main(n)
}

const STACK: usize = 64 << 10;

/// how long a hart has to come up
const START_US: u64 = 1_000_000;

/// Start every hart but this one, each with a stack of its own, as the
/// n-th of the list, then wait till they are up, a second at most for
/// each. Returns how many are running, the boot one with them.
pub unsafe fn start_cpus(harts: &[u64]) -> usize {
    let n = harts.len().min(MAX_CPUS);
    smp::set_cpus(n);
    for (i, &h) in harts.iter().enumerate().take(n).skip(1) {
        if h as usize >= MAX_CPUS {
            crate::kprintln!("[machine] hart {} is past the {} there are places for", h, MAX_CPUS);
            continue;
        }
        CPUS[i].hw_id.store(h, Ordering::Relaxed);
        let top = crate::stack::Stack::new(STACK).leak();
        HART_GO[h as usize][1].store(i as u64, Ordering::Relaxed);
        HART_GO[h as usize][0].store(top as u64, Ordering::Release);
        super::wake(h);
    }
    for (i, &h) in harts.iter().enumerate().take(n).skip(1) {
        let end = cpu::now_us() + START_US;
        while !CPUS[i].online.load(Ordering::Acquire) && cpu::now_us() < end {
            core::hint::spin_loop();
        }
        if !CPUS[i].online.load(Ordering::Acquire) {
            crate::kprintln!("[machine] hart {} did not come up", h);
        }
    }
    smp::online()
}

///////////////
// the trap vector: an interrupt, taken only with the tick on, or an
// exception, which is reported
///////////////

// Every register but sp kept on the stack the trap finds, and mepc, then
// the kernel's gp, as the code stopped may have its own, and Rust; then
// all put back, and mret.
global_asm!(
    ".balign 4",
    ".global machine_trap_entry",
    "machine_trap_entry:",
    "addi sp, sp, -256",
    "sd x1, 0(sp)",
    "sd x3, 8(sp)",
    "sd x4, 16(sp)",
    "sd x5, 24(sp)",
    "sd x6, 32(sp)",
    "sd x7, 40(sp)",
    "sd x8, 48(sp)",
    "sd x9, 56(sp)",
    "sd x10, 64(sp)",
    "sd x11, 72(sp)",
    "sd x12, 80(sp)",
    "sd x13, 88(sp)",
    "sd x14, 96(sp)",
    "sd x15, 104(sp)",
    "sd x16, 112(sp)",
    "sd x17, 120(sp)",
    "sd x18, 128(sp)",
    "sd x19, 136(sp)",
    "sd x20, 144(sp)",
    "sd x21, 152(sp)",
    "sd x22, 160(sp)",
    "sd x23, 168(sp)",
    "sd x24, 176(sp)",
    "sd x25, 184(sp)",
    "sd x26, 192(sp)",
    "sd x27, 200(sp)",
    "sd x28, 208(sp)",
    "sd x29, 216(sp)",
    "sd x30, 224(sp)",
    "sd x31, 232(sp)",
    "csrr t0, mepc",
    "sd t0, 240(sp)",
    ".option push",
    ".option norelax",
    "la gp, __global_pointer$",
    ".option pop",
    "csrr a0, mcause",
    "csrr a1, mepc",
    "csrr a2, mtval",
    "mv a3, sp",
    "call machine_trap",
    "ld t0, 240(sp)",
    "csrw mepc, t0",
    "ld x1, 0(sp)",
    "ld x3, 8(sp)",
    "ld x4, 16(sp)",
    "ld x5, 24(sp)",
    "ld x6, 32(sp)",
    "ld x7, 40(sp)",
    "ld x8, 48(sp)",
    "ld x9, 56(sp)",
    "ld x10, 64(sp)",
    "ld x11, 72(sp)",
    "ld x12, 80(sp)",
    "ld x13, 88(sp)",
    "ld x14, 96(sp)",
    "ld x15, 104(sp)",
    "ld x16, 112(sp)",
    "ld x17, 120(sp)",
    "ld x18, 128(sp)",
    "ld x19, 136(sp)",
    "ld x20, 144(sp)",
    "ld x21, 152(sp)",
    "ld x22, 160(sp)",
    "ld x23, 168(sp)",
    "ld x24, 176(sp)",
    "ld x25, 184(sp)",
    "ld x26, 192(sp)",
    "ld x27, 200(sp)",
    "ld x28, 208(sp)",
    "ld x29, 216(sp)",
    "ld x30, 224(sp)",
    "ld x31, 232(sp)",
    "addi sp, sp, 256",
    "mret",
);

unsafe extern "C" {
    static machine_trap_entry: u8;
}

pub(crate) fn install_vectors() {
    // direct mode: every trap to one place
    csrw!("mtvec", core::ptr::addr_of!(machine_trap_entry) as u64);
}

const EXCEPTIONS: [&str; 16] = [
    "instruction address misaligned",
    "instruction access fault",
    "illegal instruction",
    "breakpoint",
    "load address misaligned",
    "load access fault",
    "store/AMO address misaligned",
    "store/AMO access fault",
    "ecall from U",
    "ecall from S",
    "",
    "ecall from M",
    "instruction page fault",
    "load page fault",
    "",
    "store/AMO page fault",
];

/// the trap's frame, as `machine_trap_entry` keeps it: x1, then x3 to x31,
/// a word each, then mepc
#[repr(C)]
struct Frame {
    x1: u64,
    x3_x31: [u64; 29],
    mepc: u64,
}

impl Frame {
    fn x(&mut self, n: usize) -> &mut u64 {
        &mut self.x3_x31[n - 3]
    }
}

#[unsafe(no_mangle)]
extern "C" fn machine_trap(cause: u64, epc: u64, tval: u64, frame: *mut Frame) {
    if cause >> 63 != 0 {
        super::interrupt(cause & 0xff);
        return;
    }
    // SAFETY: the entry's frame, on this stack, for this trap alone
    let f = unsafe { &mut *frame };
    let sp = frame as u64 + 256;
    // An access fault on the first page, a load, a store or a jump: a null
    // pointer, the kernel's hook's to answer (stack::on_null). The
    // program's own stack is s11 (x27), as Imago's RISC-V back end has it
    // (its native/trans_rv64.ins); the C stack, sp, is the machine's. The
    // hook's resume goes in by the frame, as AArch64's by eret: pc where
    // the fault was pushed on the program's stack, a0 and a1 set.
    if matches!(cause, 1 | 5 | 7) {
        let vsp = *f.x(27);
        if let Some(r) = crate::stack::null_check(tval, epc, vsp) {
            let vsp = vsp - 8;
            unsafe { (vsp as *mut u64).write(epc) };
            *f.x(27) = vsp;
            *f.x(10) = r.a0;
            *f.x(11) = r.a1;
            f.mepc = r.pc;
            return;
        }
    }
    let what = EXCEPTIONS.get(cause as usize).copied().filter(|s| !s.is_empty()).unwrap_or("exception");
    crate::kprintln!(
        "\n[machine] cpu {} (hart {}) {}, mcause {:#x}\n  pc {:#x} ra {:#x} sp {:#x} mtval {:#x}",
        super::this_cpu(),
        super::hart_id(),
        what,
        cause,
        epc,
        f.x1,
        sp,
        tval
    );
    cpu::exit(3)
}

///////////////
// running a node, and unwinding it when it exits
///////////////

// call_node(stack_top, f, a0, a1, save) calls f(a0, a1) on stack_top, and
// keeps where to come back to in *save, and at the top of the node's
// stack. exit_node(saved, code) comes back there from anywhere in the
// node, as if f had returned code. The kernel's gp is put back, as the
// node's code may have its own.
global_asm!(
    ".global call_node",
    "call_node:",
    "addi sp, sp, -112",
    "sd ra, 0(sp)",
    "sd s0, 8(sp)",
    "sd s1, 16(sp)",
    "sd s2, 24(sp)",
    "sd s3, 32(sp)",
    "sd s4, 40(sp)",
    "sd s5, 48(sp)",
    "sd s6, 56(sp)",
    "sd s7, 64(sp)",
    "sd s8, 72(sp)",
    "sd s9, 80(sp)",
    "sd s10, 88(sp)",
    "sd s11, 96(sp)",
    "sd sp, 0(a4)",
    // the stack given need not be aligned, the ABI wants 16
    "andi a0, a0, -16",
    "addi a0, a0, -16",
    "sd sp, 0(a0)",
    "mv sp, a0",
    "mv t1, a1",
    "mv a0, a2",
    "mv a1, a3",
    "jalr t1",
    "ld t0, 0(sp)",
    "mv sp, t0",
    "call_node_return:",
    ".option push",
    ".option norelax",
    "la gp, __global_pointer$",
    ".option pop",
    "ld ra, 0(sp)",
    "ld s0, 8(sp)",
    "ld s1, 16(sp)",
    "ld s2, 24(sp)",
    "ld s3, 32(sp)",
    "ld s4, 40(sp)",
    "ld s5, 48(sp)",
    "ld s6, 56(sp)",
    "ld s7, 64(sp)",
    "ld s8, 72(sp)",
    "ld s9, 80(sp)",
    "ld s10, 88(sp)",
    "ld s11, 96(sp)",
    "addi sp, sp, 112",
    "ret",
    ".global exit_node",
    "exit_node:",
    "mv sp, a0",
    "mv a0, a1",
    "j call_node_return",
);

unsafe extern "C" {
    pub fn call_node(stack_top: *mut u8, f: usize, a0: usize, a1: usize, save: *mut u64) -> i64;
    pub fn exit_node(saved: u64, code: i64) -> !;
}
