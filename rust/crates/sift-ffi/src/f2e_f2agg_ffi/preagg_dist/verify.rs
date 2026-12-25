use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;

use crate::f2_part_l0_ffi::zone_verdict::{SiftColPred, SiftZone, ZoneVerdict};
use crate::f2e_f2agg_ffi::preagg_elem::{
    CSiftPreaggGranPrefix, CSiftPreaggPredBind, cell_preds_pass_inner, dim_passes_inner,
    sift_agg_preagg_find_dim, sift_agg_preagg_range_match_month,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::f2e_f2agg_ffi::pred::CSiftPredSet;
use crate::f2e_f2agg_ffi::{host_alloc_in, host_realloc_ptr};

use super::bind::{cal_value_inner, vqual_cell_verdict};
use super::*;

unsafe fn vq_pred_col_ok(
    o: &CSiftF2GranOffer,
    pbind: &CSiftPreaggPredBind,
    dim: c_int,
    col: c_int,
) -> bool {
    // SAFETY: `col` indexes `o.phys`.
    let phys = unsafe { o.offer_leaf(col) };
    if dim < 0 || phys < 0 {
        return false;
    }
    if !o.gd.is_null() {
        // SAFETY: checks exceptions.
        return !unsafe { sift_f2_exc_has(pbind.exc.cast(), pbind.nexc, o.g, phys) };
    }
    // SAFETY: non-throwing accessor.
    let ng = unsafe { crate::f2e_f2agg_ffi::desc_ngranules(o.desc.cast()) };
    for g in 0..ng {
        // SAFETY: checks exceptions.
        if unsafe { sift_f2_exc_has(pbind.exc.cast(), pbind.nexc, g, phys) } {
            return false;
        }
    }
    true
}

unsafe fn vq_preds_ok(
    o: &CSiftF2GranOffer,
    pbind: &CSiftPreaggPredBind,
    eb: &CSiftPreaggElemBind,
) -> bool {
    if eb.vq.is_null() {
        return true;
    }
    // SAFETY: `eb.vq` is non-null.
    let vqr = unsafe { &*eb.vq };
    for k in 0..vqr.nexcl.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize {
        // SAFETY: checks exclusion predicate column.
        if !unsafe { vq_pred_col_ok(o, pbind, eb.excl_dim[k], vqr.excl[k].col) } {
            return false;
        }
    }
    for k in 0..vqr.ndpred.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize {
        // SAFETY: checks dict predicate column.
        if !unsafe { vq_pred_col_ok(o, pbind, eb.dpred_dim[k], vqr.dpred[k].col) } {
            return false;
        }
    }
    true
}

/// Runs post-visibility vqual, calendar, and range-month checks for an offered granule
/// (`sift_agg_preagg_elem_post_vis_ok`).
///
/// # Safety
/// All pointers must match `sift_agg_preagg_elem_post_vis_ok`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_elem_post_vis_ok(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    cd: *const CSiftPreaggCubeDesc,
    rdim: *const c_void,
    range_leaf: c_int,
    month_leaf: c_int,
    distinct_pay: bool,
    rpay: *const c_int,
    nkeys: c_int,
    pbind: *const CSiftPreaggPredBind,
    eb: *mut CSiftPreaggElemBind,
    use_vq_cells: *mut bool,
    use_month_cells: *mut bool,
    has_const_month: *mut bool,
    const_month: *mut i64,
    pruned: *mut bool,
    match_rows: *mut *mut u32,
    match_cap: *mut u32,
    nmatch: *mut u32,
) -> bool {
    // SAFETY: output pointers are valid.
    unsafe {
        *use_vq_cells = false;
        *use_month_cells = false;
        *has_const_month = false;
        *const_month = 0;
        *pruned = false;
        *nmatch = 1;
    }
    if o.is_null() || pbind.is_null() || eb.is_null() {
        return false;
    }
    // SAFETY: pointers are non-null.
    let or = unsafe { &*o };
    // SAFETY: `pbind` is valid.
    let pbr = unsafe { &*pbind };
    // SAFETY: `eb` is valid.
    let ebr = unsafe { &mut *eb };

    if !ebr.vq.is_null() {
        // SAFETY: `ebr.vq` is non-null.
        let vqr = unsafe { &*ebr.vq };
        if !vqr.always_true && !ebr.vq_implied {
            if or.gd.is_null() {
                if ebr.vq_month_dim < 0 {
                    return false;
                }
                // SAFETY: non-throwing accessor.
                let ng = unsafe { crate::f2e_f2agg_ffi::desc_ngranules(or.desc.cast()) };
                for g in 0..ng {
                    // SAFETY: checks exceptions.
                    if unsafe { sift_f2_exc_has(pbr.exc.cast(), pbr.nexc, g, vqr.leaf) } {
                        return false;
                    }
                }
                // SAFETY: `use_vq_cells` is valid.
                unsafe { *use_vq_cells = true };
            } else {
                // SAFETY: checks exceptions.
                let exc = unsafe { sift_f2_exc_has(pbr.exc.cast(), pbr.nexc, or.g, vqr.leaf) };
                if !ebr.vq_zones_done {
                    // SAFETY: reads/caches zones.
                    ebr.vq_zones = unsafe { sift_agg_preagg_read_zones(o, pcx, vqr.leaf) };
                    ebr.vq_zones_done = true;
                }
                let zp = if ebr.vq_zones.is_null() {
                    ptr::null()
                } else {
                    // SAFETY: `or.g` indexes `ebr.vq_zones`.
                    unsafe { ebr.vq_zones.add(or.g as usize) }
                };
                // SAFETY: non-throwing accessor.
                let nrows = unsafe { crate::f2e_f2agg_ffi::gd_nrows(or.gd.cast()) } as u16;
                // SAFETY: evaluates vqual on zone.
                let zv = unsafe { sift_agg_preagg_vqual_zone(ebr.vq, zp, nrows, exc) };
                if zv == ZoneVerdict::ZNone {
                    // SAFETY: `pruned` is valid.
                    unsafe { *pruned = true };
                    return true;
                }
                if zv == ZoneVerdict::ZMaybe {
                    if ebr.vq_month_dim < 0 {
                        return false;
                    }
                    // SAFETY: `use_vq_cells` is valid.
                    unsafe { *use_vq_cells = true };
                }
            }
        }
    }
    // SAFETY: checks vqual pred columns.
    if !unsafe { vq_preds_ok(or, pbr, ebr) } {
        return false;
    }
    // SAFETY: checks calendar constant optimization.
    if !unsafe {
        sift_agg_preagg_elem_cal_ok(o, pcx, month_leaf, pbind, eb, has_const_month, const_month)
    } {
        return false;
    }
    if !rdim.is_null() {
        // SAFETY: runs range-month matching.
        if !unsafe {
            sift_agg_preagg_range_match_month(
                o,
                pcx,
                rdim,
                range_leaf,
                cd,
                ebr.range_month_dim,
                pbind.cast_mut(),
                distinct_pay,
                rpay,
                nkeys,
                use_month_cells,
                match_rows,
                match_cap,
                nmatch,
            )
        } {
            return false;
        }
        // SAFETY: `nmatch` and `use_month_cells` are valid.
        if unsafe { *nmatch == 0 && !*use_month_cells } {
            // SAFETY: `pruned` is valid.
            unsafe { *pruned = true };
            return true;
        }
    }
    true
}

