//! Live C-ABI exports for `src/agg/gpu/dict.h`, replacing `src/agg/gpu/dict.c` (167 LOC).
//!
//! Binary-searches part dictionaries, counts runnable GPU units, and trims multi-unit
//! Top-K ranking prefixes in pure Rust.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::slice;

/// C-ABI mirror of `SiftGpuUnit` (`src/agg/gpu/dict.h`, size 40992, align 8).
#[repr(C, align(8))]
struct CSiftGpuUnit {
    g0: u32,
    g1: u32,
    part: u32,
    skip: bool,
    _pad0: [u8; 40_979],
}

/// C-ABI mirror of `SiftGpuUnits` (`src/agg/gpu/dict.h`, size 24).
#[repr(C)]
struct CSiftGpuUnits {
    n: u32,
    _pad0: u32,
    unit: *const CSiftGpuUnit,
    text_key: bool,
    _pad1: [u8; 7],
}

/// C-ABI mirror of `SiftGpuDictView` (`src/agg/gpu/dict.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuDictView {
    pub n: u32,
    pub _pad: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
}

/// C-ABI mirror of `SiftVkTopk` (`src/agg/vk/vk.h`, size 20).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkTopk {
    pub k: u32,
    pub ncomp: u32,
    pub comp: [u8; 8],
    pub cover: u32,
}

/// Binary-searches a sorted part dictionary for `(s, len)` (`sift_rs_gpu_dict_code_in`).
/// Returns the matching code or `-1` if absent.
///
/// # Safety
/// `d` and `s` (when `len > 0`) must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gpu_dict_code_in(
    d: *const CSiftGpuDictView,
    s: *const u8,
    len: u32,
) -> i64 {
    // SAFETY: `d` is valid.
    let dv = unsafe { &*d };
    let needle = if len > 0 {
        // SAFETY: `s` covers `len` readable bytes.
        unsafe { slice::from_raw_parts(s, len as usize) }
    } else {
        &[]
    };
    let mut lo = 0u32;
    let mut hi = dv.n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `dv.off` covers `dv.n + 1`, `dv.bytes` covers `[off0..off1)`.
        let hay = unsafe {
            let off0 = *dv.off.add(mid as usize) as usize;
            let off1 = *dv.off.add(mid as usize + 1) as usize;
            slice::from_raw_parts(dv.bytes.cast::<u8>().add(off0), off1 - off0)
        };
        match hay.cmp(needle) {
            core::cmp::Ordering::Equal => return i64::from(mid),
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
        }
    }
    -1
}

/// Counts non-skipped units in `SiftGpuUnits` (`sift_gpu_units_to_run`).
///
/// # Safety
/// `us_raw` must be null or a valid `SiftGpuUnits *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_units_to_run(us_raw: *const c_void) -> c_int {
    if us_raw.is_null() {
        return 1;
    }
    // SAFETY: caller guarantees `us_raw` points to a valid `SiftGpuUnits`.
    let us = unsafe { &*us_raw.cast::<CSiftGpuUnits>() };
    let mut cnt = 0i32;
    for i in 0..(us.n as usize) {
        // SAFETY: `us.unit` covers `us.n` entries.
        if !unsafe { (*us.unit.add(i)).skip } {
            cnt += 1;
        }
    }
    cnt
}

/// Restricts Top-K comparison prefix across multi-unit GPU runs (`sift_gpu_units_rank`).
///
/// # Safety
/// `us_raw` must be null or valid; `topk` must be a valid `CSiftVkTopk *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_units_rank(
    us_raw: *const c_void,
    topk: *mut CSiftVkTopk,
) -> bool {
    // SAFETY: `us_raw` is null or valid.
    if unsafe { sift_gpu_units_to_run(us_raw) } <= 1 {
        return true;
    }
    // SAFETY: `topk` is valid.
    let tk = unsafe { &mut *topk };
    for i in 0..(tk.ncomp as usize) {
        if (tk.comp[i] & 1) != 0 {
            tk.ncomp = i as u32;
            break;
        }
    }
    tk.cover = 0;
    tk.ncomp != 0
}

const _: () = {
    assert!(size_of::<CSiftGpuUnit>() == 40_992);
    assert!(offset_of!(CSiftGpuUnit, skip) == 12);

    assert!(size_of::<CSiftGpuUnits>() == 24);
    assert!(offset_of!(CSiftGpuUnits, n) == 0);
    assert!(offset_of!(CSiftGpuUnits, unit) == 8);
};
