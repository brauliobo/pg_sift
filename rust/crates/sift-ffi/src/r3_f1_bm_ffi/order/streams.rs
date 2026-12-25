//! Format 1 key-cut merge stream eligibility probe (`src/col/f1/order/streams.c` cutover).

use core::ffi::{c_int, c_void};
use core::ptr;
use std::sync::Mutex;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SIFT_SB_PAGES;
use crate::flip2_f1::batch::{sift_cbatch_create, sift_cbatch_reset};
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_CUT_MAX, SIFT_COL_FORMAT_KEYED, SIFT_SEG_BYKEY, SIFT_SEG_BYTID, SIFT_SEG_KEYED,
    sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_mcxt_delete, sift_r3_mcxt_reset,
};
use crate::r3_f1_bm_ffi::order::sift_colk_row_cmp;
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::maint::decode_unit_impl;
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl};

const PROBE_CACHE: usize = 32;

#[derive(Copy, Clone, PartialEq, Eq)]
enum CutOrder {
    Yes,
    No,
    Unknown,
}

#[derive(Copy, Clone, Default)]
struct ProbeEntry {
    file: u32,
    seg_gen: u64,
    nleaf: usize,
    leaf: [c_int; SIFT_COL_CUT_MAX],
    ordered: bool,
}

struct ProbeCache {
    entries: [ProbeEntry; PROBE_CACHE],
    next: usize,
}

