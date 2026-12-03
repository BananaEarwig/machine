//! The flattened device tree: what a machine with no firmware is told of
//! itself at start, by QEMU (its address in a1) or a board's boot ROM. Only
//! read, never changed, and with no heap, as it is read before there is
//! one (`boot`, `board.rs`): each node walked with its path and its
//! properties, and what a kernel's boot wants of it found by
//! `Machine::read`.
//!
//! The format is the Devicetree Specification's, version 17: a header, a
//! structure block of tokens (a node begun, a property, a node ended), and
//! a block of property names. All numbers in it are big-endian.

const MAGIC: u32 = 0xd00d_feed;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
const END: u32 = 9;

/// how deep nodes may be, and how long a path; a tree past either is
/// walked as far as it fits
const DEPTH: usize = 16;
const PATH: usize = 256;

fn as_str(p: &[u8]) -> &str {
    core::str::from_utf8(p).unwrap_or("")
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// the number of `cells` cells (1 or 2) at `at` of v
fn cells(v: &[u8], at: usize, cells: u32) -> Option<u64> {
    match cells {
        1 => be32(v, at).map(|x| x as u64),
        2 => Some((be32(v, at)? as u64) << 32 | be32(v, at + 4)? as u64),
        _ => None,
    }
}

/// a device tree, its bytes
pub struct Fdt<'a> {
    bytes: &'a [u8],
    structs: usize,
    strings: usize,
}

