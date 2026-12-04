//! What every platform has, made of what its own `plat` module gives: the
//! console, the clock, random numbers and the way out.

use crate::plat;
use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

///////////////
// the console, the platform's serial port
///////////////

/// one CPU at a time on the serial port
static CONSOLE: spin::Mutex<()> = spin::Mutex::new(());

/// what a terminal is sent, a line end is a return as well, as a tty does
pub fn console_write(bytes: &[u8]) {
    let _g = CONSOLE.lock();
    crate::screen::write(bytes);
    for &b in bytes {
        if b == b'\n' {
            plat::serial_put(b'\r');
        }
        plat::serial_put(b);
    }
}

/// a byte typed, if there is one, never waits
/// The keyboard's layout, by name, us, uk, de and so on, for a machine's
/// own keyboard, the PS/2 one on x86_64; false if it has none, or the name
/// is not one.
pub fn set_keyboard_layout(name: &str) -> bool {
    plat::set_keyboard_layout(name)
}

pub fn serial_get() -> Option<u8> {
    plat::serial_get()
}

pub struct Console;

/// what writes under the lock already held
struct Locked;

impl fmt::Write for Locked {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        crate::screen::write(s.as_bytes());
        for &b in s.as_bytes() {
            if b == b'\n' {
                plat::serial_put(b'\r');
            }
            plat::serial_put(b);
        }
        Ok(())
    }
}

/// a whole message, its line end with it, with no other CPU's in it
pub fn console_print(args: fmt::Arguments) {
    use fmt::Write;
    let _g = CONSOLE.lock();
    let _ = Locked.write_fmt(args);
    let _ = Locked.write_str("\n");
}

impl fmt::Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        console_write(s.as_bytes());
        Ok(())
    }
}

#[macro_export]
macro_rules! kprintln {
    ($($t:tt)*) => {{
        $crate::cpu::console_print(format_args!($($t)*));
    }};
}

///////////////
// the clock, the platform's counter, which runs at the same rate on every
// CPU, the TSC or the generic timer's
///////////////

static COUNTER_HZ: AtomicU64 = AtomicU64::new(1_000_000_000);
static COUNTER_AT_BOOT: AtomicU64 = AtomicU64::new(0);
static US_AT_BOOT: AtomicU64 = AtomicU64::new(0);

/// the counter's rate, and the time of day it starts from, in microseconds
/// since 1970
pub fn clock_init(hz: u64, at: u64, unix_us: u64) {
    let hz = hz.max(1);
    COUNTER_HZ.store(hz, Ordering::Relaxed);
    US_PER_COUNT.store((((1u128 << US_SHIFT) * 1_000_000) / hz as u128) as u64, Ordering::Relaxed);
    COUNTER_AT_BOOT.store(at, Ordering::Relaxed);
    US_AT_BOOT.store(unix_us, Ordering::Relaxed);
}

/// A count's microseconds as a fixed-point fraction, US_SHIFT bits below the
/// point, so the clock is a multiply and a shift: a 128-bit division, done
/// at each reading till 4 December, is a loop in software on a CPU with no
/// divider for it (RISC-V's RV64M divides 64 bits), and was the most of what
/// each of the FPGA board's platform calls cost after its tick. 40 bits keep
/// the error below 1 in 10^10 for any counter from 1 MHz to 10 GHz: under a
/// millisecond in three years.
const US_SHIFT: u32 = 40;
static US_PER_COUNT: AtomicU64 = AtomicU64::new(1 << (US_SHIFT - 10));

pub fn counter_hz() -> u64 {
    COUNTER_HZ.load(Ordering::Relaxed)
}

/// microseconds since 1970
pub fn now_us() -> u64 {
    let ticks = plat::counter().wrapping_sub(COUNTER_AT_BOOT.load(Ordering::Relaxed));
    US_AT_BOOT.load(Ordering::Relaxed) + ((ticks as u128 * US_PER_COUNT.load(Ordering::Relaxed) as u128) >> US_SHIFT) as u64
}

static TIMER: AtomicBool = AtomicBool::new(false);

/// the timer interrupt is set up, a sleep can halt
pub fn use_timer() {
    TIMER.store(true, Ordering::Release);
}

/// wait, spinning, for the short waits of starting the CPUs
pub fn spin_us(us: u64) {
    let end = now_us() + us;
    while now_us() < end {
        core::hint::spin_loop();
    }
}

/// wait, halted till the timer goes off, the CPU is idle
pub fn sleep_us(us: u64) {
    if TIMER.load(Ordering::Acquire) {
        plat::sleep_us(us);
    } else {
        spin_us(us.max(1));
    }
}

/// Sleep at most this long, or till another CPU wakes this one: for a
/// wait that is to end at a wake as well as at a time. Without the timer,
/// a short spin.
pub fn nap_us(us: u64) {
    if TIMER.load(Ordering::Acquire) {
        plat::nap_us(us);
    } else {
        spin_us(us.clamp(1, 1000));
    }
}

///////////////
// the tick: a periodic interrupt on a CPU, for a kernel that wants code
// run in the middle of whatever that CPU runs
///////////////

static TICK: AtomicU64 = AtomicU64::new(0);

