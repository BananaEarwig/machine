//! The RISC-V platform, RV64 in machine mode with no firmware under it:
//! QEMU's virt machine started with `-bios none`, and Imago's FPGA board,
//! whose platform processor is machine mode alone (imago's docs/fpga.md).
//! Both have their devices where QEMU's virt does, the device tree saying
//! so: a 16550 as the console, the CLINT for the clock, each hart's timer
//! and its software interrupt (a wake), the PLIC for the devices' lines,
//! and on QEMU the SiFive test device to end the run.
//!
//! Machine mode has no address translation, so there are no page tables of
//! the machine's own and stacks have no guard pages (`paging`). Interrupts
//! wake a hart from `wfi` with mstatus.MIE off, as a pending one enabled in
//! mie does in machine mode, and are taken only for the tick
//! (`cpu::start_tick`), as on the other platforms.

mod start;

use crate::cpu;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

pub use start::{call_node, exit_node};

pub const NAME: &str = "riscv64";

macro_rules! csrr {
    ($r:literal) => {{
        let v: u64;
        unsafe { core::arch::asm!(concat!("csrr {}, ", $r), out(reg) v, options(nomem, nostack, preserves_flags)) };
        v
    }};
}
macro_rules! csrw {
    ($r:literal, $v:expr) => {{
        let v: u64 = $v;
        unsafe { core::arch::asm!(concat!("csrw ", $r, ", {}"), in(reg) v, options(nostack, preserves_flags)) };
    }};
}
macro_rules! csrs {
    ($r:literal, $v:expr) => {{
        let v: u64 = $v;
        unsafe { core::arch::asm!(concat!("csrs ", $r, ", {}"), in(reg) v, options(nostack, preserves_flags)) };
    }};
}
macro_rules! csrc {
    ($r:literal, $v:expr) => {{
        let v: u64 = $v;
        unsafe { core::arch::asm!(concat!("csrc ", $r, ", {}"), in(reg) v, options(nostack, preserves_flags)) };
    }};
}
#[allow(unused_imports)]
pub(crate) use {csrc, csrr, csrs, csrw};

/// mie's and mip's bits: the software interrupt (a wake), the timer, the
/// external line (the PLIC)
const MSIE: u64 = 1 << 3;
const MTIE: u64 = 1 << 7;
const MEIE: u64 = 1 << 11;
/// mstatus.MIE: interrupts taken, not only waking
const MSTATUS_MIE: u64 = 1 << 3;

/// the hart this runs on, as the hardware names it
pub fn hart_id() -> u64 {
    csrr!("mhartid")
}

/// the number of the CPU this runs on, 0 for the boot one, kept in
/// mscratch, which the trap entry leaves be
pub fn this_cpu() -> usize {
    csrr!("mscratch") as usize
}

pub fn set_this_cpu(n: usize) {
    csrw!("mscratch", n as u64);
}

/// A pointer of this CPU's own, for code that is not the kernel's: tp,
/// which code with no thread-local storage, the kernel's, leaves be.
pub fn set_cpu_local(p: u64) {
    unsafe { asm!("mv tp, {}", in(reg) p, options(nomem, nostack, preserves_flags)) };
}

///////////////
// the CLINT: mtime, each hart's mtimecmp and msip
///////////////

static CLINT: AtomicUsize = AtomicUsize::new(0x0200_0000);

fn msip(hart: u64) -> *mut u32 {
    (CLINT.load(Ordering::Relaxed) + 4 * hart as usize) as *mut u32
}

fn mtimecmp(hart: u64) -> *mut u64 {
    (CLINT.load(Ordering::Relaxed) + 0x4000 + 8 * hart as usize) as *mut u64
}

/// the clock's counter, the CLINT's mtime, the same for every hart
pub fn counter() -> u64 {
    unsafe { ((CLINT.load(Ordering::Relaxed) + 0xbff8) as *const u64).read_volatile() }
}

///////////////
// the console, a 16550, where the device tree says, or QEMU virt's
///////////////