/// Appends a large exact-set star filter dimension to `fdims` (`sift_agg_preagg_add_filter_dim`).
///
/// # Safety
/// `dim`, `fdims`, and `nfdims` must be valid pointers.
pub unsafe fn sift_agg_preagg_add_filter_dim(
    dim: *const c_void,
    raw_leaf: c_int,
    fdims: *mut CSiftPreaggFilterDim,
    nfdims: *mut c_int,
) -> bool {
    if dim.is_null() || fdims.is_null() || nfdims.is_null() {
        return false;
    }
    // SAFETY: `nfdims` is valid.
    let n = unsafe { *nfdims };
    if (n as usize) >= SIFT_STAR_MAX_DIMS {
        return false;
    }
    // SAFETY: non-throwing C helper checks `null_safe == 0`, `SSP_EXACT`, and `nkeys > point_values`.
    if !unsafe { sift_f2e_pg_star_push_exact_exceeds_point(dim) } {
        return false;
    }
    // SAFETY: `n < SIFT_STAR_MAX_DIMS` within `fdims`.
    unsafe {
        *fdims.add(n as usize) = CSiftPreaggFilterDim { dim, raw_leaf };
        *nfdims = n + 1;
    }
    true
}

/// Checks that all keys of `dim` are `SSC_INT` referencing `slot` (`sift_agg_preagg_dim_keys_ok`).
///
/// # Safety
/// `dim` and `fslots` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_dim_keys_ok(
    dim: *const c_void,
    fslots: *const c_int,
    slot: c_int,
) -> bool {
    if dim.is_null() || fslots.is_null() {
        return false;
    }
    // SAFETY: non-throwing C check on `SiftStarDim.shape`.
    unsafe { crate::f2e_f2agg_ffi::star_dim_int_keys_ok(dim, fslots, slot) }
}