/// what the walk gives, in order
pub enum Event<'a, 'p> {
    /// a node begun, its path ("/" for the root, "/soc/serial@10000000")
    Begin(&'p str),
    /// a property of the node last begun
    Prop(&'a str, &'a [u8]),
    /// the node last begun, ended, its path again
    End(&'p str),
}

/// a property's value as a string, its NUL dropped
pub fn str_of(v: &[u8]) -> &str {
    let v = v.split(|&b| b == 0).next().unwrap_or(&[]);
    core::str::from_utf8(v).unwrap_or("")
}

/// a property's value as one number, of 1 or 2 cells
pub fn num_of(v: &[u8]) -> u64 {
    match v.len() {
        4 => cells(v, 0, 1).unwrap_or(0),
        8 => cells(v, 0, 2).unwrap_or(0),
        _ => 0,
    }
}

/// does a compatible property's list name any of these ?
fn compatible(v: &[u8], any: &[&str]) -> bool {
    v.split(|&b| b == 0).filter_map(|s| core::str::from_utf8(s).ok()).any(|s| any.contains(&s))
}

impl<'a> Fdt<'a> {
    /// The tree at `ptr`, if there is one there: its header checked, its
    /// size taken from it.
    ///
    /// # Safety
    /// `ptr` must be readable for the tree's size, which the header says.
    pub unsafe fn at(ptr: usize) -> Option<Fdt<'a>> {
        if ptr == 0 || ptr % 4 != 0 {
            return None;
        }
        let head = core::slice::from_raw_parts(ptr as *const u8, 40);
        if be32(head, 0)? != MAGIC {
            return None;
        }
        let size = be32(head, 4)? as usize;
        Fdt::new(core::slice::from_raw_parts(ptr as *const u8, size))
    }

    /// the tree in these bytes, if they are one
    pub fn new(bytes: &'a [u8]) -> Option<Fdt<'a>> {
        if be32(bytes, 0)? != MAGIC || (be32(bytes, 4)? as usize) > bytes.len() || be32(bytes, 20)? < 16 {
            return None;
        }
        Some(Fdt { bytes, structs: be32(bytes, 8)? as usize, strings: be32(bytes, 12)? as usize })
    }

    /// the tree's bytes, its start and its size
    pub fn span(&self) -> (usize, usize) {
        (self.bytes.as_ptr() as usize, self.bytes.len())
    }

    fn name_at(&self, off: u32) -> &'a str {
        let s = &self.bytes[(self.strings + off as usize).min(self.bytes.len())..];
        let n = s.iter().position(|&b| b == 0).unwrap_or(s.len());
        core::str::from_utf8(&s[..n]).unwrap_or("")
    }

    /// Every node and property, in order. A tree that is not well formed,
    /// or deeper or longer of path than there is room for, is walked as
    /// far as it is.
    pub fn walk(&self, mut f: impl FnMut(Event<'a, '_>)) {
        let b = self.bytes;
        let mut at = self.structs;
        let mut path = [0u8; PATH];
        let mut len = 0usize;
        // where each open node's name begins in path
        let mut starts = [0usize; DEPTH];
        let mut depth = 0usize;
        loop {
            let Some(tok) = be32(b, at) else { return };
            at += 4;
            match tok {
                BEGIN_NODE => {
                    let rest = &b[at.min(b.len())..];
                    let n = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
                    let name = &rest[..n];
                    at += (n + 1 + 3) & !3;
                    if depth == DEPTH || len + 1 + n > PATH {
                        return;
                    }
                    starts[depth] = len;
                    if depth > 0 {
                        path[len] = b'/';
                        path[len + 1..len + 1 + n].copy_from_slice(name);
                        len += 1 + n;
                    }
                    depth += 1;
                    f(Event::Begin(if len == 0 { "/" } else { as_str(&path[..len]) }));
                }
                PROP => {
                    let (Some(n), Some(off)) = (be32(b, at), be32(b, at + 4)) else { return };
                    at += 8;
                    let Some(value) = b.get(at..at + n as usize) else { return };
                    at += (n as usize + 3) & !3;
                    if depth > 0 {
                        f(Event::Prop(self.name_at(off), value));
                    }
                }
                END_NODE => {
                    if depth == 0 {
                        return;
                    }
                    f(Event::End(if len == 0 { "/" } else { as_str(&path[..len]) }));
                    depth -= 1;
                    len = starts[depth];
                }
                NOP => {}
                END => return,
                _ => return,
            }
        }
    }
}

/// the most memory regions, and devices of a kind, kept
const REGIONS: usize = 8;
/// the most harts kept, machine's CPUs
pub const HARTS: usize = 64;

/// What a kernel's boot wants of the tree, found in one walk, with no heap.
#[derive(Clone, Copy, Debug)]
pub struct Machine {
    memory: [(u64, u64); REGIONS],
    regions: usize,
    harts: [u64; HARTS],
    nharts: usize,
    /// the initrd, where the loader put it: start and end
    pub initrd: Option<(u64, u64)>,
    /// the console, a 16550: the one /chosen's stdout-path names, else the
    /// first
    pub uart: Option<u64>,
    /// the counter's rate, /cpus' timebase-frequency
    pub timebase: u64,
    /// the CLINT, the PLIC, the test device that ends QEMU, the RTC
    pub clint: Option<u64>,
    pub plic: Option<u64>,
    pub finisher: Option<u64>,
    pub rtc: Option<u64>,
}

impl Default for Machine {
    fn default() -> Machine {
        Machine {
            memory: [(0, 0); REGIONS],
            regions: 0,
            harts: [0; HARTS],
            nharts: 0,
            initrd: None,
            uart: None,
            timebase: 0,
            clint: None,
            plic: None,
            finisher: None,
            rtc: None,
        }
    }
}

/// what is known of an open node, as its properties come: those that say
/// what it is, its reg, and the cells its children's reg takes
#[derive(Clone, Copy)]
struct Node<'a> {
    cells: (u32, u32),
    compatible: &'a [u8],
    device_type: &'a [u8],
    status: &'a [u8],
    reg: &'a [u8],
}

const EMPTY: Node = Node { cells: (2, 1), compatible: &[], device_type: &[], status: &[], reg: &[] };

impl Machine {
    /// the memory, base and size, each region
    pub fn memory(&self) -> &[(u64, u64)] {
        &self.memory[..self.regions]
    }

