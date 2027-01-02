use super::*;
use crate::f2::storage::abi::consts::{
    SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_ELEMS, SIFT_CHUNK_HAS_KINDS, SIFT_CHUNK_HAS_OVERFLOW,
    SIFT_ENC_FRAMED, SIFT_ENC_MASK,
};
use crate::f2::storage::abi::granule::GRANULE_FRAME_ROWS;
use crate::f2::storage::abi::granule_gp::{
    CCfiltPred, FILTER_NONE, FILTER_RANGE, SIFT_CENC_INT_CONST, SIFT_CENC_INT_DELTA, SIFT_CENC_INT_FOR,
    SIFT_CENC_NUM64, SIFT_CENC_RLE, SIFT_CFILT_BITS, SIFT_CFILT_UNSUPPORTED, SIFT_COLS_INT, chunk_zeroed,
};
use crate::f2::storage::granule::dec::chunks::cc_blob_open_stack;
use crate::f2::storage::granule::dec::{chunk_close_impl, chunk_framed, chunk_open_impl};
use crate::f2::storage::granule::frame::{Frames, sift_rs_frames_int_filter};
use crate::f2::storage::granule::part::read_exports::{
    SiftR3LazyGranuleLoadFramedArgs, sift_r3_lazy_granule_load_framed,
};
use crate::f2::storage::meta::key_marks::HeldKeyMarks;
use crate::f2::storage::meta::key_plan::SIFT_KEY_PLAN_RANGES;
use crate::f2::storage::meta::key_plan_probe::sift_key_plan_overlaps;
use crate::f2::storage::part::marks::sift_rs_part_key_marks;
use sift_f2_wire::key_marks::enc::SIFT_KEY_SUBGRAN_ROWS;
use sift_f2_wire::key_marks::reader::sub_time_overlaps;

fn intersect_windows(a: &[(i64, i64)], b: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    for &(alo, ahi) in a {
        for &(blo, bhi) in b {
            let lo = alo.max(blo);
            let hi = ahi.min(bhi);
            if lo <= hi {
                out.push((lo, hi));
            }
        }
    }
    out
}

#[inline]
fn time_window_leaf(col: c_int, preds: &[CColPred]) -> (bool, bool, i64, i64) {
    let mut ruse = false;
    let (mut lo, mut hi) = (0i64, 0i64);
    // SAFETY: `preds` is a valid slice of `CColPred`.
    let sat = unsafe { sift_f2_time_window_leaf(col, preds.as_ptr(), preds.len() as c_int, &mut ruse, &mut lo, &mut hi) };
    (sat, ruse, lo, hi)
}

/// Extracts a sound union of `[lo, hi]` windows on `col` implied by `z`.
/// Returns `true` iff every row matching `z` must have a non-NULL `col` value
/// inside one of the returned intervals (an empty `out` means unsatisfiable).
pub(super) fn zone_test_time_windows(col: c_int, z: &CSiftColPrune, out: &mut Vec<(i64, i64)>) -> bool {
    out.clear();
    let preds = z.preds();
    let kids = z.kids();
    if z.any {
        if z.has_sip() || z.has_set() || z.has_range_head() || (preds.is_empty() && kids.is_empty()) {
            return false;
        }
        for pred in preds {
            let (sat, ruse, lo, hi) = time_window_leaf(col, core::slice::from_ref(pred));
            if !sat {
                continue;
            }
            if !ruse {
                out.clear();
                return false;
            }
            out.push((lo, hi));
        }
        if !kids.is_empty() {
            let mut sub = Vec::new();
            for kid in kids {
                if !zone_test_time_windows(col, kid, &mut sub) {
                    out.clear();
                    return false;
                }
                out.extend_from_slice(&sub);
            }
        }
        return true;
    }

    let mut constrained = false;
    if !preds.is_empty() {
        let (sat, ruse, lo, hi) = time_window_leaf(col, preds);
        if !sat {
            return true;
        }
        if ruse {
            out.push((lo, hi));
            constrained = true;
        }
    }
    if !kids.is_empty() {
        let mut sub = Vec::new();
        for kid in kids {
            if zone_test_time_windows(col, kid, &mut sub) {
                if constrained {
                    *out = intersect_windows(out, &sub);
                } else {
                    out.extend_from_slice(&sub);
                    constrained = true;
                }
                if out.is_empty() {
                    return true;
                }
            }
        }
    }
    constrained
}

