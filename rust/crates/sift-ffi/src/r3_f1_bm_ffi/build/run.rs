//! Format 1 build orchestration, run compaction picker, open-unit & spill sizing
//! (`src/col/f1/build/{build,run,open,spill}.c` cutover).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::flip1_bm25::SiftSegEntry;
use crate::r3_f1_bm_ffi::build::{
    PROGRESS_CREATEIDX_SUBPHASE_INITIALIZE, SIFT_COL_PHASE_SCAN, SIFT_COL_PHASE_WRITE,
};

unsafe extern "C" {
    fn sift_r3_bld_segs_bound(index: *mut c_void, nsbs: u32) -> c_int;
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_ambuildphasename(phase: i64) -> *const c_char {
    match phase {
        PROGRESS_CREATEIDX_SUBPHASE_INITIALIZE => c"initializing".as_ptr(),
        SIFT_COL_PHASE_SCAN => c"scanning table".as_ptr(),
        SIFT_COL_PHASE_WRITE => c"writing segments".as_ptr(),
        _ => ptr::null(),
    }
}

/// # Safety
/// `heap`, `index`, `info`, `out_res`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_ambuild(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    out_res: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let res = crate::r3_f1_bm_ffi::build::build_driver::ambuild_impl(heap, index, info)?;
        // SAFETY: `out_res` is writable.
        unsafe { *out_res = res };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_budget(nslots: c_int) -> usize {
    #[cfg(feature = "testing")]
    {
        let kb = crate::r3_f1_bm_ffi::build::sift_test_col_segment_kb
            .load(core::sync::atomic::Ordering::Relaxed);
        if kb > 0 {
            return (kb as usize) * 1024;
        }
    }
    // SAFETY: calls canonical maintenance memory budget helper.
    unsafe {
        crate::c_host::sift_host_mem_budget_bytes(
            sift_alloc::BudgetClass::MaintMem as u8,
            nslots,
            2,
        )
    }
}

/// # Safety
/// `index` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_segs_bound(index: *mut c_void, nsbs: u32) -> c_int {
    // SAFETY: `index` is valid.
    unsafe { sift_r3_bld_segs_bound(index, nsbs) }
}

/// Pure-Rust level compaction picker for `run.c:compact()`.
/// Returns the number of segments picked into `pick_out[0..32]` and the output `level_out`.
///
/// # Safety
/// `segs`, `lvl`, `pick_out`, `level_out` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_compact_pick(
    segs: *const SiftSegEntry,
    lvl: *const u8,
    nsegs: c_int,
    maxruns: c_int,
    budget: usize,
    pick_out: *mut c_int,
    level_out: *mut c_int,
) -> c_int {
    let nsegs_u = nsegs.max(0) as usize;
    if nsegs_u < 2 || segs.is_null() || lvl.is_null() {
        return 0;
    }
    // SAFETY: `segs` and `lvl` have `nsegs_u` valid elements.
    let seg_s = unsafe { core::slice::from_raw_parts(segs, nsegs_u) };
    // SAFETY: `lvl` has `nsegs_u` elements.
    let lvl_s = unsafe { core::slice::from_raw_parts(lvl, nsegs_u) };
    let fan = ((maxruns - 1) / 4).clamp(2, 32) as usize;

    let mut count = [0usize; 16];
    for &l in lvl_s {
        count[usize::from(l.min(15))] += 1;
    }
    let mut level: i32 = -1;
    for (l, &c) in count.iter().enumerate() {
        if c >= fan {
            level = l as i32;
            break;
        }
    }

    let mut pick = [0i32; 32];
    let mut n = 0usize;
    if level >= 0 {
        let mut bytes: u64 = 0;
        let max_take = fan.min(count[level as usize]);
        let limit = (2 * budget) as u64;
        for i in 0..nsegs_u {
            if n >= max_take {
                break;
            }
            if i32::from(lvl_s[i]) == level {
                if n >= 2 && 4 * bytes.saturating_add(seg_s[i].bytes) > limit {
                    break;
                }
                bytes = bytes.saturating_add(seg_s[i].bytes);
                pick[n] = i as i32;
                n += 1;
            }
        }
    } else {
        for k in 0..2 {
            let mut low: i32 = -1;
            for i in 0..nsegs_u {
                if (k == 0 || i as i32 != pick[0]) && (low < 0 || lvl_s[i] < lvl_s[low as usize]) {
                    low = i as i32;
                }
            }
            pick[n] = low;
            n += 1;
        }
        level = i32::from(lvl_s[pick[0] as usize].max(lvl_s[pick[1] as usize]));
        if pick[0] > pick[1] {
            pick.swap(0, 1);
        }
    }

    // SAFETY: `pick_out` has space for 32 ints and `level_out` is non-null.
    unsafe {
        for (i, &val) in pick.iter().enumerate().take(n) {
            *pick_out.add(i) = val;
        }
        *level_out = level;
    }
    n as c_int
}

/// Pure-Rust open-unit victim selector (largest open unit by bytes).
///
/// # Safety
/// `cx_ptrs`, `bytes` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_open_victim(
    cx_ptrs: *const *mut c_void,
    bytes: *const usize,
    n: c_int,
) -> c_int {
    let nu = n.max(0) as usize;
    if nu == 0 || cx_ptrs.is_null() || bytes.is_null() {
        return -1;
    }
    // SAFETY: slices have length `nu`.
    let cxs = unsafe { core::slice::from_raw_parts(cx_ptrs, nu) };
    // SAFETY: slice has length `nu`.
    let bts = unsafe { core::slice::from_raw_parts(bytes, nu) };
    let mut v: c_int = -1;
    for i in 0..nu {
        if !cxs[i].is_null() && (v < 0 || bts[i] > bts[v as usize]) {
            v = i as c_int;
        }
    }
    v
}
