//! Taking a machine that has no firmware: RISC-V, started with no SBI or
//! UEFI under it, as QEMU's virt machine is with `-bios none` and as
//! Imago's FPGA board is. What UEFI would say, the device tree says
//! (`fdt`), and the rest the machine finds itself.
//!
//! The calls are `boot.rs`'s, in the same order, so a kernel's main is the
//! same but for its entry (`board_entry!`): `start`, `heap`, `read` for its
//! files, `prepare`, and `take`.
//!
//! * The memory: the device tree's, less the image (to `_end`) and the
//!   initrd; the heap is the largest piece left.
//! * The files: the initrd, a ustar tar, is the boot disk: `read("\\x")`
//!   is its file `x`. QEMU's `-initrd` puts it there and says where in the
//!   device tree's /chosen; the board's boot ROM does the same.
//! * The time: the Goldfish RTC, where there is one (QEMU's); with none,
//!   the clock starts at 1970, said, till the kernel is told the time.
//! * Random numbers: no firmware generator, and none in the CPU; the
//!   stream is not seeded, so `cpu::random_fill` says there are none, and
//!   keys are not made, as on any machine with neither.

use crate::fdt::{Fdt, Machine};
use crate::plat;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

pub use crate::heap::{free as heap_free, size as heap_size};
pub(crate) use crate::heap::range as heap_range;

static DTB: AtomicUsize = AtomicUsize::new(0);
/// the initrd where `heap` moved it, beside the image: start and end, 0 if
/// it was not moved
static INITRD_AT: AtomicUsize = AtomicUsize::new(0);
static INITRD_END: AtomicUsize = AtomicUsize::new(0);

/// the initrd, start and end, where it is now
fn initrd() -> Option<(u64, u64)> {
    match INITRD_AT.load(Ordering::Relaxed) {
        0 => machine().initrd,
        s => Some((s as u64, INITRD_END.load(Ordering::Relaxed) as u64)),
    }
}
static MACHINE: spin::Once<Machine> = spin::Once::new();

/// where the device tree is, from the start (`plat`'s `_start`)
pub(crate) fn set_device_tree(at: usize) {
    DTB.store(at, Ordering::Relaxed);
}

/// what the device tree says of the machine, read once
pub fn machine() -> &'static Machine {
    MACHINE.call_once(|| match unsafe { Fdt::at(DTB.load(Ordering::Relaxed)) } {
        Some(fdt) => Machine::read(&fdt),
        None => Machine::default(),
    })
}

/// no ACPI here: 0
pub fn rsdp() -> usize {
    0
}

/// The kernel's main, for a machine with no firmware: what `_start` calls
/// on the boot hart once the BSS is clear, in place of UEFI's `#[entry]`.
/// `main` must not return.
#[macro_export]
macro_rules! board_entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        extern "C" fn machine_kernel_main() -> ! {
            $main()
        }
    };
}

/// The console, the 16550 the device tree names (QEMU virt's if it names
/// none), and a line to say so. Gives 0, as there is no RSDP.
pub fn start(name: &str) -> usize {
    if let Some(u) = machine().uart {
        plat::console_at(u);
    }
    crate::screen::init(true);
    if DTB.load(Ordering::Relaxed) == 0 || machine().memory().is_empty() {
        kprintln!("[{}] booting, {}, with no device tree: QEMU virt's places taken", name, plat::NAME);
    } else {
        kprintln!("[{}] booting, {}", name, plat::NAME);
    }
    0
}

unsafe extern "C" {
    /// the image's end, the linker's (machine-riscv64.x)
    static _end: u8;
}