/// Evaluates `SEC_TIME_DAYMASK` against `zone_tests` (including YoY `OR` date
/// windows). Prunes granule `at` only when all branches of a `zone_test` miss
/// the granule's daymask and the daymask column has no `col_delta`/exception.
pub(super) fn daymask_zone_tests_skip(pr: &CSiftF2PullPrune, dm: &CSiftDaymask, at: u32) -> bool {
    let zone_tests = pr.zone_tests();
    if zone_tests.is_empty() {
        return false;
    }
    let dm_col = dm.col_idx();
    if pr.has_exc(at, dm_col, true) || pr.has_exc(at, dm_col, false) {
        return false;
    }
    let mut wins = Vec::new();
    for z in zone_tests {
        if zone_test_time_windows(dm_col, z, &mut wins) && !wins.iter().any(|&(lo, hi)| dm.overlaps(at, lo, hi)) {
            return true;
        }
    }
    false
}

/// Clears dead 256-row frames from `rows` using `SEC_KEY_MARKS` v2 sub-granule
/// marks (key bounds + `sub_time_col` min/max) before loading chunks or running
/// `cfilt`. Safely skips `col_delta`-patched or exception granules.
/// Returns `Ok(false)` when every frame was pruned and `rows` is now all-zero.
pub(super) unsafe fn subgran_prune_rows(
    pr: &CSiftF2PullPrune,
    g: u32,
    rows: &mut [u64],
    nrows: u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (Some(index), Some(part)) = (pr.index(), pr.part()) else {
            return Ok(true);
        };
        let preds = pr.preds();
        let zone_tests = pr.zone_tests();
        if nrows == 0 || (preds.is_empty() && zone_tests.is_empty()) {
            return Ok(true);
        }
        let f = sift_f2_rel(index.as_ptr());
        let marks = sift_rs_part_key_marks(index, part, &*f.cast())?;
        let Some(km) = marks.and_then(HeldKeyMarks::get) else { return Ok(true) };
        let nf = km.sub_count(g);
        if nf == 0 || nf != nrows.div_ceil(u32::from(SIFT_KEY_SUBGRAN_ROWS)) {
            return Ok(true);
        }

        let part_gen = sift_pg_col::host::types::OpenPart::borrow(ptr::from_ref(part))
            .map(crate::storage::abi::PartViewRef::from)?
            .part_gen();
        let mut use_key = !preds.is_empty() && part_gen >= pr.keys.trusted_gen && pr.plan.state == SIFT_KEY_PLAN_RANGES;
        if use_key {
            let spec = &(&*f).spec;
            let nsort = spec.nsort.max(0) as usize;
            for k in 0..nsort {
                let kcol = c_int::from(*spec.sort_cols.add(k));
                if pr.has_exc(g, kcol, true) || pr.has_exc(g, kcol, false) {
                    use_key = false;
                    break;
                }
            }
        }

        let mut top_time: Option<(i64, i64)> = None;
        let mut zt_times: Vec<Vec<(i64, i64)>> = Vec::new();
        if km.sub_time_col() > 0 {
            let tcol = c_int::from(km.sub_time_col()) - 1;
            if !pr.has_exc(g, tcol, true) && !pr.has_exc(g, tcol, false) {
                if !preds.is_empty() {
                    let mut ruse = false;
                    let (mut lo, mut hi) = (0i64, 0i64);
                    let sat = sift_f2_time_window_leaf(
                        tcol,
                        preds.as_ptr(),
                        preds.len() as c_int,
                        &mut ruse,
                        &mut lo,
                        &mut hi,
                    );
                    if !sat {
                        rows.fill(0);
                        return Ok(false);
                    }
                    if ruse {
                        top_time = Some((lo, hi));
                    }
                }
                for z in zone_tests {
                    let mut wins = Vec::new();
                    if zone_test_time_windows(tcol, z, &mut wins) {
                        if wins.is_empty() {
                            rows.fill(0);
                            return Ok(false);
                        }
                        zt_times.push(wins);
                    }
                }
            }
        }

        let use_time = top_time.is_some() || !zt_times.is_empty();
        if !use_key && !use_time {
            return Ok(true);
        }

        let nw = (nrows as usize).div_ceil(64);
        if rows.len() < nw {
            return Ok(true);
        }
        let rows_s = &mut rows[..nw];
        let plan_ptr = ptr::from_ref(&pr.plan);
        let mut any_alive = false;

        for fi in 0..nf {
            let w0 = (fi as usize) * 4;
            let w1 = (w0 + 4).min(nw);
            if rows_s[w0..w1].iter().all(|&w| w == 0) {
                continue;
            }
            let mut keep = !use_key || sift_key_plan_overlaps(&*plan_ptr.cast(), km.sub_lo(g, fi), km.sub_hi(g, fi));
            if keep
                && use_time
                && let Some((tmin, tmax)) = km.sub_time_bounds(g, fi)
            {
                if tmin > tmax {
                    keep = false;
                } else if let Some((lo, hi)) = top_time
                    && (tmax < lo || tmin > hi)
                {
                    keep = false;
                } else if zt_times.iter().any(|w| !sub_time_overlaps(tmin, tmax, w)) {
                    keep = false;
                }
            }
            if !keep {
                rows_s[w0..w1].fill(0);
            } else {
                any_alive = true;
            }
        }
        Ok(any_alive)
    }
}

