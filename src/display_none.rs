//! The screen, on a machine with no firmware to give one (RISC-V): none
//! yet. The calls are `display.rs`'s, so a kernel's are the same; with no
//! framebuffer, `screen` stays on the serial console.

/// the screen's memory, as `display.rs` has it
pub struct Framebuffer {
    pub base: usize,
    pub width: usize,
    pub height: usize,
    /// pixels to a line
    pub stride: usize,
    /// red in the low byte, so a pixel is swapped on its way out; else the
    /// low byte is blue, as a pixel of ChrysaLisp's is
    pub rgb: bool,
}

/// there is none
pub fn framebuffer() -> Option<Framebuffer> {
    None
}

/// nothing to set
pub fn init(_screen_txt: Option<&[u8]>) {}

/// nothing to take
pub fn current() {}