/// Take an interrupt every `period_us` on this CPU, from now on, and call
/// `handler` in it: interrupts are on from here, on this CPU only, and it
/// sleeps till the next tick or a wake, not on a timer of its own. The
/// handler runs in the middle of anything this CPU does, kernel and guest
/// code alike, on a stack of its own on x86_64 and on the one it finds on
/// AArch64: it must not allocate, nor wait for a lock the code it
/// interrupted may hold; `try_lock`, and skip a tick, instead. One handler
/// for every CPU that ticks.
pub fn start_tick(period_us: u64, handler: fn()) {
    TICK.store(handler as usize as u64, Ordering::Release);
    crate::smp::CPUS[crate::smp::this_cpu()].ticking.store(true, Ordering::Release);
    plat::start_tick(period_us.max(10));
}

/// does this CPU take the tick ?
pub fn ticking() -> bool {
    crate::smp::CPUS[crate::smp::this_cpu()].ticking.load(Ordering::Acquire)
}

/// the platform's interrupt, at a tick: the kernel's handler
pub(crate) fn tick() {
    let h = TICK.load(Ordering::Acquire);
    if h != 0 {
        let f: fn() = unsafe { core::mem::transmute(h as usize) };
        f();
    }
}

/// wake CPU n, if it naps or idles
pub fn wake(n: usize) {
    if n < crate::smp::cpus() {
        plat::wake(crate::smp::CPUS[n].hw_id.load(Ordering::Relaxed));
    }
}

/// days since 1970 of a date, Howard Hinnant's days_from_civil
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

///////////////
// random bytes
///////////////

// Where the CPU has a random number instruction (RDRAND, RNDR), its
// numbers. Where it has none (a Raspberry Pi 4's Cortex-A72; QEMU's
// AArch64 on a Mac), ChaCha20 keyed by what the firmware's generator
// gave at boot (boot::prepare), its key made again from its own output
// after each use, so what it gave cannot be worked back from what comes
// after. With neither, there is nothing that cannot be guessed: random_fill
// says so, and keys are not made (docs/vpx.md, call 21). Before 27
// October that case was a xorshift of the counter, which said it had
// numbers.

struct Stream {
    key: [u8; 32],
    blocks: u64,
}

static STREAM_LOCK: AtomicBool = AtomicBool::new(false);
static mut STREAM: Stream = Stream { key: [0; 32], blocks: 0 };
static SEEDED: AtomicBool = AtomicBool::new(false);

fn stream_take() {
    while STREAM_LOCK.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        core::hint::spin_loop();
    }
}

fn stream_give() {
    STREAM_LOCK.store(false, Ordering::Release);
}

/// Mix seed bytes into the stream's key: the firmware's generator's, 32 of
/// them (boot::prepare). sure says they cannot be guessed, so the stream may
/// make keys from then on.
pub fn seed_bytes(seed: &[u8], sure: bool) {
    stream_take();
    // SAFETY: STREAM is only touched with STREAM_LOCK held
    let st = unsafe { &mut *core::ptr::addr_of_mut!(STREAM) };
    for (i, b) in seed.iter().enumerate() {
        st.key[i % 32] ^= *b;
    }
    stream_give();
    if sure && !seed.is_empty() {
        SEEDED.store(true, Ordering::Release);
    }
}

/// A seed of 64 bits, mixed in: not enough to make keys from alone.
pub fn seed(s: u64) {
    seed_bytes(&s.to_le_bytes(), false);
}

/// The stream's next bytes into buf: a block for each 32 bytes wanted, the
/// key made again from the first 32 of each, the rest given.
fn stream_fill(buf: &mut [u8]) {
    stream_take();
    // SAFETY: STREAM is only touched with STREAM_LOCK held
    let st = unsafe { &mut *core::ptr::addr_of_mut!(STREAM) };
    let mut at = 0;
    while at < buf.len() {
        // the counter, in the nonce: never the same block twice for a key
        let mut nonce = [0u8; 12];
        nonce[..8].copy_from_slice(&st.blocks.to_le_bytes());
        st.blocks = st.blocks.wrapping_add(1);
        let b = crate::chacha::chacha20_block(&st.key, 0, &nonce);
        st.key.copy_from_slice(&b[..32]);
        let n = (buf.len() - at).min(32);
        buf[at..at + n].copy_from_slice(&b[32..32 + n]);
        at += n;
    }
    stream_give();
}

/// buf filled with random bytes that cannot be guessed, for keys, secrets,
/// nonces and ids: false if there are none here (no random number
/// instruction, and the firmware gave no seed), and then buf is not to be
/// used.
pub fn random_fill(buf: &mut [u8]) -> bool {
    let mut at = 0;
    while at < buf.len() {
        let Some(v) = plat::hw_random() else { break };
        let n = (buf.len() - at).min(8);
        buf[at..at + n].copy_from_slice(&v.to_le_bytes()[..n]);
        at += n;
    }
    if at == buf.len() {
        return true;
    }
    // the instruction gave out, or there is none: the stream, if seeded
    if !SEEDED.load(Ordering::Acquire) {
        return false;
    }
    stream_fill(&mut buf[at..]);
    true
}

/// A number that varies, for what needs one to differ but not to be
/// unguessable (a disk's id, TCP's first sequence numbers): from
/// random_fill, or the stream with the counter mixed in where it has none.
pub fn random_u64() -> u64 {
    let mut b = [0u8; 8];
    if random_fill(&mut b) {
        return u64::from_le_bytes(b);
    }
    seed(plat::counter());
    stream_fill(&mut b);
    u64::from_le_bytes(b)
}

///////////////
// the way out
///////////////

pub fn exit(code: i32) -> ! {
    plat::exit(code)
}
