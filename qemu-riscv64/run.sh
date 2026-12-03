#!/bin/sh
# run.sh - machine on RISC-V with no firmware, tried under QEMU's virt
# machine: the kernel in src/main.rs built, a boot disk made for it (an
# initrd, a tar holding hello.txt), and run with no firmware (-bios none)
# on HARTS harts (4); its last line says, and QEMU's exit code is its
# answer. TARGET= riscv64gc-unknown-none-elf for the hard-float ABI, which
# a kernel running RV64G code is built for; riscv64imac's if not given.
#   sh run.sh [HARTS]
# Needs qemu-system-riscv64, and Rust with the rust-src component.
set -e
harts=${1:-4}
cd "$(dirname "$0")"
if ! command -v qemu-system-riscv64 > /dev/null; then
	echo "run.sh: no qemu-system-riscv64 (Debian and Ubuntu: qemu-system-riscv, or qemu-system-misc before Ubuntu 26.04; Homebrew: qemu)" >&2
	exit 127
fi
target=${TARGET:-riscv64imac-unknown-none-elf}
RUSTC_BOOTSTRAP=1 cargo build -q --release --target "$target"
out=target/$target/release
mkdir -p "$out/disk"
printf 'hello from the initrd\n' > "$out/disk/hello.txt"
(cd "$out/disk" && tar --format=ustar -cf ../disk.tar hello.txt)
set +e
timeout 60 qemu-system-riscv64 -machine virt -bios none -smp "$harts" -m 256M -nographic \
	-kernel "$out/machine-qemu-riscv64" -initrd "$out/disk.tar"
code=$?
echo "qemu: exit $code"
exit $code