static UART: AtomicUsize = AtomicUsize::new(0x1000_0000);
const UART_RBR: usize = 0; // received, read
const UART_THR: usize = 0; // to send, written
const UART_LSR: usize = 5;
const LSR_DR: u8 = 1 << 0;
const LSR_THRE: u8 = 1 << 5;

fn uart_reg(off: usize) -> *mut u8 {
    (UART.load(Ordering::Relaxed) + off) as *mut u8
}

/// The console at `base`, a 16550 with a byte per register, as QEMU's and
/// the board's: nothing to set, as neither has a baud rate to keep.
pub fn console_at(base: u64) {
    UART.store(base as usize, Ordering::Relaxed);
}

pub fn serial_put(b: u8) {
    unsafe {
        while uart_reg(UART_LSR).read_volatile() & LSR_THRE == 0 {
            core::hint::spin_loop();
        }
        uart_reg(UART_THR).write_volatile(b);
    }
}

pub fn serial_get() -> Option<u8> {
    unsafe {
        if uart_reg(UART_LSR).read_volatile() & LSR_DR != 0 {
            Some(uart_reg(UART_RBR).read_volatile())
        } else {
            None
        }
    }
}

/// no PS/2 keyboard here
pub fn set_keyboard_layout(_name: &str) -> bool {
    false
}

///////////////
// random numbers: none from the CPU (no Zkr here)
///////////////

pub fn hw_random() -> Option<u64> {
    None
}

///////////////
// the caches: code written as data is fetched after fence.i, on this hart;
// another fetches it after its own, which `idle` does each time it is
// woken, and a job is given a CPU by a wake (`smp::spawn`)
///////////////

pub fn flush_icache(_addr: usize, len: usize) {
    if len != 0 {
        unsafe { asm!("fence.i", options(nostack, preserves_flags)) };
    }
}

///////////////
// sleeping and waking: wfi wakes for a pending interrupt enabled in mie,
// with mstatus.MIE off; a wake is the software interrupt (msip), a time
// the timer's (mtimecmp)
///////////////

/// each CPU's tick, in counts, 0 if it takes none
static PERIOD: [AtomicU64; crate::smp::MAX_CPUS] = [const { AtomicU64::new(0) }; crate::smp::MAX_CPUS];

fn halt() {
    unsafe { asm!("fence", "wfi", options(nomem, nostack, preserves_flags)) };
}

/// what woke this hart is put down: its msip, the PLIC's lines claimed and
/// completed (their drivers look at their queues, as a wake asks), and code
/// another hart wrote is fetched fresh
fn ack_all() {
    let h = hart_id();
    unsafe { msip(h).write_volatile(0) };
    plic_ack_all(h);
    unsafe { asm!("fence.i", options(nostack, preserves_flags)) };
}

fn ticks(us: u64) -> u64 {
    ((us as u128 * cpu::counter_hz() as u128 / 1_000_000) as u64).max(1)
}

/// the timer at `at`, its interrupt enabled to wake; or put off for ever
fn timer_at(at: u64) {
    unsafe { mtimecmp(hart_id()).write_volatile(at) };
    csrs!("mie", MTIE);
}

fn timer_off() {
    csrc!("mie", MTIE);
    unsafe { mtimecmp(hart_id()).write_volatile(u64::MAX) };
}

pub fn sleep_us(us: u64) {
    let end = cpu::now_us() + us.max(1);
    if cpu::ticking() {
        // the tick wakes it, each period, and is taken
        while cpu::now_us() < end {
            halt();
        }
        return;
    }
    loop {
        let now = cpu::now_us();
        if now >= end {
            break;
        }
        let left = end - now;
        if left < 20 {
            core::hint::spin_loop();
            continue;
        }
        timer_at(counter() + ticks(left));
        halt();
        timer_off();
        ack_all();
    }
}

pub fn nap_us(us: u64) {
    if cpu::ticking() {
        halt();
        return;
    }
    timer_at(counter() + ticks(us));
    halt();
    timer_off();
    ack_all();
}

/// asleep till woken: a wake, a device, or the tick
pub fn idle() {
    halt();
    if !cpu::ticking() {
        ack_all();
    } else {
        unsafe { asm!("fence.i", options(nostack, preserves_flags)) };
    }
}