/// Checks whether a semi/filter star dim is already pushed into `preds` or can be added to `fdims`
/// (`sift_agg_preagg_dim_filter_ok`).
///
/// # Safety
/// All pointers must match `sift_agg_preagg_dim_filter_ok`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_dim_filter_ok(
    dim: *const c_void,
    fslots: *const c_int,
    slot: c_int,
    raw_leaf: c_int,
    preds: *const SiftColPred,
    npred: c_int,
    allow_eq: bool,
    fdims: *mut CSiftPreaggFilterDim,
    nfdims: *mut c_int,
) -> bool {
    // SAFETY: checks integer key compatibility.
    if !unsafe { sift_agg_preagg_dim_keys_ok(dim, fslots, slot) } {
        return false;
    }
    for k in 0..npred.max(0) as usize {
        // SAFETY: `k < npred`.
        let pk = unsafe { preds.add(k) };
        // SAFETY: `pk` is valid.
        let pr = unsafe { &*pk };
        if pr.col == raw_leaf && (pr.op == SIFT_COLOP_IN || (allow_eq && pr.op == SIFT_COLOP_EQ)) {
            // SAFETY: `pk` and `dim` are valid.
            if unsafe { sift_f2_unnest_in_dim_keys(pk.cast(), dim) } {
                return true;
            }
        }
    }
    // SAFETY: delegates to `sift_agg_preagg_add_filter_dim`.
    unsafe { sift_agg_preagg_add_filter_dim(dim, raw_leaf, fdims, nfdims) }
}

/// Binds filter star dimensions to cube dimensions in `eb->fdim_cube[]`
/// (`sift_agg_preagg_elem_bind_fdims`).
///
/// # Safety
/// `o`, `cd`, `fdims` (`nfdims`), and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_elem_bind_fdims(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    fdims: *const CSiftPreaggFilterDim,
    nfdims: c_int,
    eb: *mut CSiftPreaggElemBind,
) -> bool {
    if o.is_null() || cd.is_null() || eb.is_null() {
        return false;
    }
    // SAFETY: pointers are valid.
    let or = unsafe { &*o };
    // SAFETY: `eb` is valid.
    let ebr = unsafe { &mut *eb };
    ebr.fdims = fdims;
    ebr.nfdims = nfdims;
    for i in 0..nfdims.clamp(0, SIFT_STAR_MAX_DIMS as c_int) as usize {
        // SAFETY: `i < nfdims`.
        let raw_leaf = unsafe { (*fdims.add(i)).raw_leaf };
        // SAFETY: `raw_leaf` indexes `or.phys`.
        let phys = unsafe { or.offer_leaf(raw_leaf) };
        let fd = if phys >= 0 {
            // SAFETY: `cd` is valid.
            unsafe { sift_agg_preagg_find_dim(cd, phys) }
        } else {
            -1
        };
        if fd < 0 {
            return false;
        }
        ebr.fdim_cube[i] = fd;
    }
    true
}

