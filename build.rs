// The linker script for a RISC-V image with no firmware
// (src/riscv64/machine-riscv64.x) on the path of whatever links with this
// crate: a kernel names it, -C link-arg=-Tmachine-riscv64.x.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("riscv64") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-search={dir}/src/riscv64");
    }
    println!("cargo:rerun-if-changed=src/riscv64/machine-riscv64.x");
}
