use super::*;
use crate::f2::storage::abi::consts::{
    SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_ELEMS, SIFT_CHUNK_HAS_KINDS,
    SIFT_CHUNK_HAS_OVERFLOW, SIFT_ENC_FRAMED, SIFT_ENC_MASK,
};
use crate::f2::storage::abi::granule::GRANULE_FRAME_ROWS;
use crate::f2::storage::abi::granule_gp::{
    CCfiltPred, FILTER_NONE, FILTER_RANGE, SIFT_CENC_INT_CONST, SIFT_CENC_INT_DELTA,
    SIFT_CENC_INT_FOR, SIFT_CENC_NUM64, SIFT_CENC_RLE, SIFT_CFILT_BITS, SIFT_CFILT_UNSUPPORTED,
    SIFT_COLS_INT, chunk_zeroed, sift_cc_rs_handle, view_hdr_chunks,
};
use crate::f2::storage::codec::core::RsCcHandle;
use crate::f2::storage::granule::dec::chunks::cc_blob_open_stack;
use crate::f2::storage::granule::dec::{chunk_close_impl, chunk_framed, chunk_open_impl};
use crate::f2::storage::granule::frame::sift_rs_frames_int_filter;
use crate::f2::storage::granule::part::read_exports::{
    SiftR3LazyGranuleLoadFramedArgs, sift_r3_lazy_granule_load_framed,
};
use crate::f2::storage::meta::daymask::sift_daymask_overlaps;
use crate::f2::storage::meta::key_marks::SiftKeyMarksC;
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