/// Fast inline helper for `sift_agg_preagg_elem_cell_passes` so internal callers inline
/// predicate and filter checks without C-ABI call boundaries.
///
/// # Safety
/// All pointers must match `sift_agg_preagg_elem_cell_passes`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn elem_cell_passes_inner(
    o: *const CSiftF2GranOffer,
    preds: *const SiftColPred,
    npred: c_int,
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    grp: *const CSiftPreaggGroupHdr,
    pbind: *const CSiftPreaggPredBind,
    eb: *const CSiftPreaggElemBind,
    psets: *mut CSiftPredSet,
    key_dim: c_int,
    is_per_fact: bool,
    use_vq_cells: bool,
) -> bool {
    if cd.is_null() || grp.is_null() || pbind.is_null() || eb.is_null() {
        return false;
    }
    // SAFETY: pointers are valid.
    let cdr = unsafe { &*cd };
    // SAFETY: `grp` is valid.
    let gr = unsafe { &*grp };
    // SAFETY: `pbind` is valid.
    let pbr = unsafe { &*pbind };
    // SAFETY: `eb` is valid.
    let ebr = unsafe { &*eb };

    if is_per_fact {
        // SAFETY: per-fact count sits at `pag_fact_count_offset(cdr)` bytes past `grp`.
        let fc = unsafe {
            *grp.cast::<u8>()
                .add(pag_fact_count_offset(cdr))
                .cast::<u64>()
        };
        if fc == 0 {
            return false;
        }
    }
    if !is_per_fact && key_dim >= 0 && ((gr.dim_null_mask >> (key_dim as u32)) & 1) != 0 {
        return false;
    }
    if pbr.nf_dim >= 0 {
        let nf_idx = pbr.nf_dim as usize;
        if pbr.nf_want > 1 || (gr.keys[nf_idx] != 0) != (pbr.nf_want == 1) {
            return false;
        }
    }
    for i in 0..ebr.nfdims.clamp(0, SIFT_STAR_MAX_DIMS as c_int) as usize {
        let fd = ebr.fdim_cube[i];
        if fd < 0 || ((gr.dim_null_mask >> (fd as u32)) & 1) != 0 {
            return false;
        }
        // SAFETY: `i < ebr.nfdims` within `ebr.fdims`.
        let fdim = unsafe { (*ebr.fdims.add(i)).dim };
        // SAFETY: non-throwing C probe into `SiftStarDim`.
        if fdim.is_null()
            || !unsafe { crate::f2e_f2agg_ffi::star_dim_has(fdim, gr.keys[fd as usize]) }
        {
            return false;
        }
    }
    // SAFETY: evaluates bound dimension predicates inline.
    if !unsafe { cell_preds_pass_inner(o, preds, npred, cd, dicts, grp, ebr.pred_dim, psets) } {
        return false;
    }
    if !ebr.vq.is_null() {
        // SAFETY: `ebr.vq` is non-null.
        let vqr = unsafe { &*ebr.vq };
        for k in 0..vqr.nexcl.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize {
            let d = ebr.excl_dim[k];
            if d >= 0 {
                let ps = if ebr.excl_psets.is_null() {
                    ptr::null_mut()
                } else {
                    // SAFETY: `k < vqr.nexcl`.
                    unsafe { ebr.excl_psets.add(k) }
                };
                // SAFETY: evaluates exclusion predicate on dimension `d` inline.
                if !unsafe { dim_passes_inner(cd, dicts, grp, d, &vqr.excl[k], ps) } {
                    return false;
                }
            }
        }
        let ndpred = vqr.ndpred.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize;
        if ndpred > 0 {
            // SAFETY: mirrors C `unconstify(SiftPreaggElemBind *, eb)` lazy mask cache.
            let mut_eb = unsafe { &mut *eb.cast_mut() };
            if mut_eb.dpred_masks.is_null() {
                // SAFETY: allocates zeroed mask cache in `CurrentMemoryContext`.
                mut_eb.dpred_masks = unsafe {
                    host_alloc_in(
                        ptr::null_mut(),
                        ndpred * size_of::<CSiftPreaggDictMask>(),
                        8,
                        true,
                    )
                }
                .cast::<CSiftPreaggDictMask>();
                if mut_eb.dpred_masks.is_null() {
                    return false;
                }
            }
            for k in 0..ndpred {
                let d = ebr.dpred_dim[k];
                if d < 0 {
                    continue;
                }
                let du = d as usize;
                // SAFETY: `k < ndpred` within `mut_eb.dpred_masks`.
                let mask = unsafe { &mut *mut_eb.dpred_masks.add(k) };
                // SAFETY: `du < cd.ndims` within `dicts`.
                let dict_ptr = unsafe { &raw const (*dicts.add(du)).d };
                if mask.dict != dict_ptr {
                    // SAFETY: evaluates dict predicate mask in `CurrentMemoryContext`.
                    unsafe {
                        sift_agg_preagg_dpred_eval_mask(
                            &vqr.dpred[k],
                            dict_ptr,
                            mask,
                            ptr::null_mut(),
                        );
                    }
                }
                if ((gr.dim_null_mask >> du) & 1) != 0 {
                    if !mask.null_pass {
                        return false;
                    }
                } else {
                    // SAFETY: `dict_ptr` is valid.
                    let dn = unsafe { (*dict_ptr).n };
                    let key = gr.keys[du];
                    if key < 0 || (key as u64) >= u64::from(dn) {
                        return false;
                    }
                    let code = key as u32;
                    if code >= mask.n || mask.bits.is_null() {
                        return false;
                    }
                    // SAFETY: `(code >> 6)` is within `mask.bits`.
                    let word = unsafe { *mask.bits.add((code >> 6) as usize) };
                    if ((word >> (code & 63)) & 1) == 0 {
                        return false;
                    }
                }
            }
        }
        if use_vq_cells {
            if ebr.vq_month_dim < 0 || ((gr.dim_null_mask >> (ebr.vq_month_dim as u32)) & 1) != 0 {
                return false;
            }
            // SAFETY: checks vqual verdict on cell.
            if unsafe { vqual_cell_verdict(vqr, cdr, gr, ebr.vq_month_dim) } != ZoneVerdict::ZAll {
                return false;
            }
        }
    }
    true
}

