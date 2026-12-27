use crate::dml::store_ks::CSiftFreeExtent;
use crate::table::host_helpers::{host_alloc, host_free};
use core::ffi::c_int;
use core::mem::size_of;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use core::{ptr, slice};
#[unsafe(no_mangle)]
pub static space_written: AtomicU64 = AtomicU64::new(0);
#[unsafe(no_mangle)]
pub static space_exclusive: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static space_limit: AtomicU32 = AtomicU32::new(u32::MAX);
pub fn sift_store_space_written() -> u64 {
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
pub unsafe extern "C" fn sift_rs_free_profile_build(
    ext: *const CSiftFreeExtent,
    n: c_int,
    min_run: u32,
) -> *mut SiftFreeProfileC {
    unsafe {
        let nu = n.max(0) as usize;
        let mut items = if nu == 0 || ext.is_null() {
            Vec::new()
        } else {
            slice::from_raw_parts(ext, nu).to_vec()
        };
        items.sort_unstable_by_key(|e| e.start);
        let p = host_alloc(ptr::null_mut(), size_of::<SiftFreeProfileC>(), 8, true)
            .cast::<SiftFreeProfileC>();
        if p.is_null() {
            return ptr::null_mut();
        }
        let cnt = items.len();
        let start =
            host_alloc(ptr::null_mut(), cnt.max(1) * size_of::<u32>(), 4, false).cast::<u32>();
        let end =
            host_alloc(ptr::null_mut(), cnt.max(1) * size_of::<u32>(), 4, false).cast::<u32>();
        let before =
            host_alloc(ptr::null_mut(), (cnt + 1) * size_of::<i64>(), 8, false).cast::<i64>();
        if start.is_null() || end.is_null() || before.is_null() {
            return ptr::null_mut();
        }
        *before = 0;
        let mut acc = 0i64;
        for (i, item) in items.iter().enumerate() {
            acc += i64::from(item.nblocks);
            *start.add(i) = item.start;
            *end.add(i) = item.start + item.nblocks;
            *before.add(i + 1) = acc;
        }
        *p = SiftFreeProfileC {
            n: cnt as c_int,
            start,
            end,
            before,
            min_run,
        };
        p
    }
}
pub unsafe fn sift_free_profile_below(p: *const SiftFreeProfileC, limit: u32) -> i64 {
    unsafe {
        if p.is_null() {
            return 0;
        }
        let pr = &*p;
        let n = pr.n.max(0) as usize;
        if n == 0 {
            return 0;
        }
        let ends = slice::from_raw_parts(pr.end, n);
        let lo = ends.partition_point(|&e| e <= limit);
        let mut blocks = *pr.before.add(lo);
        if lo < n {
            let st = *pr.start.add(lo);
            if st < limit && limit - st >= pr.min_run {
                blocks += i64::from(limit - st);
            }
        }
        blocks
    }
}
pub unsafe fn sift_free_profile_free(p: *mut SiftFreeProfileC) {
    if p.is_null() {
        return;
    }
    unsafe {
        host_free((*p).start);
        host_free((*p).end);
        host_free((*p).before);
        host_free(p);
    }
}