/// The heap: the largest piece of memory that is not the image's, the
/// device tree's or the initrd's. The initrd is moved down first, to just
/// past the image, where it was put anywhere (QEMU puts it half way up the
/// memory, which would halve the heap). `margin` is the room UEFI's
/// firmware keeps; with none here, it is not kept. Done with no heap, as
/// there is none yet.
pub fn heap(_margin: u64) -> Result<usize, NoHeap> {
    let m = machine();
    let page = |a: u64| a & !4095;
    let page_up = |a: u64| (a + 4095) & !4095;
    let mut image_end = page_up(core::ptr::addr_of!(_end) as u64);
    if let Some((s, e)) = m.initrd {
        if s > image_end && INITRD_AT.load(Ordering::Relaxed) == 0 {
            // the bytes move down, overlapping or not: copy is memmove's
            unsafe { core::ptr::copy(s as *const u8, image_end as *mut u8, (e - s) as usize) };
            INITRD_AT.store(image_end as usize, Ordering::Relaxed);
            INITRD_END.store((image_end + (e - s)) as usize, Ordering::Relaxed);
            kprintln!("[machine] the boot disk, {} KB, moved to {:#x}", (e - s) >> 10, image_end);
        }
    }
    if let Some((_, e)) = initrd() {
        image_end = image_end.max(page_up(e));
    }
    let qemu = [(0x8000_0000u64, 128u64 << 20)];
    let memory = if m.memory().is_empty() { &qemu[..] } else { m.memory() };
    // what is taken: below the image's end, the device tree, the initrd
    let mut taken = [(0u64, image_end), (0, 0), (0, 0)];
    if let Some(fdt) = unsafe { Fdt::at(DTB.load(Ordering::Relaxed)) } {
        let (s, n) = fdt.span();
        taken[1] = (page(s as u64), page_up((s + n) as u64));
    }
    if let Some((s, e)) = initrd() {
        taken[2] = (page(s), page_up(e));
    }
    let mut best = (0u64, 0u64);
    for &(base, size) in memory {
        // each region cut by what is taken, a piece at a time: the largest
        // piece of [lo, hi) that none of taken touches
        let mut cuts = [base, base + size, 0, 0, 0, 0, 0, 0];
        let mut n = 2;
        for &(ts, te) in &taken {
            for c in [ts, te] {
                if c > base && c < base + size {
                    cuts[n] = c;
                    n += 1;
                }
            }
        }
        let cuts = &mut cuts[..n];
        cuts.sort_unstable();
        for w in cuts.windows(2) {
            let (lo, hi) = (w[0], w[1]);
            let free = taken.iter().all(|&(ts, te)| te <= lo || ts >= hi);
            if free && hi - lo > best.1 - best.0 {
                best = (lo, hi);
            }
        }
    }
    let size = (best.1 - best.0) as usize & !4095;
    if size == 0 {
        kprintln!("[machine] no memory for a heap");
        return Err(NoHeap);
    }
    unsafe { crate::heap::init(best.0 as *mut u8, size) };
    kprintln!("[machine] heap {} MB at {:#x}", size >> 20, best.0);
    Ok(size)
}

/// there was no memory for a heap
#[derive(Debug, Clone, Copy)]
pub struct NoHeap;

/// A file of the boot disk, the initrd's tar, by its path as UEFI's are
/// written, `\\imago.img`, or with slashes. None if there is no such file,
/// or no initrd.
pub fn read(path: &str) -> Option<Vec<u8>> {
    let (s, e) = initrd()?;
    let tar = unsafe { core::slice::from_raw_parts(s as *const u8, (e - s) as usize) };
    let want = path.trim_start_matches(['\\', '/']).replace('\\', "/");
    tar_find(tar, &want).map(|b| b.to_vec())
}

/// a file of a ustar tar, by its path ("./" before it or not)
fn tar_find<'a>(tar: &'a [u8], want: &str) -> Option<&'a [u8]> {
    let mut at = 0;
    while at + 512 <= tar.len() {
        let h = &tar[at..at + 512];
        if h.iter().all(|&b| b == 0) {
            return None;
        }
        let field = |r: core::ops::Range<usize>| {
            let f = &h[r];
            core::str::from_utf8(&f[..f.iter().position(|&b| b == 0).unwrap_or(f.len())]).unwrap_or("")
        };
        let size = usize::from_str_radix(field(124..136).trim(), 8).ok()?;
        let name = field(0..100);
        let prefix = if &h[257..262] == b"ustar" { field(345..500) } else { "" };
        let data = at + 512;
        let full = if prefix.is_empty() { alloc::string::String::from(name) } else { alloc::format!("{}/{}", prefix, name) };
        let kind = h[156];
        if (kind == b'0' || kind == 0) && full.trim_start_matches("./") == want {
            return tar.get(data..data + size);
        }
        at = data + size.div_ceil(512) * 512;
    }
    None
}

/// the time of day from the Goldfish RTC, in microseconds since 1970, if
/// there is one
fn rtc_us() -> Option<u64> {
    let base = machine().rtc? as usize;
    unsafe {
        // the low word first, which latches the high
        let lo = ((base) as *const u32).read_volatile() as u64;
        let hi = ((base + 4) as *const u32).read_volatile() as u64;
        Some((hi << 32 | lo) / 1000)
    }
}

/// The time of day, and what the platform wants of the device tree: the
/// clock's rate, the harts, the CLINT and the PLIC.
pub fn prepare() -> plat::Firmware {
    let unix_us = match rtc_us() {
        Some(t) => {
            kprintln!("[machine] the RTC's clock, taken as UTC");
            t
        }
        None => {
            kprintln!("[machine] no clock: the time starts at 1970");
            0
        }
    };
    if plat::hw_random().is_none() {
        kprintln!("[machine] no random numbers: no instruction for them, and no firmware with a generator");
    }
    plat::firmware(machine(), unix_us)
}

/// Take the machine: the trap vector, timers, and every hart, each
/// waiting for a job (`smp::spawn`). Gives how many CPUs run.
///
/// # Safety
/// Once, from the boot hart, after `prepare`.
pub unsafe fn take(fw: plat::Firmware) -> usize {
    let ncpus = plat::take_machine(fw);
    kprintln!("[machine] {} CPU{}, {}", ncpus, if ncpus == 1 { "" } else { "s" }, plat::describe());
    ncpus
}