/// Tests whether cell `grp` passes all element/fact/vqual/dpred filters
/// (`sift_agg_preagg_elem_cell_passes`).
///
/// # Safety
/// All pointers must match `sift_agg_preagg_elem_cell_passes`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_elem_cell_passes(
    o: *const CSiftF2GranOffer,
    preds: *const SiftColPred,
    npred: c_int,
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    grp: *const CSiftPreaggGroupHdr,
    pbind: *const CSiftPreaggPredBind,
    eb: *const CSiftPreaggElemBind,
    psets: *mut CSiftPredSet,
    key_dim: c_int,
    is_per_fact: bool,
    use_vq_cells: bool,
) -> bool {
    // SAFETY: forwards to `elem_cell_passes_inner`.
    unsafe {
        elem_cell_passes_inner(
            o,
            preds,
            npred,
            cd,
            dicts,
            grp,
            pbind,
            eb,
            psets,
            key_dim,
            is_per_fact,
            use_vq_cells,
        )
    }
}

/// Pre-verifies that no passing cell has `Z_MAYBE` on vqual or invalid timezone truncation
/// (`sift_agg_preagg_elem_verify_cells`).
///
/// # Safety
/// All pointers must match `sift_agg_preagg_elem_verify_cells`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_elem_verify_cells(
    o: *const CSiftF2GranOffer,
    preds: *const SiftColPred,
    npred: c_int,
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    gran: *const CSiftPreaggGranPrefix,
    pbind: *const CSiftPreaggPredBind,
    eb: *const CSiftPreaggElemBind,
    psets: *mut CSiftPredSet,
    key_dim: c_int,
    is_per_fact: bool,
    use_vq_cells: bool,
    check_month_tz: bool,
) -> bool {
    if !use_vq_cells && !check_month_tz {
        return true;
    }
    if cd.is_null() || gran.is_null() || eb.is_null() {
        return false;
    }
    // SAFETY: pointers are valid.
    let cdr = unsafe { &*cd };
    // SAFETY: `gran` is valid.
    let granr = unsafe { &*gran };
    // SAFETY: `eb` is valid.
    let ebr = unsafe { &*eb };
    let csize = pag_cell_size(cdr);
    let base = granr.cells.cast::<u8>();
    let mut last_ok_cal_key: Option<i64> = None;

    for c in 0..granr.ncells as usize {
        // SAFETY: cell `c` lies within `granr.cells`.
        let grp = unsafe { base.add(c * csize) }.cast::<CSiftPreaggGroupHdr>();
        // SAFETY: `grp` is valid.
        let empty = unsafe { (*grp).row_count } == 0;
        if empty
            // SAFETY: tests whether cell passes filters inline.
            || !unsafe {
                elem_cell_passes_inner(
                    o,
                    preds,
                    npred,
                    cd,
                    dicts,
                    grp,
                    pbind,
                    eb,
                    psets,
                    key_dim,
                    is_per_fact,
                    false,
                )
            }
        {
            continue;
        }
        // SAFETY: `grp` is valid.
        let gr = unsafe { &*grp };
        if use_vq_cells && !ebr.vq.is_null() {
            if ebr.vq_month_dim < 0 || ((gr.dim_null_mask >> (ebr.vq_month_dim as u32)) & 1) != 0 {
                continue;
            }
            // SAFETY: `ebr.vq` is non-null.
            let mv = unsafe { vqual_cell_verdict(&*ebr.vq, cdr, gr, ebr.vq_month_dim) };
            if mv == ZoneVerdict::ZMaybe {
                return false;
            }
            if mv != ZoneVerdict::ZAll {
                continue;
            }
        }
        if check_month_tz
            && ebr.month_key_dim >= 0
            && ((gr.dim_null_mask >> (ebr.month_key_dim as u32)) & 1) == 0
        {
            let cal_key = gr.keys[ebr.month_key_dim as usize];
            if last_ok_cal_key != Some(cal_key) {
                let mut dummy = 0i64;
                let date_src = if ebr.cal_stride != 0 {
                    ebr.cal_date_source
                } else {
                    true
                };
                // SAFETY: validates calendar value under session timezone.
                if !unsafe {
                    cal_value_inner(
                        cd,
                        grp,
                        ebr.month_key_dim,
                        ebr.cal_stride,
                        ebr.cal_typid,
                        date_src,
                        true,
                        &mut dummy,
                    )
                } {
                    return false;
                }
                last_ok_cal_key = Some(cal_key);
            }
        }
    }
    true
}