pub fn wake(hart: u64) {
    // what it is woken to see is seen before it is woken
    unsafe {
        asm!("fence rw, rw", options(nostack, preserves_flags));
        msip(hart).write_volatile(1);
    }
}

/// The tick on this CPU, every `period_us`: its timer's interrupt taken
/// from now on (mstatus.MIE), and a wake's, which the trap puts down.
pub fn start_tick(period_us: u64) {
    let n = this_cpu();
    let p = ticks(period_us);
    PERIOD[n].store(p, Ordering::Relaxed);
    timer_at(counter() + p);
    csrs!("mie", MSIE);
    csrs!("mstatus", MSTATUS_MIE);
}

/// An interrupt taken (only with the tick on): the timer's, the next
/// period set and the kernel's handler called; a wake's or a device's,
/// put down, as `idle` would.
pub(crate) fn interrupt(cause: u64) {
    match cause {
        7 => {
            let n = this_cpu();
            let p = PERIOD[n].load(Ordering::Relaxed);
            if p == 0 {
                timer_off();
                return;
            }
            let h = hart_id();
            let next = unsafe { mtimecmp(h).read_volatile() } + p;
            let now = counter();
            unsafe { mtimecmp(h).write_volatile(if next > now { next } else { now + p }) };
            cpu::tick();
        }
        3 => unsafe { msip(hart_id()).write_volatile(0) },
        11 => plic_ack_all(hart_id()),
        _ => {}
    }
}

///////////////
// the PLIC: the devices' lines, each routed to one hart's machine-mode
// context, which is 2 * hart on QEMU's virt machine (its supervisor's
// between) and on the board
///////////////

static PLIC: AtomicUsize = AtomicUsize::new(0);
/// the harts there are, for routing a line away from all but one
static HARTS: AtomicUsize = AtomicUsize::new(1);

fn context(hart: u64) -> usize {
    2 * hart as usize
}

fn plic_reg(off: usize) -> *mut u32 {
    (PLIC.load(Ordering::Relaxed) + off) as *mut u32
}

fn plic_ack_all(hart: u64) {
    if PLIC.load(Ordering::Relaxed) == 0 {
        return;
    }
    let claim = plic_reg(0x20_0004 + 0x1000 * context(hart));
    unsafe {
        loop {
            let id = claim.read_volatile();
            if id == 0 {
                break;
            }
            claim.write_volatile(id);
        }
    }
}

fn plic_enable(intid: u32, hart: u64, on: bool) {
    let reg = plic_reg(0x2000 + 0x80 * context(hart) + 4 * (intid as usize / 32));
    let bit = 1u32 << (intid % 32);
    unsafe {
        let v = reg.read_volatile();
        reg.write_volatile(if on { v | bit } else { v & !bit });
    }
}

/// A device's line, `intid`, raised to wake `hart`: its priority above the
/// threshold, routed there alone, and the hart's external interrupt
/// enabled to wake it.
pub fn line_enable(intid: u32, hart: u64) {
    if PLIC.load(Ordering::Relaxed) == 0 || intid == 0 {
        return;
    }
    unsafe { plic_reg(4 * intid as usize).write_volatile(1) };
    line_route(intid, hart);
}

pub fn line_route(intid: u32, hart: u64) {
    if PLIC.load(Ordering::Relaxed) == 0 || intid == 0 {
        return;
    }
    for h in 0..HARTS.load(Ordering::Relaxed) as u64 {
        plic_enable(intid, h, h == hart);
    }
}

/// no MSIs; PCI's lines are not known here (no ACPI): a device is polled
pub fn msi_message(_hart: u64) -> Option<(u64, u32)> {
    None
}

pub unsafe fn msi_route(_entry: usize, _hart: u64) {}

pub fn pci_line(_f: &crate::pci::Function) -> Option<u32> {
    None
}

///////////////
// the way out: the SiFive test device, which ends QEMU with the code; with
// none, the hart stops
///////////////

static FINISHER: AtomicUsize = AtomicUsize::new(0);

