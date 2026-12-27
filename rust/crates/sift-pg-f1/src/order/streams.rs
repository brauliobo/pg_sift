//! Format 1 key-cut merge stream eligibility probe (`src/col/f1/order/streams.c` cutover).

use crate::common::host_out;
use crate::pg::mcxt::host_mcxt_reset;
use core::ffi::c_int;
use core::ptr;
use std::sync::Mutex;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::bm::{
    SIFT_COL_CUT_MAX, SIFT_COL_FORMAT_KEYED, SIFT_SEG_BYKEY, SIFT_SEG_BYTID, SIFT_SEG_KEYED,
    sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_mcxt_delete,
};
use crate::bm25::SiftSegEntry;
use crate::core::SIFT_SB_PAGES;
use crate::core::batch::{sift_cbatch_create, sift_cbatch_reset};
use crate::order::sift_colk_row_cmp;
use crate::seg::SiftColSegmentC;
use crate::seg::core::cseg_close_impl;
use crate::seg::core::cseg_open_impl;
use crate::seg::maint::decode_unit_impl;

const PROBE_CACHE: usize = 32;

#[derive(Copy, Clone, PartialEq, Eq)]
enum CutOrder {
    Yes,
    No,
    Unknown,
}

#[derive(Copy, Clone, Default)]
struct StreamProbeEntry {
    file: u32,
    seg_gen: u64,
    nleaf: usize,
    leaf: [c_int; SIFT_COL_CUT_MAX],
    ordered: bool,
}

struct ProbeCache {
    entries: [StreamProbeEntry; PROBE_CACHE],
    next: usize,
}

static PROBE_CACHE_STATE: Mutex<ProbeCache> = Mutex::new(ProbeCache {
    entries: [StreamProbeEntry {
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
}

use crate::leaf::segment_callbacks::{sift_r3_ord_index_cut, sift_r3_rel_locator};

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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*seg;
        let b = sift_cbatch_create(cx, s.schema);
        let want = vec![false; (*s.schema).ncols as usize];
        let mut last = 0u32;
        let mut ordered = true;
        for u in 0..s.nsb {
            if !ordered {
                break;
            }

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

            let nr = (*b).nrows;
            for r in 0..nr {
                let blk = ((*(*b).keys.add(r as usize)) >> 16) as u32;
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
}

unsafe fn probe_key_order(
    seg: *mut SiftColSegmentC,
    leaf: &[c_int],
    cx: *mut HostMemCtx,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*seg;
        let mut want = vec![false; (*s.schema).ncols as usize];
        for &lf in leaf {
            want[lf as usize] = true;
        }
        let b = [
            sift_cbatch_create(cx, s.schema),
            sift_cbatch_create(cx, s.schema),
        ];
        let mut maxb: *const crate::core::SiftColBatchC = ptr::null();
        let mut maxr = 0u32;
        let mut ordered = true;
        let mut cur = 0usize;
        for u in 0..s.nsb {
            if !ordered {
                break;
            }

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

            let c = b[cur];
            let nr = (*c).nrows;
            if nr == 0 {
                continue;
            }
            let mut lo = 0u32;
            let mut hi = 0u32;
            for r in 1..nr {
                if sift_colk_row_cmp(s.schema, leaf.as_ptr(), leaf.len() as c_int, c, r, c, lo) < 0
                {
                    lo = r;
                }
                if sift_colk_row_cmp(s.schema, leaf.as_ptr(), leaf.len() as c_int, c, r, c, hi) > 0
                {
                    hi = r;
                }
            }
            if !maxb.is_null()
                && sift_colk_row_cmp(
                    s.schema,
                    leaf.as_ptr(),
                    leaf.len() as c_int,
                    maxb,
                    maxr,
                    c,
                    lo,
                ) > 0
            {
                ordered = false;
            }
            maxb = c;
            maxr = hi;
            cur ^= 1;
        }
        Ok(ordered)
    }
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
    let mut entry = StreamProbeEntry {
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

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_colk_streams(
    stream: *mut bool,
    segs: *const *mut SiftColSegmentC,
    n: c_int,
    leaf: *const c_int,
    nleaf: c_int,
    cx: *mut HostMemCtx,
    out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let probe_cx = host_out(ptr::null_mut(), |probe_cx, eb| {
            sift_r3_mcxt_create(cx, c"sift_col order probe".as_ptr(), false, probe_cx, eb)
        })?;
        let leaf_sl = if nleaf == 0 {
            &[][..]
        } else {
            core::slice::from_raw_parts(leaf, nleaf as usize)
        };
        let res = (|| -> Result<bool, SiftError> {
            let mut sorted = false;
            for (i, &seg) in sift_pg_base::guard::opt_slice(segs, n as usize)
                .iter()
                .enumerate()
            {
                let sr = &*seg;
                let known = cseg_cut_order(sr, leaf_sl);
                #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
                let mut is_stream = match known {
                    CutOrder::Yes => true,
                    CutOrder::No => false,
                    CutOrder::Unknown => {
                        let mut db = 0u32;
                        let mut file = 0u32;
                        sift_r3_rel_locator(seg, &mut db, &mut file);
                        if let Some(ord) = probe_cached(file, sr.entry.seg_gen, leaf_sl) {
                            ord
                        } else {
                            #[cfg(feature = "testing")]
                            {
                                sift_test_cut_probes += 1;
                            }
                            let ord = if leaf_sl.is_empty() {
                                probe_tid_order(seg, probe_cx)?
                            } else {
                                probe_key_order(seg, leaf_sl, probe_cx)?
                            };
                            probe_remember(file, sr.entry.seg_gen, leaf_sl, ord);
                            host_mcxt_reset(probe_cx)?;
                            ord
                        }
                    }
                };
                #[cfg(feature = "testing")]
                if sift_test_col_loose_inputs && seg_keyed(&sr.entry) {
                    is_stream = false;
                }
                *stream.add(i) = is_stream;
                sorted |= seg_keyed(&sr.entry) && !is_stream;
            }
            Ok(sorted)
        })();
        let _ = sift_r3_mcxt_delete(probe_cx, &mut eb);
        let sorted = res?;
        *out = sorted;
        Ok(())
    }
}

/// FFI entrypoint for `sift_colk_recorded`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_colk_recorded(
    index: *mut HostRel,
    sel: *const SiftSegEntry,
    n: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let mut cut = [0; SIFT_COL_CUT_MAX];
            let mut eb = SiftErrBuf::zeroed();
            let ncut = sift_r3_ord_index_cut(index, cut.as_mut_ptr())?;
            let cur = sift_r3_mcxt_current();
            let cx: *mut HostMemCtx = host_out(ptr::null_mut(), |output, err| {
                sift_r3_mcxt_create(cur, c"sift_col merge cut".as_ptr(), true, output, err)
            })?;
            let res = (|| -> Result<bool, SiftError> {
                let cut_sl = &cut[..(ncut as usize)];
                for i in 0..(n as usize) {
                    let seg = cseg_open_impl(index, sel.add(i), cx)?;
                    let ok = cseg_cut_order(&*seg, cut_sl) == CutOrder::Yes;
                    cseg_close_impl(seg)?;
                    if !ok {
                        return Ok(false);
                    }
                }
                Ok(true)
            })();
            let _ = sift_r3_mcxt_delete(cx, &mut eb);
            let recorded = res?;
            *out = recorded;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