/// Grows `*dvals` in memory context `cx` to hold at least `need` `i64`s
/// (`sift_agg_preagg_dist_dvals_grow`).
///
/// # Safety
/// `dvals` and `cap` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_dist_dvals_grow(
    cx: *mut HostMemCtx,
    dvals: *mut *mut i64,
    cap: *mut u32,
    need: u32,
) {
    if dvals.is_null() || cap.is_null() {
        return;
    }
    // SAFETY: `cap` is valid.
    if need <= unsafe { *cap } {
        return;
    }
    let bytes = (need as usize) * size_of::<i64>();
    // SAFETY: `dvals` is valid.
    let old_ptr = unsafe { *dvals };
    let new_ptr = if old_ptr.is_null() {
        // SAFETY: allocates in `cx`.
        unsafe { host_alloc_in(cx, bytes, 8, false) }
    } else {
        // SAFETY: reallocates existing host allocation.
        unsafe { host_realloc_ptr(old_ptr.cast::<c_void>(), bytes) }
    }
    .cast::<i64>();
    if !new_ptr.is_null() {
        // SAFETY: updates caller pointers.
        unsafe {
            *dvals = new_ptr;
            *cap = need;
        }
    }
}

/// Writes one cell's truncated calendar key into lane `n` of `data` and sets `valid` bit `n`
/// (`sift_agg_preagg_month_vec_put`).
///
/// # Safety
/// `data`, `valid`, `cd`, `eb`, and `grp` must be valid for lane `n`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_month_vec_put(
    data: *mut c_void,
    valid: *mut u64,
    i32_lane: bool,
    cd: *const CSiftPreaggCubeDesc,
    eb: *const CSiftPreaggElemBind,
    has_const: bool,
    const_month: i64,
    grp: *const CSiftPreaggGroupHdr,
    n: u32,
) {
    let mut val = const_month;
    if !has_const {
        if eb.is_null() || grp.is_null() {
            return;
        }
        // SAFETY: `eb` and `grp` are non-null.
        let ebr = unsafe { &*eb };
        // SAFETY: `grp` is non-null.
        let gr = unsafe { &*grp };
        if ebr.month_key_dim < 0 || ((gr.dim_null_mask >> (ebr.month_key_dim as u32)) & 1) != 0 {
            return;
        }
        let date_src = if ebr.cal_stride != 0 {
            ebr.cal_date_source
        } else {
            true
        };
        // SAFETY: computes verified calendar value inline.
        if !unsafe {
            cal_value_inner(
                cd,
                grp,
                ebr.month_key_dim,
                ebr.cal_stride,
                ebr.cal_typid,
                date_src,
                false,
                &mut val,
            )
        } {
            return;
        }
    }
    let idx = n as usize;
    if i32_lane {
        // SAFETY: `idx` is within `data`.
        unsafe { *data.cast::<i32>().add(idx) = val as i32 };
    } else {
        // SAFETY: `idx` is within `data`.
        unsafe { *data.cast::<i64>().add(idx) = val };
    }
    // SAFETY: `idx >> 6` is within `valid`.
    unsafe { *valid.add(idx >> 6) |= 1u64 << (idx & 63) };
}

