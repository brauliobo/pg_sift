//! C-ABI FFI exports for Format 1 free-list profile & space-mode state
//! (`src/core/f1/store/store.h`), replacing the pure logic of `src/core/f1/freelist/freelist.c`.

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::am_table_ffi::host_helpers::{host_alloc, host_free};
use crate::f1_tbl_dml_ffi::f1_store_ks::CSiftFreeExtent;

/// Global space-mode state shared with `core/f1/freelist/alloc.c` and `core/f1/space/space.c`.
#[unsafe(no_mangle)]
pub static space_written: AtomicU64 = AtomicU64::new(0);

/// Global exclusive space-mode flag shared with `core/f1/freelist/int.h`.
#[unsafe(no_mangle)]
pub static space_exclusive: AtomicBool = AtomicBool::new(false);

/// Global space-mode block limit shared with `core/f1/freelist/int.h`.
#[unsafe(no_mangle)]
pub static space_limit: AtomicU32 = AtomicU32::new(u32::MAX);

/// Returns total blocks written during space compaction (`sift_store_space_written`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_store_space_written() -> u64 {
    space_written.load(Ordering::Relaxed)
}

/// C-ABI mirror of `SiftFreeProfile` in `src/core/f1/freelist/freelist.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftFreeProfileC {
    pub n: c_int,
    pub start: *mut u32,
    pub end: *mut u32,
    pub before: *mut i64,
    pub min_run: u32,
}

/// Builds a sorted `SiftFreeProfile` from collected reusable extents (`sift_rs_free_profile_build`).
///
/// # Safety
/// `ext` must hold `n` readable entries when `n > 0`.
pub unsafe extern "C" fn sift_rs_free_profile_build(
    ext: *const CSiftFreeExtent,
    n: c_int,
    min_run: u32,
) -> *mut SiftFreeProfileC {
    let nu = n.max(0) as usize;
    let mut items = if nu == 0 || ext.is_null() {
        Vec::new()
    } else {
        // SAFETY: caller guarantees `ext[0..nu]` is readable.
        unsafe { slice::from_raw_parts(ext, nu) }.to_vec()
    };
    items.sort_unstable_by_key(|e| e.start);

    // SAFETY: allocates `SiftFreeProfileC` and its arrays in `CurrentMemoryContext`.
    let p = unsafe { host_alloc(ptr::null_mut(), size_of::<SiftFreeProfileC>(), 8, true) }
        .cast::<SiftFreeProfileC>();
    if p.is_null() {
        return ptr::null_mut();
    }
    let cnt = items.len();
    // SAFETY: allocates `start`, `end`, `before` in `CurrentMemoryContext`.
    let start = unsafe { host_alloc(ptr::null_mut(), cnt.max(1) * size_of::<u32>(), 4, false) }
        .cast::<u32>();
    // SAFETY: allocates `end` in `CurrentMemoryContext`.
    let end = unsafe { host_alloc(ptr::null_mut(), cnt.max(1) * size_of::<u32>(), 4, false) }
        .cast::<u32>();
    // SAFETY: allocates `before[cnt + 1]` in `CurrentMemoryContext`.
    let before = unsafe { host_alloc(ptr::null_mut(), (cnt + 1) * size_of::<i64>(), 8, false) }
        .cast::<i64>();
    if start.is_null() || end.is_null() || before.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `before` has `cnt + 1` writable entries.
    unsafe { *before = 0 };
    let mut acc = 0i64;
    for (i, item) in items.iter().enumerate() {
        acc += i64::from(item.nblocks);
        // SAFETY: `i < cnt` and `i + 1 <= cnt`.
        unsafe {
            *start.add(i) = item.start;
            *end.add(i) = item.start + item.nblocks;
            *before.add(i + 1) = acc;
        }
    }
    // SAFETY: `p` is writable.
    unsafe {
        *p = SiftFreeProfileC {
            n: cnt as c_int,
            start,
            end,
            before,
            min_run,
        };
    }
    p
}

/// Counts reusable free blocks before `limit` in `p` (`sift_free_profile_below`).
///
/// # Safety
/// `p` must be a valid `SiftFreeProfileC`.
pub unsafe extern "C" fn sift_free_profile_below(p: *const SiftFreeProfileC, limit: u32) -> i64 {
    if p.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `p`.
    let pr = unsafe { &*p };
    let n = pr.n.max(0) as usize;
    if n == 0 {
        return 0;
    }
    // SAFETY: `pr.end` holds `n` sorted entries.
    let ends = unsafe { slice::from_raw_parts(pr.end, n) };
    let lo = ends.partition_point(|&e| e <= limit);
    // SAFETY: `pr.before` holds `n + 1` entries.
    let mut blocks = unsafe { *pr.before.add(lo) };
    if lo < n {
        // SAFETY: `lo < n`.
        let st = unsafe { *pr.start.add(lo) };
        if st < limit && limit - st >= pr.min_run {
            blocks += i64::from(limit - st);
        }
    }
    blocks
}

/// Frees a `SiftFreeProfile` (`sift_free_profile_free`).
///
/// # Safety
/// `p` must be a valid `SiftFreeProfileC` allocated by `sift_store_free_profile`.
pub unsafe extern "C" fn sift_free_profile_free(p: *mut SiftFreeProfileC) {
    if p.is_null() {
        return;
    }
    // SAFETY: frees fields and struct allocated by host allocator.
    unsafe {
        let ptrs = [
            (*p).start.cast(),
            (*p).end.cast(),
            (*p).before.cast(),
            p.cast(),
        ];
        for ptr in ptrs {
            host_free(ptr);
        }
    }
}