/// Extracts a sound union of `[lo, hi]` windows on `col` implied by `z`.
/// Returns `true` iff every row matching `z` must have a non-NULL `col` value
/// inside one of the returned intervals (an empty `out` means unsatisfiable).
pub(super) unsafe fn zone_test_time_windows(
    col: c_int,
    z: &CSiftColPrune,
    out: &mut Vec<(i64, i64)>,
) -> bool {
    unsafe {
        out.clear();
        if z.any {
            if !z.sip.is_null()
                || !z.set.is_null()
                || z.range_head > 0
                || (z.npreds <= 0 && z.nkids <= 0)
            {
                return false;
            }
            if z.npreds > 0 && !z.preds.is_null() {
                for k in 0..(z.npreds as usize) {
                    let mut ruse = false;
                    let (mut lo, mut hi) = (0i64, 0i64);
                    let sat = sift_f2_time_window_leaf(
                        col,
                        z.preds.add(k),
                        1,
                        &mut ruse,
                        &mut lo,
                        &mut hi,
                    );
                    if !sat {
                        continue;
                    }
                    if !ruse {
                        out.clear();
                        return false;
                    }
                    out.push((lo, hi));
                }
            }
            if z.nkids > 0 && !z.kids.is_null() {
                let mut sub = Vec::new();
                for kid in sift_pg_base::guard::opt_slice(z.kids, z.nkids.max(0) as usize) {
                    if !{ zone_test_time_windows(col, kid, &mut sub) } {
                        out.clear();
                        return false;
                    }
                    out.extend_from_slice(&sub);
                }
            }
            return true;
        }

        let mut constrained = false;
        if z.npreds > 0 && !z.preds.is_null() {
            let mut ruse = false;
            let (mut lo, mut hi) = (0i64, 0i64);
            let sat = sift_f2_time_window_leaf(col, z.preds, z.npreds, &mut ruse, &mut lo, &mut hi);
            if !sat {
                return true;
            }
            if ruse {
                out.push((lo, hi));
                constrained = true;
            }
        }
        if z.nkids > 0 && !z.kids.is_null() {
            let mut sub = Vec::new();
            for kid in sift_pg_base::guard::opt_slice(z.kids, z.nkids.max(0) as usize) {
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
}

/// Evaluates `SEC_TIME_DAYMASK` against `zone_tests` (including YoY `OR` date
/// windows). Prunes granule `at` only when all branches of a `zone_test` miss
/// the granule's daymask and the daymask column has no `col_delta`/exception.
pub(super) unsafe fn daymask_zone_tests_skip(
    pr: &CSiftF2PullPrune,
    dm: *const CSiftDaymask,
    at: u32,
) -> bool {
    unsafe {
        if dm.is_null() || pr.nzone_tests <= 0 || pr.zone_tests.is_null() {
            return false;
        }
        let dm_col = c_int::from((&*dm).col);
        if pr_has_exc(pr, at, dm_col, true) || pr_has_exc(pr, at, dm_col, false) {
            return false;
        }
        let mut wins = Vec::new();
        for z in sift_pg_base::guard::opt_slice(pr.zone_tests, pr.nzone_tests.max(0) as usize) {
            if zone_test_time_windows(dm_col, z, &mut wins) {
                let any_hit = wins
                    .iter()
                    .any(|&(lo, hi)| sift_daymask_overlaps(dm.cast(), at, lo, hi));
                if !any_hit {
                    return true;
                }
            }
        }
        false
    }
}

/// Clears dead 256-row frames from `rows` using `SEC_KEY_MARKS` v2 sub-granule
/// marks (key bounds + `sub_time_col` min/max) before loading chunks or running
/// `cfilt`. Safely skips `col_delta`-patched or exception granules.
/// Returns `Ok(false)` when every frame was pruned and `rows` is now all-zero.
pub(super) unsafe fn subgran_prune_rows(
    pr: &CSiftF2PullPrune,
    g: u32,
    rows: *mut u64,
    nrows: u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if pr.part.is_null() || nrows == 0 || (pr.npred <= 0 && pr.nzone_tests <= 0) {
            return Ok(true);
        }
        let f = sift_f2d_f2_rel(pr.index);
        let mut km_void = ptr::null();
        { sift_rs_part_key_marks(pr.index, pr.part, f.cast(), &mut km_void) }?;
        let km_ptr = km_void.cast::<SiftKeyMarksC>();
        if km_ptr.is_null() {
            return Ok(true);
        }
        let km = &*km_ptr;
        if !km.has_sub
            || km.sub_frame_rows != SIFT_KEY_SUBGRAN_ROWS
            || g >= km.ngranules
            || km.sub_off.is_null()
            || km.sub_base.is_null()
        {
            return Ok(true);
        }
        let (s0, s1) = (
            *km.sub_off.add(g as usize),
            *km.sub_off.add((g + 1) as usize),
        );
        let nf = s1.saturating_sub(s0);
        if nf == 0 || nf != nrows.div_ceil(u32::from(SIFT_KEY_SUBGRAN_ROWS)) {
            return Ok(true);
        }

        let part_gen = crate::f2::storage::part::base::part_part_gen(pr.part);
        let mut use_key = pr.npred > 0
            && part_gen >= pr.keys.trusted_gen
            && pr.plan.state == SIFT_KEY_PLAN_RANGES;
        if use_key {
            let spec = &(&*f).spec;
            let nsort = spec.nsort.max(0) as usize;
            for k in 0..nsort {
                let kcol = c_int::from(*spec.sort_cols.add(k));
                if pr_has_exc(pr, g, kcol, true) || pr_has_exc(pr, g, kcol, false) {
                    use_key = false;
                    break;
                }
            }
        }

        let mut top_time: Option<(i64, i64)> = None;
        let mut zt_times: Vec<Vec<(i64, i64)>> = Vec::new();
        if km.sub_time_col > 0 {
            let tcol = c_int::from(km.sub_time_col) - 1;
            if !pr_has_exc(pr, g, tcol, true) && !pr_has_exc(pr, g, tcol, false) {
                if pr.npred > 0 && !pr.pred.is_null() {
                    let mut ruse = false;
                    let (mut lo, mut hi) = (0i64, 0i64);
                    let sat = sift_f2_time_window_leaf(
                        tcol, pr.pred, pr.npred, &mut ruse, &mut lo, &mut hi,
                    );
                    if !sat {
                        sift_pg_base::guard::opt_slice_mut(rows, SIFT_CFILT_WORDS)
                            .fill(sift_pg_base::zero::FromZeros::new_zeroed());
                        return Ok(false);
                    }
                    if ruse {
                        top_time = Some((lo, hi));
                    }
                }
                if pr.nzone_tests > 0 && !pr.zone_tests.is_null() {
                    for z in sift_pg_base::guard::opt_slice(
                        pr.zone_tests,
                        pr.nzone_tests.max(0) as usize,
                    ) {
                        let mut wins = Vec::new();
                        if zone_test_time_windows(tcol, z, &mut wins) {
                            if wins.is_empty() {
                                sift_pg_base::guard::opt_slice_mut(rows, SIFT_CFILT_WORDS)
                                    .fill(sift_pg_base::zero::FromZeros::new_zeroed());
                                return Ok(false);
                            }
                            zt_times.push(wins);
                        }
                    }
                }
            }
        }

        let use_time = top_time.is_some() || !zt_times.is_empty();
        if !use_key && !use_time {
            return Ok(true);
        }

        let nw = (nrows as usize).div_ceil(64);
        let rows_s = sift_pg_base::guard::opt_slice_mut(rows, nw);
        if rows_s.len() < nw {
            return Ok(true);
        }
        let kb = usize::from(km.key_bytes);
        let stride = km.sub_stride as usize;
        let plan_ptr = ptr::from_ref(&pr.plan).cast();
        let mut any_alive = false;

        for fi in 0..nf {
            let w0 = (fi as usize) * 4;
            let w1 = (w0 + 4).min(nw);
            if rows_s[w0..w1].iter().all(|&w| w == 0) {
                continue;
            }
            let off = ((s0 + fi) as usize) * stride;
            let sub_ptr = km.sub_base.add(off);
            let mut keep = true;
            if use_key
                && !{ sift_key_plan_overlaps(plan_ptr, sub_ptr, sub_ptr.add(kb), km.key_bytes) }
            {
                keep = false;
            }
            if keep && use_time {
                let tmin = i64::from_le_bytes(*(sub_ptr.add(kb * 2).cast::<[u8; 8]>()));
                let tmax = i64::from_le_bytes(*(sub_ptr.add(kb * 2 + 8).cast::<[u8; 8]>()));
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
    index: *mut HostRel,
    lg: &mut CSiftLazyGranule,
    ch: c_int,
    rows: *const u64,
    nrows: u32,
    chunk_refs: *const CChunkRef,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if ch < 0 || (ch as u32) >= lg.nchunks {
            return Ok(false);
        }
        if *lg.loaded.add(ch as usize) {
            return Ok(true);
        }
        let cref = ptr::read_unaligned(chunk_refs.add(ch as usize));
        let base_enc = cref.enc & SIFT_ENC_MASK;
        let framed_int = (cref.enc & SIFT_ENC_FRAMED) != 0
            && (cref.flags & SIFT_CHUNK_ALL_VALID) != 0
            && matches!(
                base_enc,
                SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA | SIFT_CENC_RLE
            );
        if framed_int && nrows > 0 {
            let nw = (nrows as usize).div_ceil(64);
            let nframes = nrows.div_ceil(GRANULE_FRAME_ROWS);
            let rows_s = sift_pg_base::guard::opt_slice(rows, nw);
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
                    rel: index,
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
            Ok(*lg.loaded.add(ch as usize))
        }
    }
}

/// Fuses adjacent/duplicate `FILTER_RANGE` predicates on the same column into a
/// single `[lo.max, hi.min]` `CCfiltPred`. Returns `false` if unsatisfiable.
pub(super) fn push_fused_cfilt(out: &mut Vec<CCfiltPred>, cp: CCfiltPred) -> bool {
    if cp.numeric && cp.ct.kind == FILTER_NONE {
        return false;
    }
    if cp.numeric && cp.ct.kind == FILTER_RANGE {
        let col = unsafe { &*cp.pred }.col;
        for prev in out.iter_mut() {
            if prev.numeric && prev.ct.kind == FILTER_RANGE && unsafe { &*prev.pred }.col == col {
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
pub(super) unsafe fn eval_two_range_cfilt(
    v: *const CGranuleView,
    col: c_int,
    store: i32,
    lo1: i64,
    hi1: i64,
    lo2: i64,
    hi2: i64,
    rows: *const u64,
    nrows: u32,
    zmask: *mut u64,
) -> Result<Option<bool>, sift_host::SiftError> {
    unsafe {
        if store != (SIFT_COLS_INT as i32) {
            return Ok(None);
        }
        let vr = &*v;
        let hdr = &*vr.hdr;
        if col < 0 || col + 1 >= i32::from(hdr.nchunks) {
            return Ok(None);
        }
        let rf_flags = (*view_hdr_chunks(vr).add((col + 1) as usize)).flags;
        if (rf_flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS | SIFT_CHUNK_ELEMS)) != 0 {
            return Ok(None);
        }
        let mut c = chunk_zeroed();
        chunk_open_impl(vr, col + 1, &mut c)?;
        let res = (|| -> Result<Option<bool>, sift_host::SiftError> {
            let nw = (nrows as usize).div_ceil(64);
            if ({ (&*c.ref_).flags } & SIFT_CHUNK_ALL_NULL) != 0 {
                sift_pg_base::guard::opt_slice_mut(zmask, nw)
                    .fill(sift_pg_base::zero::FromZeros::new_zeroed());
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
                        sift_pg_base::guard::copy_opt(rows, zmask, nw);
                    } else {
                        sift_pg_base::guard::opt_slice_mut(zmask, nw)
                            .fill(sift_pg_base::zero::FromZeros::new_zeroed());
                    }
                    Ok(Some(hit))
                }
                SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA | SIFT_CENC_RLE => {
                    if chunk_framed(&c) {
                        let mut ok = false;

                        sift_rs_frames_int_filter(
                            &c,
                            rows,
                            zmask,
                            |cc, cnt, flive, _flive_nn, fdense| {
                                let rs = sift_cc_rs_handle(cc.cast());
                                if rs.is_null() {
                                    return SIFT_CFILT_UNSUPPORTED;
                                }
                                let handle = &*rs.cast::<RsCcHandle>();
                                let nw = (cnt as usize).div_ceil(64);
                                let out = sift_pg_base::guard::opt_slice_mut(fdense, nw);
                                let live_s = (!flive.is_null())
                                    .then(|| sift_pg_base::guard::opt_slice(flive, nw));
                                if handle
                                    .chunk
                                    .filter_live_two(lo1, hi1, lo2, hi2, live_s, out)
                                    .is_err()
                                {
                                    return SIFT_CFILT_UNSUPPORTED;
                                }
                                SIFT_CFILT_BITS
                            },
                            &mut ok,
                        )?;

                        if !ok {
                            return Ok(None);
                        }
                        return Ok(Some(true));
                    }
                    let chunk = cc_blob_open_stack(c.body, c.body_len, nrows)?;
                    let live_s = sift_pg_base::guard::opt_slice(rows, nw);
                    let out_s = sift_pg_base::guard::opt_slice_mut(zmask, nw);
                    chunk.filter_live_two(lo1, hi1, lo2, hi2, Some(live_s), out_s)?;
                    Ok(Some(true))
                }
                SIFT_CENC_NUM64 if c.body_len >= 8 => {
                    let chunk = cc_blob_open_stack(c.body.add(8), c.body_len - 8, nrows)?;
                    let live_s = sift_pg_base::guard::opt_slice(rows, nw);
                    let out_s = sift_pg_base::guard::opt_slice_mut(zmask, nw);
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
