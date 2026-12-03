//! A kernel that tries machine on RISC-V with no firmware, under QEMU's
//! virt machine: each part a kernel leans on, checked, a line each, and
//! QEMU's exit code the answer (0 all held, 1 one did not, 101 a panic,
//! machine's, 3 a fault it reported). run.sh starts
//! it, with a boot disk (an initrd) holding hello.txt.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use machine::{cpu, kprintln, smp, stack};

machine::board_entry!(main);

static FAILED: AtomicUsize = AtomicUsize::new(0);

fn check(what: &str, ok: bool) {
    kprintln!("[test] {}: {}", what, if ok { "ok" } else { "FAILED" });
    if !ok {
        FAILED.fetch_add(1, Ordering::Relaxed);
    }
}

static TICKS: AtomicU64 = AtomicU64::new(0);

fn tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
}

static STARTED: AtomicUsize = AtomicUsize::new(0);
static DONE: [AtomicUsize; smp::MAX_CPUS] = [const { AtomicUsize::new(usize::MAX) }; smp::MAX_CPUS];

// code run on a stack of its own (smp::call_on), as a kernel runs a
// program: it unwinds back from deep inside
machine::guest! {
    fn deep(n: usize, code: usize) -> i64 {
        if n == 0 {
            smp::unwind(code as i64)
        }
        deep(n - 1, code) + 1
    }
}

/// the program's own stack, for the null pointer's resume (s11)
static mut PROGRAM_STACK: [u64; 64] = [0; 64];

machine::guest! {
    // a program that reads a null pointer, its stack in s11 as Imago's
    // RISC-V back end keeps it
    fn reads_null(_a: usize, _b: usize) -> i64 {
        let top = core::ptr::addr_of_mut!(PROGRAM_STACK) as u64 + 64 * 8;
        let v: u64;
        unsafe {
            core::arch::asm!("mv s11, {top}", "ld {v}, 0(zero)", top = in(reg) top, v = out(reg) v, out("s11") _);
        }
        v as i64
    }
    // where the hook sends it: a0 the hook's
    fn null_landed(code: usize, _b: usize) -> i64 {
        smp::unwind(code as i64)
    }
}

static NULL_AT: AtomicU64 = AtomicU64::new(u64::MAX);
static NULL_SP: AtomicU64 = AtomicU64::new(0);

fn on_null(addr: u64, _pc: u64, sp: u64) -> Option<stack::Resume> {
    NULL_AT.store(addr, Ordering::Relaxed);
    NULL_SP.store(sp, Ordering::Relaxed);
    Some(stack::Resume { pc: null_landed as *const () as usize as u64, a0: 77, a1: 0 })
}

fn main() -> ! {
    // floating point before anything else: built for riscv64gc, the FPU's
    // own instructions, which trap unless _start turned it on
    let x = core::hint::black_box(1.5f64);
    let fp = core::hint::black_box(x * 2.0 + 0.25);
    machine::boot::start("test");
    check("floating point from the start", fp == 3.25);
    let m = machine::boot::machine();
    check("the device tree: memory, harts, timebase, CLINT, PLIC", !m.memory().is_empty() && !m.harts().is_empty() && m.timebase != 0 && m.clint.is_some() && m.plic.is_some());
    let heap = machine::boot::heap(0).unwrap_or(0);
    // most of the memory: not cut in two by the boot disk or the tree
    let memory: u64 = m.memory().iter().map(|r| r.1).sum();
    check("a heap of most of the memory", heap as u64 > memory / 4 * 3);
    let v: alloc::vec::Vec<u64> = (0..100_000).collect();
    check("the heap holds a vector", v.iter().sum::<u64>() == 99_999 * 100_000 / 2);
    drop(v);
    let hello = machine::boot::read("\\hello.txt");
    check("a file of the boot disk, by UEFI's way of naming it", hello.as_deref() == Some(b"hello from the initrd\n".as_slice()));
    check("a file not there", machine::boot::read("\\nothing.txt").is_none());
    let fw = machine::boot::prepare();
    // after 2020: QEMU's RTC is the host's clock
    check("the time of day, from the RTC", cpu::now_us() > 1_577_836_800_000_000);
    let ncpus = unsafe { machine::boot::take(fw) };
    check("every hart up", ncpus == m.harts().len() && smp::online() == ncpus);

    // the clock goes, and a sleep is as long as asked, asleep
    let t0 = cpu::now_us();
    cpu::sleep_us(100_000);
    let slept = cpu::now_us() - t0;
    check("a sleep of 100 ms", (100_000..150_000).contains(&slept));

    // a job on each other hart, each woken from wfi to run it. spawn
    // gives a job to any CPU free, so each job holds its CPU till all have
    // started: then each spawn finds another, and every hart runs one.
    let others = smp::cpus() - 1;
    let mut given = 0;
    for _ in 0..others {
        let job = Box::new(move || {
            let me = smp::this_cpu();
            DONE[me].store(me, Ordering::Release);
            STARTED.fetch_add(1, Ordering::AcqRel);
            let end = cpu::now_us() + 1_000_000;
            while STARTED.load(Ordering::Acquire) < others && cpu::now_us() < end {
                cpu::nap_us(100);
            }
        });
        if smp::spawn(job).is_some() {
            given += 1;
        }
    }
    let end = cpu::now_us() + 2_000_000;
    while (1..smp::cpus()).any(|n| smp::busy(n)) && cpu::now_us() < end {
        cpu::nap_us(1000);
    }
    check("a job given to each hart, and run there, knowing its number", given == others && (1..smp::cpus()).all(|n| DONE[n].load(Ordering::Acquire) == n));

    // code on a stack of its own, unwound from deep inside
    let s = stack::Stack::new(64 << 10);
    let r = unsafe { smp::call_on(s.top(), deep as *const () as usize, 100, 42) };
    check("a node unwound from 100 calls deep", r == 42);

    // a null pointer read: the hook's resume, back to call_on
    stack::on_null(on_null);
    let r = unsafe { smp::call_on(s.top(), reads_null as *const () as usize, 0, 0) };
    let program_top = core::ptr::addr_of_mut!(PROGRAM_STACK) as u64 + 64 * 8;
    check("a null pointer read, resumed by the hook", r == 77 && NULL_AT.load(Ordering::Relaxed) == 0 && NULL_SP.load(Ordering::Relaxed) == program_top);
    drop(s);

    // the tick, taken in the middle of code that never waits
    cpu::start_tick(1000, tick);
    let end = cpu::now_us() + 50_000;
    let mut spins = 0u64;
    while cpu::now_us() < end {
        spins = spins.wrapping_add(1);
        core::hint::black_box(spins);
    }
    let ticks = TICKS.load(Ordering::Relaxed);
    kprintln!("[test] {} ticks in 50 ms", ticks);
    check("the tick, every millisecond, mid-code", (30..=70).contains(&ticks));
    // and a sleep with the tick on
    let t0 = cpu::now_us();
    cpu::sleep_us(20_000);
    let slept = cpu::now_us() - t0;
    check("a sleep of 20 ms with the tick on", (20_000..40_000).contains(&slept));

    let failed = FAILED.load(Ordering::Relaxed);
    if failed == 0 {
        kprintln!("[test] all held");
        cpu::exit(0)
    }
    kprintln!("[test] {} did not hold", failed);
    cpu::exit(1)
}