/// Allocates per-predicate arrays in `pbind` (`sift_agg_preagg_pred_bind_alloc`).
///
/// # Safety
/// `pbind` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_pred_bind_alloc(
    pbind: *mut CSiftPreaggPredBind,
    npred: c_int,
    zones: bool,
) {
    if pbind.is_null() {
        return;
    }
    // SAFETY: `pbind` is non-null.
    let pbr = unsafe { &mut *pbind };
    let n = npred.max(1) as usize;
    // SAFETY: allocates arrays in `CurrentMemoryContext`.
    pbr.pred_nf_dim =
        unsafe { host_alloc_in(ptr::null_mut(), n * size_of::<c_int>(), 4, false) }.cast::<c_int>();
    // SAFETY: allocates byte array in `CurrentMemoryContext`.
    pbr.pred_nf_want = unsafe { host_alloc_in(ptr::null_mut(), n, 1, false) }.cast::<u8>();
    if zones {
        // SAFETY: allocates zeroed pointer array in `CurrentMemoryContext`.
        pbr.pred_zones =
            unsafe { host_alloc_in(ptr::null_mut(), n * size_of::<*const SiftZone>(), 8, true) }
                .cast::<*const SiftZone>();
        // SAFETY: allocates zeroed bool array in `CurrentMemoryContext`.
        pbr.pred_zones_done = unsafe { host_alloc_in(ptr::null_mut(), n, 1, true) }.cast::<bool>();
    }
}