    /// the hart ids of the CPUs that are not disabled, in the tree's order
    pub fn harts(&self) -> &[u64] {
        &self.harts[..self.nharts]
    }

    pub fn read(fdt: &Fdt) -> Machine {
        let mut m = Machine::default();
        let mut open = [EMPTY; DEPTH];
        let mut depth = 0usize;
        let mut stdout: &[u8] = &[];
        let mut uarts = [(0u64, [0u8; 64], 0usize); REGIONS];
        let mut nuarts = 0;
        let mut initrd = (None, None);
        fdt.walk(|e| match e {
            Event::Begin(_) => {
                if depth < DEPTH {
                    open[depth] = EMPTY;
                }
                depth += 1;
            }
            Event::Prop(name, v) => {
                let n = &mut open[depth - 1];
                match name {
                    "#address-cells" => n.cells.0 = num_of(v) as u32,
                    "#size-cells" => n.cells.1 = num_of(v) as u32,
                    "compatible" => n.compatible = v,
                    "device_type" => n.device_type = v,
                    "status" => n.status = v,
                    "reg" => n.reg = v,
                    "stdout-path" => stdout = v,
                    "linux,initrd-start" => initrd.0 = Some(num_of(v)),
                    "linux,initrd-end" => initrd.1 = Some(num_of(v)),
                    "timebase-frequency" if depth == 2 => m.timebase = num_of(v),
                    _ => {}
                }
            }
            Event::End(path) => {
                depth -= 1;
                let n = open[depth];
                let (ac, sc) = if depth > 0 { open[depth - 1].cells } else { (2, 1) };
                let base = cells(n.reg, 0, ac);
                if str_of(n.device_type) == "memory" {
                    let step = (ac + sc) as usize * 4;
                    let mut at = 0;
                    while step > 0 && at + step <= n.reg.len() && m.regions < REGIONS {
                        if let (Some(b), Some(s)) = (cells(n.reg, at, ac), cells(n.reg, at + ac as usize * 4, sc)) {
                            m.memory[m.regions] = (b, s);
                            m.regions += 1;
                        }
                        at += step;
                    }
                } else if str_of(n.device_type) == "cpu" {
                    let st = str_of(n.status);
                    if (st.is_empty() || st == "okay" || st == "ok") && m.nharts < HARTS {
                        if let Some(id) = base {
                            m.harts[m.nharts] = id;
                            m.nharts += 1;
                        }
                    }
                } else if compatible(n.compatible, &["ns16550a", "ns16550"]) {
                    if let (Some(b), true) = (base, nuarts < REGIONS && path.len() <= 64) {
                        uarts[nuarts].0 = b;
                        uarts[nuarts].1[..path.len()].copy_from_slice(path.as_bytes());
                        uarts[nuarts].2 = path.len();
                        nuarts += 1;
                    }
                } else if compatible(n.compatible, &["riscv,clint0", "sifive,clint0"]) {
                    m.clint = m.clint.or(base);
                } else if compatible(n.compatible, &["riscv,plic0", "sifive,plic-1.0.0"]) {
                    m.plic = m.plic.or(base);
                } else if compatible(n.compatible, &["sifive,test0", "sifive,test1"]) {
                    m.finisher = m.finisher.or(base);
                } else if compatible(n.compatible, &["google,goldfish-rtc"]) {
                    m.rtc = m.rtc.or(base);
                }
            }
        });
        if let (Some(s), Some(e)) = initrd {
            if e > s {
                m.initrd = Some((s, e));
            }
        }
        // stdout-path, its options (":115200") cut
        let want = str_of(stdout).split(':').next().unwrap_or("").as_bytes();
        let named = uarts[..nuarts].iter().find(|u| &u.1[..u.2] == want);
        m.uart = named.or(uarts[..nuarts].first()).map(|u| u.0);
        m
    }
}