/// Loads chunk `ch` for `cfilt`, using partial 256-row frame I/O when `ch` is a
/// framed integer chunk and fewer than half of its frames are live in `rows`.
pub(super) unsafe fn load_chunk_for_cfilt(
    index: &HostRel,
    lg: &mut CSiftLazyGranule,
    ch: c_int,
    rows: &[u64],
    nrows: u32,
    chunk_refs: &[CChunkRef],
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if !lg.has_chunk(ch) {
            return Ok(false);
        }
        if lg.is_chunk_loaded(ch as usize) {
            return Ok(true);
        }
        let cref = chunk_refs[ch as usize];
        let base_enc = cref.enc & SIFT_ENC_MASK;
        let framed_int = (cref.enc & SIFT_ENC_FRAMED) != 0
            && (cref.flags & SIFT_CHUNK_ALL_VALID) != 0
            && matches!(base_enc, SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA | SIFT_CENC_RLE);
        if framed_int && nrows > 0 {
            let nw = (nrows as usize).div_ceil(64);
            let nframes = nrows.div_ceil(GRANULE_FRAME_ROWS);
            let rows_s = &rows[..nw.min(rows.len())];
            let mut freps = [0u16; 256];
            let mut nf_live = 0usize;
            for f in 0..nframes.min(256) {
                let w0 = (f as usize) * 4;
                let w1 = (w0 + 4).min(nw);
                if rows_s[w0..w1].iter().any(|&w| w != 0) {
                    freps[nf_live] = (f * GRANULE_FRAME_ROWS) as u16;
                    nf_live += 1;
                }
            }
            if nf_live > 0 && (nf_live as u32) * 2 < nframes {
                let mut bytes = 0u64;

                sift_r3_lazy_granule_load_framed(SiftR3LazyGranuleLoadFramedArgs {
                    rel: index.as_ptr(),
                    lg: ptr::from_mut(lg).cast(),
                    chunks: &ch,
                    n: 1,
                    rows: freps.as_ptr(),
                    nrows: nf_live as c_int,
                    sparse_decodes: ptr::null_mut(),
                    out: &mut bytes,
                })?;

                return Ok(true);
            }
        }
        {
            sift_f2d_lazy_granule_load_try(index, ptr::from_mut(lg).cast(), &ch, 1)?;
            Ok(lg.is_chunk_loaded(ch as usize))
        }
    }
}

#[inline]
fn cfilt_pred_col(cp: &CCfiltPred) -> c_int {
    // SAFETY: compiled `CCfiltPred` always borrows a live `CColPred`.
    unsafe { (*cp.pred).col }
}

