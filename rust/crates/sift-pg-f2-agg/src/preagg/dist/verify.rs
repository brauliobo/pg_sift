use super::bind::{cal_value_inner, vqual_cell_verdict};
use super::*;
use crate::preagg::cells::view::StoredCell;
use crate::preagg::elem::range::{MatchRows, PeriodMatch, match_periods};
use crate::preagg::elem::{CSiftPreaggPredBind, cell_preds_pass_inner, dim_passes_inner, sift_agg_preagg_find_dim};
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::source::pred::CSiftPredSet;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_agg_exec::shared::plan::abi_star::CSiftStarDim;
use sift_pg_agg_plan::plan::abi::star::CSiftStarPush;
use sift_pg_agg_plan::plan::star::push::star_push;
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::abi::consts::SSP_EXACT;
use sift_pg_base::c::sift_host_limit_get;
use sift_pg_base::pg::{
    gateway::repalloc_checked,
    mem::{alloc_typed, palloc_aligned_in_checked},
};
use sift_pg_f2_storage::consts::SIFT_POINT_MAX_VALUES;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone, ZoneVerdict};
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
fn vq_pred_col_ok(o: &GranuleOffer<'_>, pbind: &CSiftPreaggPredBind, dim: c_int, col: c_int) -> bool {
    unsafe {
        let phys = o.leaf(col);
        if dim < 0 || phys < 0 {
            return false;
        }
        if o.gd().is_some() {
            return !sift_f2_exc_has(pbind.exc.cast(), pbind.nexc, o.g(), phys);
        }
        let ng = o.ngranules();
        for g in 0..ng {
            if sift_f2_exc_has(pbind.exc.cast(), pbind.nexc, g, phys) {
                return false;
            }
        }
        true
    }
}
fn vq_preds_ok(o: &GranuleOffer<'_>, pbind: &CSiftPreaggPredBind, eb: &CSiftPreaggElemBind) -> bool {
    unsafe {
        if eb.vq.is_null() {
            return true;
        }
        let vqr = &*eb.vq;
        for k in 0..vqr.nexcl.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize {
            if !vq_pred_col_ok(o, pbind, eb.excl_dim[k], vqr.excl[k].col) {
                return false;
            }
        }
        for k in 0..vqr.ndpred.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize {
            if !vq_pred_col_ok(o, pbind, eb.dpred_dim[k], vqr.dpred[k].leaf) {
                return false;
            }
        }
        true
    }
}
/// How the stored cells of a granule answer: which filters each cell still has to pass, and what they all share.
#[derive(Copy, Clone, Debug, Default)]
pub struct CellMode {
    pub vq_cells: bool,
    pub month_cells: bool,
    pub const_month: Option<i64>,
    pub nmatch: u32,
    /// No row of the granule passes.
    pub pruned: bool,
}
/// `None` when the stored cells of the granule cannot answer.
///
/// # Safety
/// `cx` is valid and outlives `rows` and the zones that `pbind` and `eb` keep; the offer describes an open part.
pub(crate) unsafe fn cell_mode(
    or: &GranuleOffer<'_>,
    cx: *mut HostMemCtx,
    cube: &CSiftPreaggCubeDesc,
    rdim: Option<StarDimView<'_>>,
    range_leaf: c_int,
    month_leaf: c_int,
    distinct: Option<&[c_int]>,
    pbind: &mut CSiftPreaggPredBind,
    eb: &mut CSiftPreaggElemBind,
    rows: &mut MatchRows,
) -> Result<Option<CellMode>, SiftError> {
    unsafe {
        let mut mode = CellMode { nmatch: 1, ..CellMode::default() };
        if let Some(vq) = eb.vq.as_ref()
            && !vq.always_true
            && !eb.vq_implied
        {
            if or.gd().is_none() {
                let ng = or.ngranules();
                if eb.vq_month_dim < 0 || (0..ng).any(|g| sift_f2_exc_has(pbind.exc.cast(), pbind.nexc, g, vq.leaf)) {
                    return Ok(None);
                }
                mode.vq_cells = true;
            } else {
                let exc = sift_f2_exc_has(pbind.exc.cast(), pbind.nexc, or.g(), vq.leaf);
                if !eb.vq_zones_done {
                    eb.vq_zones = sift_agg_preagg_read_zones(or, cx, vq.leaf);
                    eb.vq_zones_done = true;
                }
                let zone = if eb.vq_zones.is_null() { ptr::null() } else { eb.vq_zones.add(or.g() as usize) };
                let nrows = or.granule_rows() as u16;
                match sift_agg_preagg_vqual_zone(eb.vq, zone, nrows, exc) {
                    ZoneVerdict::ZNone => return Ok(Some(CellMode { pruned: true, ..mode })),
                    ZoneVerdict::ZMaybe if eb.vq_month_dim < 0 => return Ok(None),
                    ZoneVerdict::ZMaybe => mode.vq_cells = true,
                    ZoneVerdict::ZAll => {}
                }
            }
        }
        if !vq_preds_ok(or, pbind, eb) {
            return Ok(None);
        }
        let (mut has_const, mut month) = (false, 0);
        if !sift_agg_preagg_elem_cal_ok(or, cx, month_leaf, pbind, eb, &mut has_const, &mut month) {
            return Ok(None);
        }
        mode.const_month = has_const.then_some(month);
        if let Some(dim) = rdim {
            let date = eb.range_month_dim;
            match match_periods(or, cx, dim, range_leaf, cube, date, pbind, distinct, rows)? {
                None => return Ok(None),
                Some(PeriodMatch::Rows(n)) => (mode.nmatch, mode.pruned) = (n, n == 0),
                Some(PeriodMatch::PerCell) => (mode.nmatch, mode.month_cells) = (0, true),
            }
        }
        Ok(Some(mode))
    }
}
pub unsafe fn sift_agg_preagg_add_filter_dim(
    dim: *const c_void,
    raw_leaf: c_int,
    fdims: *mut CSiftPreaggFilterDim,
    nfdims: *mut c_int,
) -> bool {
    unsafe {
        if dim.is_null() || fdims.is_null() || nfdims.is_null() {
            return false;
        }
        let n = *nfdims;
        if (n as usize) >= SIFT_STAR_MAX_DIMS {
            return false;
        }
        let star = &*dim.cast::<CSiftStarDim>();
        let push = crate::preagg::core::host::run_pg_res(CSiftStarPush::default(), || star_push(star, 0));
        if star.shape.null_safe != 0
            || push.kind != SSP_EXACT
            || i64::from(push.nkeys) <= sift_host_limit_get(c"point_values".as_ptr(), SIFT_POINT_MAX_VALUES)
        {
            return false;
        }
        *fdims.add(n as usize) = CSiftPreaggFilterDim { dim, raw_leaf };
        *nfdims = n + 1;
        true
    }
}
pub unsafe fn sift_agg_preagg_dim_keys_ok(dim: *const c_void, fslots: *const c_int, slot: c_int) -> bool {
    if dim.is_null() || fslots.is_null() {
        return false;
    }
    unsafe { crate::abi_readers::star_dim_int_keys_ok(dim.cast(), fslots, slot) }
}
pub unsafe fn sift_agg_preagg_dim_filter_ok(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    fslots: *const c_int,
    slot: c_int,
    raw_leaf: c_int,
    preds: *const SiftColPred,
    npred: c_int,
    allow_eq: bool,
    fdims: *mut CSiftPreaggFilterDim,
    nfdims: *mut c_int,
) -> bool {
    unsafe {
        if !sift_agg_preagg_dim_keys_ok(dim.cast(), fslots, slot) {
            return false;
        }
        for k in 0..npred.max(0) as usize {
            let pk = preds.add(k);
            let pr = &*pk;
            if pr.col == raw_leaf && (pr.op == SIFT_COL_CMP_IN || (allow_eq && pr.op == SIFT_COL_CMP_EQ)) {
                if sift_f2_unnest_in_dim_keys(pk.cast::<SiftColPred>().as_ref(), dim.cast()) {
                    return true;
                }
            }
        }
        sift_agg_preagg_add_filter_dim(dim.cast(), raw_leaf, fdims, nfdims)
    }
}
pub unsafe fn sift_agg_preagg_elem_bind_fdims(
    o: &GranuleOffer<'_>,
    cd: *const CSiftPreaggCubeDesc,
    fdims: *const CSiftPreaggFilterDim,
    nfdims: c_int,
    eb: *mut CSiftPreaggElemBind,
) -> bool {
    unsafe {
        if cd.is_null() || eb.is_null() {
            return false;
        }
        let (or, ebr) = (o, &mut *eb);
        ebr.fdims = fdims;
        ebr.nfdims = nfdims;
        for i in 0..nfdims.clamp(0, SIFT_STAR_MAX_DIMS as c_int) as usize {
            let raw_leaf = (*fdims.add(i)).raw_leaf;
            let phys = or.leaf(raw_leaf);
            let fd = if phys >= 0 { sift_agg_preagg_find_dim(cd, phys) } else { -1 };
            if fd < 0 {
                return false;
            }
            ebr.fdim_cube[i] = fd;
        }
        true
    }
}
#[cold]
unsafe fn elem_cell_vq_passes(
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    grp: *const CSiftPreaggGroupHdr,
    eb: *const CSiftPreaggElemBind,
    use_vq_cells: bool,
) -> Result<bool, sift_host::SiftError> {
    Ok(unsafe {
        let (cdr, gr, ebr) = (&*cd, &*grp, &*eb);
        let vqr = &*ebr.vq;
        let nexcl = vqr.nexcl;
        if nexcl > 0 {
            for k in 0..(nexcl as usize).min(SIFT_PREAGG_VQUAL_MAX_SPANS) {
                let d = ebr.excl_dim[k];
                if d >= 0 {
                    let ps = if ebr.excl_psets.is_null() { ptr::null_mut() } else { ebr.excl_psets.add(k) };
                    if !dim_passes_inner(cd, dicts, grp, d, &vqr.excl[k], ps)? {
                        return Ok(false);
                    }
                }
            }
        }
        let ndpred = vqr.ndpred.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize;
        if ndpred > 0 {
            let mut_eb = &mut *eb.cast_mut();
            if mut_eb.dpred_masks.is_null() {
                mut_eb.dpred_masks = alloc_typed::<CSiftPreaggDictMask>(ndpred, true)?;
            }
            for k in 0..ndpred {
                let d = ebr.dpred_dim[k];
                if d < 0 {
                    continue;
                }
                let du = d as usize;
                let mask = &mut *mut_eb.dpred_masks.add(k);
                let dict_ptr = &raw const (*dicts.add(du)).d;
                if mask.dict != dict_ptr {
                    sift_agg_preagg_dpred_eval_mask(&vqr.dpred[k], dict_ptr, mask, ptr::null_mut());
                }
                if ((gr.dim_null_mask >> du) & 1) != 0 {
                    if !mask.null_pass {
                        return Ok(false);
                    }
                } else {
                    let dn = (*dict_ptr).n;
                    let key = gr.keys[du];
                    if (key as u64) >= u64::from(dn.min(mask.n)) || mask.bits.is_null() {
                        return Ok(false);
                    }
                    let code = key as u32;
                    let word = *mask.bits.add((code >> 6) as usize);
                    if ((word >> (code & 63)) & 1) == 0 {
                        return Ok(false);
                    }
                }
            }
        }
        if use_vq_cells {
            if ebr.vq_month_dim < 0 || ((gr.dim_null_mask >> (ebr.vq_month_dim as u32)) & 1) != 0 {
                return Ok(false);
            }
            if vqual_cell_verdict(vqr, cdr, gr, ebr.vq_month_dim) != ZoneVerdict::ZAll {
                return Ok(false);
            }
        }
        true
    })
}
pub(crate) unsafe fn elem_cell_passes_inner(
    o: &GranuleOffer<'_>,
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
) -> Result<bool, sift_host::SiftError> {
    Ok(unsafe {
        if cd.is_null() || grp.is_null() || pbind.is_null() || eb.is_null() {
            return Ok(false);
        }
        let (cdr, gr, pbr, ebr) = (&*cd, &*grp, &*pbind, &*eb);
        if is_per_fact {
            let fc = core::ptr::read_unaligned(grp.byte_add(cdr.fact_offset()).cast::<u64>());
            if fc == 0 {
                return Ok(false);
            }
        } else if key_dim >= 0 && ((gr.dim_null_mask >> (key_dim as u32)) & 1) != 0 {
            return Ok(false);
        }
        if pbr.nf_dim >= 0 {
            let nf_idx = pbr.nf_dim as usize;
            if pbr.nf_want > 1 || (gr.keys[nf_idx] != 0) != (pbr.nf_want == 1) {
                return Ok(false);
            }
        }
        let nfdims = ebr.nfdims;
        if nfdims > 0 {
            for i in 0..(nfdims as usize).min(SIFT_STAR_MAX_DIMS) {
                let fd = ebr.fdim_cube[i];
                if fd < 0 || ((gr.dim_null_mask >> (fd as u32)) & 1) != 0 {
                    return Ok(false);
                }
                let fdim = (*ebr.fdims.add(i)).dim;
                if !StarDimView::from_raw(fdim.cast())
                    .is_some_and(|dim| crate::map::dim::dim_has(dim, gr.keys[fd as usize]))
                {
                    return Ok(false);
                }
            }
        }
        if npred > 0 && !cell_preds_pass_inner(o, preds, npred, cd, dicts, grp, ebr.pred_dim, psets)? {
            return Ok(false);
        }
        if !ebr.vq.is_null() {
            return Ok(elem_cell_vq_passes(cd, dicts, grp, eb, use_vq_cells)?);
        }
        true
    })
}
pub unsafe fn sift_agg_preagg_elem_verify_cells(
    o: &GranuleOffer<'_>,
    preds: *const SiftColPred,
    npred: c_int,
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    gran: *const CPreaggGran,
    pbind: *const CSiftPreaggPredBind,
    eb: *const CSiftPreaggElemBind,
    psets: *mut CSiftPredSet,
    key_dim: c_int,
    is_per_fact: bool,
    use_vq_cells: bool,
    check_month_tz: bool,
) -> Result<bool, sift_host::SiftError> {
    Ok(unsafe {
        if !use_vq_cells && !check_month_tz {
            return Ok(true);
        }
        if cd.is_null() || gran.is_null() || eb.is_null() {
            return Ok(false);
        }
        let (cdr, granr, ebr) = (&*cd, &*gran, &*eb);
        let csize = cdr.cell_size();
        let mut grp_ptr = granr.cells.cast::<u8>();
        let mut last_ok_cal_key: Option<i64> = None;
        for _ in 0..granr.ncells as usize {
            let grp = grp_ptr.cast::<CSiftPreaggGroupHdr>();
            grp_ptr = grp_ptr.add(csize);
            let empty = (*grp).row_count == 0;
            if empty
                || !elem_cell_passes_inner(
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
                )?
            {
                continue;
            }
            let gr = &*grp;
            if use_vq_cells && !ebr.vq.is_null() {
                if ebr.vq_month_dim < 0 || ((gr.dim_null_mask >> (ebr.vq_month_dim as u32)) & 1) != 0 {
                    continue;
                }
                let mv = vqual_cell_verdict(&*ebr.vq, cdr, gr, ebr.vq_month_dim);
                if mv == ZoneVerdict::ZMaybe {
                    return Ok(false);
                }
                if mv != ZoneVerdict::ZAll {
                    continue;
                }
            }
            if check_month_tz && ebr.month_key_dim >= 0 && ((gr.dim_null_mask >> (ebr.month_key_dim as u32)) & 1) == 0 {
                let cal_key = gr.keys[ebr.month_key_dim as usize];
                if last_ok_cal_key != Some(cal_key) {
                    let mut dummy = 0i64;
                    let date_src = if ebr.cal_stride != 0 { ebr.cal_date_source } else { true };
                    if !cal_value_inner(
                        cd,
                        grp,
                        ebr.month_key_dim,
                        ebr.cal_stride,
                        ebr.cal_typid,
                        date_src,
                        true,
                        &mut dummy,
                    ) {
                        return Ok(false);
                    }
                    last_ok_cal_key = Some(cal_key);
                }
            }
        }
        true
    })
}
pub unsafe fn sift_agg_preagg_dist_dvals_grow(
    cx: *mut HostMemCtx,
    dvals: *mut *mut i64,
    cap: *mut u32,
    need: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if dvals.is_null() || cap.is_null() {
            return Ok(());
        }
        if need <= *cap {
            return Ok(());
        }
        let bytes = (need as usize) * size_of::<i64>();
        let old_ptr = *dvals;
        let new_ptr = if old_ptr.is_null() {
            palloc_aligned_in_checked(cx, bytes, 8, false)?
        } else {
            repalloc_checked(old_ptr.cast(), bytes)?
        }
        .cast::<i64>();
        *dvals = new_ptr;
        *cap = need;
    }
    Ok(())
}
/// The start of the period that a cell is grouped by, or `None` when it has none.
pub(crate) fn cell_period_start(cell: StoredCell<'_>, eb: &CSiftPreaggElemBind) -> Option<i64> {
    let dim = eb.month_key_dim;
    if dim < 0 || cell.is_null(dim) {
        return None;
    }
    let date_source = eb.cal_stride == 0 || eb.cal_date_source;
    let mut start = 0;
    // SAFETY: a stored cell belongs to its cube.
    let known = unsafe {
        cal_value_inner(cell.cube(), cell.as_ptr(), dim, eb.cal_stride, eb.cal_typid, date_source, false, &mut start)
    };
    known.then_some(start)
}
pub unsafe fn sift_agg_preagg_pred_bind_alloc(
    pbind: *mut CSiftPreaggPredBind,
    npred: c_int,
    zones: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if pbind.is_null() {
            return Ok(());
        }
        let pbr = &mut *pbind;
        let n = npred.max(1) as usize;
        pbr.pred_nf_dim = alloc_typed::<c_int>(n, false)?;
        pbr.pred_nf_want = palloc_aligned_in_checked(ptr::null_mut(), n, 1, false)?.cast::<u8>();
        if zones {
            pbr.pred_zones = alloc_typed::<*const SiftZone>(n, true)?;
            pbr.pred_zones_done = palloc_aligned_in_checked(ptr::null_mut(), n, 1, true)?.cast::<bool>();
        }
    }
    Ok(())
}
