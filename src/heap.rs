//! The heap: the global allocator, over the memory a boot gives it, with
//! or without firmware (`boot`).

use core::sync::atomic::{AtomicUsize, Ordering};
use linked_list_allocator::LockedHeap;

#[global_allocator]
static HEAP: LockedHeap = LockedHeap::empty();
static HEAP_SIZE: AtomicUsize = AtomicUsize::new(0);
static HEAP_BASE: AtomicUsize = AtomicUsize::new(0);

/// The heap, `size` bytes at `base`, once.
///
/// # Safety
/// The memory must be the heap's alone, for good.
pub(crate) unsafe fn init(base: *mut u8, size: usize) {
    HEAP.lock().init(base, size);
    HEAP_SIZE.store(size, Ordering::Relaxed);
    HEAP_BASE.store(base as usize, Ordering::Relaxed);
}

/// what is free of the heap
pub fn free() -> usize {
    HEAP.lock().free()
}

/// the heap's size
pub fn size() -> usize {
    HEAP_SIZE.load(Ordering::Relaxed)
}

/// where the heap is, its first byte and the one after its last
pub(crate) fn range() -> (usize, usize) {
    let b = HEAP_BASE.load(Ordering::Relaxed);
    (b, b + HEAP_SIZE.load(Ordering::Relaxed))
}