static PROBE_CACHE_STATE: Mutex<ProbeCache> = Mutex::new(ProbeCache {
    entries: [ProbeEntry {
        file: 0,
        seg_gen: 0,
        nleaf: 0,
        leaf: [0; SIFT_COL_CUT_MAX],
        ordered: false,
    }; PROBE_CACHE],
    next: 0,
});

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_test_cut_probes: i64;
    #[cfg(feature = "testing")]
    static mut sift_test_col_loose_inputs: bool;

    fn sift_r3_rel_locator(seg: *const SiftColSegmentC, db_out: *mut u32, rel_out: *mut u32);
    fn sift_r3_ord_index_cut(
        index: *mut c_void,
        cut_out: *mut c_int,
        ncut_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
fn seg_keyed(e: &SiftSegEntry) -> bool {
    (e.flags & SIFT_SEG_KEYED) != 0 || e.format == SIFT_COL_FORMAT_KEYED
}

fn cseg_cut_order(seg: &SiftColSegmentC, cut: &[c_int]) -> CutOrder {
    let e = &seg.entry;
    if !seg_keyed(e) || (e.flags & SIFT_SEG_BYTID) != 0 {
        return if cut.is_empty() {
            CutOrder::Yes
        } else {
            CutOrder::No
        };
    }
    if seg.ncut > 0 {
        return if (seg.ncut as usize) == cut.len() && &seg.cut[..cut.len()] == cut {
            CutOrder::Yes
        } else {
            CutOrder::No
        };
    }
    if (e.flags & SIFT_SEG_BYKEY) != 0 && cut.is_empty() {
        CutOrder::No
    } else {
        CutOrder::Unknown
    }
}

unsafe fn probe_tid_order(
    seg: *mut SiftColSegmentC,
    cx: *mut HostMemCtx,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` is valid and properly aligned per caller contract.
    let s = unsafe { &*seg };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_create`.
    let b = unsafe { sift_cbatch_create(cx, s.schema) };
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let want = vec![false; unsafe { (*s.schema).ncols as usize }];
    let mut last = 0u32;
    let mut ordered = true;
    for u in 0..s.nsb {
        if !ordered {
            break;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_reset`, `decode_unit_impl`.
        unsafe {
            sift_cbatch_reset(b, 0);
            decode_unit_impl(
                seg,
                u,
                b,
                want.as_ptr(),
                ptr::null(),
                0,
                ptr::null(),
                ptr::null_mut(),
            )?;
        }
        // SAFETY: `b` is valid and non-null per caller contract.
        let nr = unsafe { (*b).nrows };
        for r in 0..nr {
            // SAFETY: `b` is valid and non-null per caller contract.
            let blk = (unsafe { *(*b).keys.add(r as usize) } >> 16) as u32;
            let sb = blk / (SIFT_SB_PAGES as u32);
            if sb < last {
                ordered = false;
                break;
            }
            last = sb;
        }
    }
    Ok(ordered)
}

unsafe fn probe_key_order(
    seg: *mut SiftColSegmentC,
    leaf: &[c_int],
    cx: *mut HostMemCtx,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` is valid and properly aligned per caller contract.
    let s = unsafe { &*seg };
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let mut want = vec![false; unsafe { (*s.schema).ncols as usize }];
    for &lf in leaf {
        want[lf as usize] = true;
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_create`.
    let b = [unsafe { sift_cbatch_create(cx, s.schema) }, unsafe {
        sift_cbatch_create(cx, s.schema)
    }];
    let mut maxb: *const crate::flip2_f1::SiftColBatchC = ptr::null();
    let mut maxr = 0u32;
    let mut ordered = true;
    let mut cur = 0usize;
    for u in 0..s.nsb {
        if !ordered {
            break;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_reset`, `decode_unit_impl`.
        unsafe {
            sift_cbatch_reset(b[cur], 0);
            decode_unit_impl(
                seg,
                u,
                b[cur],
                want.as_ptr(),
                ptr::null(),
                0,
                ptr::null(),
                ptr::null_mut(),
            )?;
        }
        let c = b[cur];
        // SAFETY: `c` is valid and non-null per caller contract.
        let nr = unsafe { (*c).nrows };
        if nr == 0 {
            continue;
        }
        let mut lo = 0u32;
        let mut hi = 0u32;
        for r in 1..nr {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_colk_row_cmp`.
            if unsafe {
                sift_colk_row_cmp(s.schema, leaf.as_ptr(), leaf.len() as c_int, c, r, c, lo)
            } < 0
            {
                lo = r;
            }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_colk_row_cmp`.
            if unsafe {
                sift_colk_row_cmp(s.schema, leaf.as_ptr(), leaf.len() as c_int, c, r, c, hi)
            } > 0
            {
                hi = r;
            }
        }
        if !maxb.is_null()
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_colk_row_cmp`.
            && unsafe {
                sift_colk_row_cmp(
                    s.schema,
                    leaf.as_ptr(),
                    leaf.len() as c_int,
                    maxb,
                    maxr,
                    c,
                    lo,
                )
            } > 0
        {
            ordered = false;
        }
        maxb = c;
        maxr = hi;
        cur ^= 1;
    }
    Ok(ordered)
}

fn probe_cached(file: u32, seg_gen: u64, leaf: &[c_int]) -> Option<bool> {
    let guard = PROBE_CACHE_STATE.lock().unwrap_or_else(|e| e.into_inner());
    for e in &guard.entries {
        if e.seg_gen == seg_gen
            && e.file == file
            && e.nleaf == leaf.len()
            && &e.leaf[..leaf.len()] == leaf
        {
            return Some(e.ordered);
        }
    }
    None
}

fn probe_remember(file: u32, seg_gen: u64, leaf: &[c_int], ordered: bool) {
    let mut guard = PROBE_CACHE_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let idx = guard.next;
    let mut entry = ProbeEntry {
        file,
        seg_gen,
        nleaf: leaf.len(),
        leaf: [0; SIFT_COL_CUT_MAX],
        ordered,
    };
    entry.leaf[..leaf.len()].copy_from_slice(leaf);
    guard.entries[idx] = entry;
    guard.next = (idx + 1) % PROBE_CACHE;
}

/// FFI entrypoint for `sift_colk_streams`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colk_streams(
    stream: *mut bool,
    segs: *const *mut SiftColSegmentC,
    n: c_int,
    leaf: *const c_int,
    nleaf: c_int,
    cx: *mut HostMemCtx,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut probe_cx: *mut HostMemCtx = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_create`.
            unsafe {
                sift_r3_mcxt_create(
                    cx,
                    c"sift_col order probe".as_ptr(),
                    false,
                    &mut probe_cx,
                    eb,
                )
            }
        })?;
        let leaf_sl = if nleaf == 0 {
            &[][..]
        } else {
            // SAFETY: `leaf` is valid and readable for the slice length.
            unsafe { core::slice::from_raw_parts(leaf, nleaf as usize) }
        };
        let res = (|| -> Result<bool, SiftError> {
            let mut sorted = false;
            for i in 0..(n as usize) {
                // SAFETY: `segs.add` is valid and within bounds per caller contract.
                let seg = unsafe { *segs.add(i) };
                // SAFETY: `seg` is valid and properly aligned per caller contract.
                let sr = unsafe { &*seg };
                let known = cseg_cut_order(sr, leaf_sl);
                #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
                let mut is_stream = match known {
                    CutOrder::Yes => true,
                    CutOrder::No => false,
                    CutOrder::Unknown => {
                        let mut db = 0u32;
                        let mut file = 0u32;
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_rel_locator`.
                        unsafe { sift_r3_rel_locator(seg, &mut db, &mut file) };
                        if let Some(ord) = probe_cached(file, sr.entry.seg_gen, leaf_sl) {
                            ord
                        } else {
                            #[cfg(feature = "testing")]
                            // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
                            unsafe {
                                sift_test_cut_probes += 1;
                            }
                            let ord = if leaf_sl.is_empty() {
                                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `probe_tid_order`.
                                unsafe { probe_tid_order(seg, probe_cx)? }
                            } else {
                                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `probe_key_order`.
                                unsafe { probe_key_order(seg, leaf_sl, probe_cx)? }
                            };
                            probe_remember(file, sr.entry.seg_gen, leaf_sl, ord);
                            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_reset`.
                            crate::guard::host_try(|eb| unsafe {
                                sift_r3_mcxt_reset(probe_cx, eb)
                            })?;
                            ord
                        }
                    }
                };
                #[cfg(feature = "testing")]
                // SAFETY: `sift_test_col_loose_inputs` is a single-threaded PostgreSQL backend global.
                if unsafe { sift_test_col_loose_inputs } && seg_keyed(&sr.entry) {
                    is_stream = false;
                }
                // SAFETY: `stream.add` is valid and within bounds per caller contract.
                unsafe { *stream.add(i) = is_stream };
                sorted |= seg_keyed(&sr.entry) && !is_stream;
            }
            Ok(sorted)
        })();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_delete`.
        let _ = unsafe { sift_r3_mcxt_delete(probe_cx, &mut eb) };
        let sorted = res?;
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = sorted };
        Ok(())
    })
}

/// FFI entrypoint for `sift_colk_recorded`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colk_recorded(
    index: *mut c_void,
    sel: *const SiftSegEntry,
    n: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut cut = [0; SIFT_COL_CUT_MAX];
        let mut ncut: c_int = 0;
        let mut eb = SiftErrBuf::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_index_cut`.
            unsafe { sift_r3_ord_index_cut(index, cut.as_mut_ptr(), &mut ncut, eb) }
        })?;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
        let cur = unsafe { sift_r3_mcxt_current() };
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_create`.
            unsafe { sift_r3_mcxt_create(cur, c"sift_col merge cut".as_ptr(), true, &mut cx, eb) }
        })?;
        let res = (|| -> Result<bool, SiftError> {
            let cut_sl = &cut[..(ncut as usize)];
            for i in 0..(n as usize) {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_open_impl`.
                let seg = unsafe { cseg_open_impl(index, sel.add(i), cx)? };
                // SAFETY: `seg` is valid and properly aligned per caller contract.
                let ok = cseg_cut_order(unsafe { &*seg }, cut_sl) == CutOrder::Yes;
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_close_impl`.
                unsafe { cseg_close_impl(seg)? };
                if !ok {
                    return Ok(false);
                }
            }
            Ok(true)
        })();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_delete`.
        let _ = unsafe { sift_r3_mcxt_delete(cx, &mut eb) };
        let recorded = res?;
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = recorded };
        Ok(())
    })
}