pub fn exit(code: i32) -> ! {
    // before prepare() has read the device tree (a fault at the start, a
    // panic): read it now, which needs no heap
    let mut f = FINISHER.load(Ordering::Relaxed);
    if f == 0 {
        f = crate::boot::machine().finisher.unwrap_or(0) as usize;
    }
    if f != 0 {
        // 0x5555 a pass; otherwise 0x3333, the code above it, which QEMU
        // exits with
        let v: u32 = if code == 0 { 0x5555 } else { ((code as u32 & 0xffff) << 16) | 0x3333 };
        unsafe { (f as *mut u32).write_volatile(v) };
    }
    halt_forever()
}

pub fn halt_forever() -> ! {
    csrc!("mstatus", MSTATUS_MIE);
    csrw!("mie", 0);
    loop {
        unsafe { asm!("wfi", options(nomem, nostack)) };
    }
}

///////////////
// page tables: none in machine mode
///////////////

pub mod paging {
    /// why stacks have no guard pages (`stack::init`)
    pub const NO_GUARDS: &str = "machine mode, which has no page tables, so stacks have no guard pages";

    /// No tables of the machine's own: machine mode does not translate.
    ///
    /// # Safety
    /// None needed: nothing is done.
    pub unsafe fn own_tables(_lo: u64, _hi: u64) -> bool {
        false
    }

    /// no page can be taken out of a map there is not
    pub fn set_present(_addr: usize, _present: bool) -> bool {
        false
    }
}

///////////////
// taking the machine
///////////////

/// what the device tree said, for taking the machine
pub struct Firmware {
    /// the harts, the boot one first
    harts: Vec<u64>,
    timebase: u64,
}

static PLIC_SEEN: AtomicBool = AtomicBool::new(false);

/// From the device tree: the clock's rate and the devices' places, the
/// harts. `unix_us` is the time the clock starts from.
pub fn firmware(m: &crate::fdt::Machine, unix_us: u64) -> Firmware {
    if let Some(c) = m.clint {
        CLINT.store(c as usize, Ordering::Relaxed);
    }
    if let Some(p) = m.plic {
        PLIC.store(p as usize, Ordering::Relaxed);
        PLIC_SEEN.store(true, Ordering::Relaxed);
    }
    if let Some(f) = m.finisher {
        FINISHER.store(f as usize, Ordering::Relaxed);
    }
    let timebase = if m.timebase != 0 { m.timebase } else { 10_000_000 };
    cpu::clock_init(timebase, counter(), unix_us);
    let me = hart_id();
    let mut harts: Vec<u64> = m.harts().iter().copied().filter(|&h| h != me).collect();
    harts.insert(0, me);
    harts.truncate(crate::smp::MAX_CPUS);
    Firmware { harts, timebase }
}

/// The trap vector, the timer's and the wakes' interrupts to wake, the
/// PLIC's threshold, and the other harts started. Returns how many CPUs
/// run.
pub unsafe fn take_machine(fw: Firmware) -> usize {
    csrc!("mstatus", MSTATUS_MIE);
    set_this_cpu(0);
    start::install_vectors();
    crate::stack::init();
    crate::smp::boot_cpu(hart_id());
    HARTS.store(fw.harts.iter().copied().max().unwrap_or(0) as usize + 1, Ordering::Relaxed);
    start::init_hart();
    cpu::use_timer();
    let _ = fw.timebase;
    start::start_cpus(&fw.harts)
}

pub fn describe() -> String {
    alloc::format!(
        "machine mode, CLINT timer {} MHz, {}",
        cpu::counter_hz() / 1_000_000,
        if PLIC_SEEN.load(Ordering::Relaxed) { "PLIC" } else { "no PLIC" }
    )
}

/// what start::init_hart does for every hart: its timer off, its wake
/// enabled to wake it, the PLIC's threshold 0 for its context
pub(crate) fn hart_devices() {
    let h = hart_id();
    timer_off();
    unsafe { msip(h).write_volatile(0) };
    csrw!("mie", MSIE | MEIE);
    if PLIC.load(Ordering::Relaxed) != 0 {
        unsafe { plic_reg(0x20_0000 + 0x1000 * context(h)).write_volatile(0) };
    }
}