/// Fuses adjacent/duplicate `FILTER_RANGE` predicates on the same column into a
/// single `[lo.max, hi.min]` `CCfiltPred`. Returns `false` if unsatisfiable.
pub(super) fn push_fused_cfilt(out: &mut Vec<CCfiltPred>, cp: CCfiltPred) -> bool {
    if cp.numeric && cp.ct.kind == FILTER_NONE {
        return false;
    }
    if cp.numeric && cp.ct.kind == FILTER_RANGE {
        let col = cfilt_pred_col(&cp);
        for prev in out.iter_mut() {
            if prev.numeric && prev.ct.kind == FILTER_RANGE && cfilt_pred_col(prev) == col {
                prev.ct.lo = prev.ct.lo.max(cp.ct.lo);
                prev.ct.hi = prev.ct.hi.min(cp.ct.hi);
                return prev.ct.lo <= prev.ct.hi;
            }
        }
    }
    out.push(cp);
    true
}

/// Evaluates `(col in [lo1, hi1]) OR (col in [lo2, hi2])` in a single pass over
/// a non-null integer chunk via `CcChunk::filter_live_two`.
/// Returns `Ok(None)` when the chunk cannot use the fast path (caller falls back).
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn eval_two_range_cfilt(
    vr: &CGranuleView,
    col: c_int,
    store: i32,
    lo1: i64,
    hi1: i64,
    lo2: i64,
    hi2: i64,
    rows: &[u64],
    nrows: u32,
    zmask: &mut [u64],
) -> Result<Option<bool>, sift_host::SiftError> {
    unsafe {
        if store != (SIFT_COLS_INT as i32) {
            return Ok(None);
        }
        let hdr = &*vr.hdr;
        if col < 0 || col + 1 >= i32::from(hdr.nchunks) {
            return Ok(None);
        }
        let rf_flags = crate::storage::abi::GranuleViewRef::from_ref(vr).chunk_refs()[(col + 1) as usize].flags;
        if (rf_flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS | SIFT_CHUNK_ELEMS)) != 0 {
            return Ok(None);
        }
        let mut c = chunk_zeroed();
        chunk_open_impl(vr, col + 1, &mut c)?;
        let res = (|| -> Result<Option<bool>, sift_host::SiftError> {
            let nw = (nrows as usize).div_ceil(64);
            let live_s = &rows[..nw];
            let out_s = &mut zmask[..nw];
            if (crate::storage::granule::dec::chunk_ref_flags(&c) & SIFT_CHUNK_ALL_NULL) != 0 {
                out_s.fill(0);
                return Ok(Some(false));
            }
            if !c.validity.is_null() {
                return Ok(None);
            }
            match c.enc {
                SIFT_CENC_INT_CONST => {
                    if c.body_len < 8 {
                        return Ok(None);
                    }
                    let mut kb = [0u8; 8];
                    sift_pg_base::guard::copy_opt(c.body.cast::<u8>(), kb.as_mut_ptr(), 8);
                    let key = i64::from_ne_bytes(kb);
                    let hit = (key >= lo1 && key <= hi1) || (key >= lo2 && key <= hi2);
                    if hit {
                        out_s.copy_from_slice(live_s);
                    } else {
                        out_s.fill(0);
                    }
                    Ok(Some(hit))
                }
                SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA | SIFT_CENC_RLE => {
                    if chunk_framed(&c) {
                        let ok =
                            sift_rs_frames_int_filter(Frames::open(&c), Some(live_s), out_s, |chunk, mask, _, out| {
                                if chunk.filter_live_two(lo1, hi1, lo2, hi2, mask, out).is_err() {
                                    return SIFT_CFILT_UNSUPPORTED;
                                }
                                SIFT_CFILT_BITS
                            })?;
                        if !ok {
                            return Ok(None);
                        }
                        return Ok(Some(true));
                    }
                    let chunk =
                        cc_blob_open_stack(sift_pg_base::guard::opt_slice(c.body.cast(), c.body_len as usize), nrows)?;
                    chunk.filter_live_two(lo1, hi1, lo2, hi2, Some(live_s), out_s)?;
                    Ok(Some(true))
                }
                SIFT_CENC_NUM64 if c.body_len >= 8 => {
                    let chunk = cc_blob_open_stack(
                        &sift_pg_base::guard::opt_slice(c.body.cast(), c.body_len as usize)[8..],
                        nrows,
                    )?;
                    chunk.filter_live_two(lo1, hi1, lo2, hi2, Some(live_s), out_s)?;
                    Ok(Some(true))
                }
                _ => Ok(None),
            }
        })();
        chunk_close_impl(&mut c);
        res
    }
}
