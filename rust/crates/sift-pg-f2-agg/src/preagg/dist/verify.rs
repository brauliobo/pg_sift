use super::bind::{CalValueInnerArgs, cal_value_inner, vqual_cell_verdict};
use super::*;
use crate::common::{host_alloc_in, host_realloc_ptr};
use crate::preagg::elem::{
    CSiftPreaggGranPrefix, CSiftPreaggPredBind, CellPredsPassInnerArgs,
    SiftAggPreaggRangeMatchMonthArgs, cell_preds_pass_inner, dim_passes_inner,
    sift_agg_preagg_find_dim, sift_agg_preagg_range_match_month,
};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::source::pred::CSiftPredSet;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone, ZoneVerdict};
fn vq_pred_col_ok(
    o: &CSiftF2GranOffer,
    pbind: &CSiftPreaggPredBind,
    dim: c_int,
    col: c_int,
) -> bool {
    unsafe {
        let phys = o.offer_leaf(col);
        if dim < 0 || phys < 0 {
            return false;
        }
        if !o.gd.is_null() {
            return !sift_f2_exc_has(pbind.exc.cast(), pbind.nexc, o.g, phys);
        }
        let ng = crate::abi_readers::desc_ngranules(o.desc.cast());
        for g in 0..ng {
            if sift_f2_exc_has(pbind.exc.cast(), pbind.nexc, g, phys) {
                return false;
            }
        }
        true
    }
}
fn vq_preds_ok(
    o: &CSiftF2GranOffer,
    pbind: &CSiftPreaggPredBind,
    eb: &CSiftPreaggElemBind,
) -> bool {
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
#[derive(Debug)]
pub struct SiftAggPreaggElemPostVisOkArgs<'a0, 'a1> {
    pub o: *const CSiftF2GranOffer,
    pub pcx: *mut HostMemCtx,
    pub cd: *const CSiftPreaggCubeDesc,
    pub rdim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    pub range_leaf: c_int,
    pub month_leaf: c_int,
    pub distinct_pay: bool,
    pub rpay: *const c_int,
    pub nkeys: c_int,
    pub pbind: *const CSiftPreaggPredBind,
    pub eb: *mut CSiftPreaggElemBind,
    pub use_vq_cells: *mut bool,
    pub use_month_cells: *mut bool,
    pub has_const_month: *mut bool,
    pub const_month: *mut i64,
    pub pruned: &'a0 mut bool,
    pub match_rows: *mut *mut u32,
    pub match_cap: *mut u32,
    pub nmatch: &'a1 mut u32,
}
pub unsafe fn sift_agg_preagg_elem_post_vis_ok(
    SiftAggPreaggElemPostVisOkArgs {
        o,
        pcx,
        cd,
        rdim,
        range_leaf,
        month_leaf,
        distinct_pay,
        rpay,
        nkeys,
        pbind,
        eb,
        use_vq_cells,
        use_month_cells,
        has_const_month,
        const_month,
        pruned,
        match_rows,
        match_cap,
        nmatch,
    }: SiftAggPreaggElemPostVisOkArgs<'_, '_>,
) -> bool {
    unsafe {
        *use_vq_cells = false;
        *use_month_cells = false;
        *has_const_month = false;
        *const_month = 0;
        *pruned = false;
        *nmatch = 1;
        if o.is_null() || pbind.is_null() || eb.is_null() {
            return false;
        }
        let (or, pbr, ebr) = (&*o, &*pbind, &mut *eb);
        if !ebr.vq.is_null() {
            let vqr = &*ebr.vq;
            if !vqr.always_true && !ebr.vq_implied {
                if or.gd.is_null() {
                    if ebr.vq_month_dim < 0 {
                        return false;
                    }
                    let ng = crate::abi_readers::desc_ngranules(or.desc.cast());
                    for g in 0..ng {
                        if sift_f2_exc_has(pbr.exc.cast(), pbr.nexc, g, vqr.leaf) {
                            return false;
                        }
                    }
                    *use_vq_cells = true;
                } else {
                    let exc = sift_f2_exc_has(pbr.exc.cast(), pbr.nexc, or.g, vqr.leaf);
                    if !ebr.vq_zones_done {
                        ebr.vq_zones = sift_agg_preagg_read_zones(o, pcx, vqr.leaf);
                        ebr.vq_zones_done = true;
                    }
                    let zp = if ebr.vq_zones.is_null() {
                        ptr::null()
                    } else {
                        ebr.vq_zones.add(or.g as usize)
                    };
                    let nrows = crate::abi_readers::gd_nrows(or.gd.cast()) as u16;
                    let zv = sift_agg_preagg_vqual_zone(ebr.vq, zp, nrows, exc);
                    if zv == ZoneVerdict::ZNone {
                        *pruned = true;
                        return true;
                    }
                    if zv == ZoneVerdict::ZMaybe {
                        if ebr.vq_month_dim < 0 {
                            return false;
                        }
                        *use_vq_cells = true;
                    }
                }
            }
        }
        if !vq_preds_ok(or, pbr, ebr) {
            return false;
        }
        if !sift_agg_preagg_elem_cal_ok(o, pcx, month_leaf, pbind, eb, has_const_month, const_month)
        {
            return false;
        }
        if !rdim.is_null() {
            if !sift_agg_preagg_range_match_month(SiftAggPreaggRangeMatchMonthArgs {
                o,
                pcx,
                dim: rdim,
                range_leaf,
                cd,
                month_dim: ebr.range_month_dim,
                pb: pbind.cast_mut(),
                distinct_pay,
                rpay,
                nkeys,
                use_month_cells,
                match_rows,
                match_cap,
                nmatch,
            }) {
                return false;
            }
            if *nmatch == 0 && !*use_month_cells {
                *pruned = true;
                return true;
            }
        }
        true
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
        if !sift_f2e_pg_star_push_exact_exceeds_point(dim) {
            return false;
        }
        *fdims.add(n as usize) = CSiftPreaggFilterDim { dim, raw_leaf };
        *nfdims = n + 1;
        true
    }
}
pub unsafe fn sift_agg_preagg_dim_keys_ok(
    dim: *const c_void,
    fslots: *const c_int,
    slot: c_int,
) -> bool {
    if dim.is_null() || fslots.is_null() {
        return false;
    }
    unsafe { crate::abi_readers::star_dim_int_keys_ok(dim.cast(), fslots, slot) }
}
#[derive(Debug)]
pub struct SiftAggPreaggDimFilterOkArgs {
    pub dim: *const c_void,
    pub fslots: *const c_int,
    pub slot: c_int,
    pub raw_leaf: c_int,
    pub preds: *const SiftColPred,
    pub npred: c_int,
    pub allow_eq: bool,
    pub fdims: *mut CSiftPreaggFilterDim,
    pub nfdims: *mut c_int,
}
pub unsafe fn sift_agg_preagg_dim_filter_ok(
    SiftAggPreaggDimFilterOkArgs {
        dim,
        fslots,
        slot,
        raw_leaf,
        preds,
        npred,
        allow_eq,
        fdims,
        nfdims,
    }: SiftAggPreaggDimFilterOkArgs,
) -> bool {
    unsafe {
        if !sift_agg_preagg_dim_keys_ok(dim, fslots, slot) {
            return false;
        }
        for k in 0..npred.max(0) as usize {
            let pk = preds.add(k);
            let pr = &*pk;
            if pr.col == raw_leaf
                && (pr.op == SIFT_COL_CMP_IN || (allow_eq && pr.op == SIFT_COL_CMP_EQ))
            {
                if sift_f2_unnest_in_dim_keys(pk.cast(), dim) {
                    return true;
                }
            }
        }
        sift_agg_preagg_add_filter_dim(dim, raw_leaf, fdims, nfdims)
    }
}
pub unsafe fn sift_agg_preagg_elem_bind_fdims(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    fdims: *const CSiftPreaggFilterDim,
    nfdims: c_int,
    eb: *mut CSiftPreaggElemBind,
) -> bool {
    unsafe {
        if o.is_null() || cd.is_null() || eb.is_null() {
            return false;
        }
        let (or, ebr) = (&*o, &mut *eb);
        ebr.fdims = fdims;
        ebr.nfdims = nfdims;
        for i in 0..nfdims.clamp(0, SIFT_STAR_MAX_DIMS as c_int) as usize {
            let raw_leaf = (*fdims.add(i)).raw_leaf;
            let phys = or.offer_leaf(raw_leaf);
            let fd = if phys >= 0 {
                sift_agg_preagg_find_dim(cd, phys)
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
}
pub(crate) struct ElemCellPassesInnerArgs {
    pub(crate) o: *const CSiftF2GranOffer,
    pub(crate) preds: *const SiftColPred,
    pub(crate) npred: c_int,
    pub(crate) cd: *const CSiftPreaggCubeDesc,
    pub(crate) dicts: *const CSiftKeyDict,
    pub(crate) grp: *const CSiftPreaggGroupHdr,
    pub(crate) pbind: *const CSiftPreaggPredBind,
    pub(crate) eb: *const CSiftPreaggElemBind,
    pub(crate) psets: *mut CSiftPredSet,
    pub(crate) key_dim: c_int,
    pub(crate) is_per_fact: bool,
    pub(crate) use_vq_cells: bool,
}
pub(crate) unsafe fn elem_cell_passes_inner(
    ElemCellPassesInnerArgs {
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
    }: ElemCellPassesInnerArgs,
) -> bool {
    unsafe {
        if cd.is_null() || grp.is_null() || pbind.is_null() || eb.is_null() {
            return false;
        }
        let (cdr, gr, pbr, ebr) = (&*cd, &*grp, &*pbind, &*eb);
        if is_per_fact {
            let fc = *grp.byte_add(cdr.fact_offset()).cast::<u64>();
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
            let fdim = (*ebr.fdims.add(i)).dim;
            if fdim.is_null()
                || !crate::abi_readers::star_dim_has(fdim.cast(), gr.keys[fd as usize])
            {
                return false;
            }
        }
        if npred > 0
            && !cell_preds_pass_inner(CellPredsPassInnerArgs {
                o,
                preds,
                npred,
                cd,
                dicts,
                grp,
                pred_dim: ebr.pred_dim,
                psets,
            })
        {
            return false;
        }
        if !ebr.vq.is_null() {
            let vqr = &*ebr.vq;
            for k in 0..vqr.nexcl.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize {
                let d = ebr.excl_dim[k];
                if d >= 0 {
                    let ps = if ebr.excl_psets.is_null() {
                        ptr::null_mut()
                    } else {
                        ebr.excl_psets.add(k)
                    };
                    if !dim_passes_inner(cd, dicts, grp, d, &vqr.excl[k], ps) {
                        return false;
                    }
                }
            }
            let ndpred = vqr.ndpred.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize;
            if ndpred > 0 {
                let mut_eb = &mut *eb.cast_mut();
                if mut_eb.dpred_masks.is_null() {
                    mut_eb.dpred_masks = host_alloc_in(
                        ptr::null_mut(),
                        ndpred * size_of::<CSiftPreaggDictMask>(),
                        8,
                        true,
                    )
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
                    let mask = &mut *mut_eb.dpred_masks.add(k);
                    let dict_ptr = { &raw const (*dicts.add(du)).d };
                    if mask.dict != dict_ptr {
                        sift_agg_preagg_dpred_eval_mask(
                            &vqr.dpred[k],
                            dict_ptr,
                            mask,
                            ptr::null_mut(),
                        );
                    }
                    if ((gr.dim_null_mask >> du) & 1) != 0 {
                        if !mask.null_pass {
                            return false;
                        }
                    } else {
                        let dn = (*dict_ptr).n;
                        let key = gr.keys[du];
                        if (key as u64) >= u64::from(dn.min(mask.n)) || mask.bits.is_null() {
                            return false;
                        }
                        let code = key as u32;
                        let word = *mask.bits.add((code >> 6) as usize);
                        if ((word >> (code & 63)) & 1) == 0 {
                            return false;
                        }
                    }
                }
            }
            if use_vq_cells {
                if ebr.vq_month_dim < 0
                    || ((gr.dim_null_mask >> (ebr.vq_month_dim as u32)) & 1) != 0
                {
                    return false;
                }
                if vqual_cell_verdict(vqr, cdr, gr, ebr.vq_month_dim) != ZoneVerdict::ZAll {
                    return false;
                }
            }
        }
        true
    }
}
#[derive(Debug)]
pub struct SiftAggPreaggElemVerifyCellsArgs {
    pub o: *const CSiftF2GranOffer,
    pub preds: *const SiftColPred,
    pub npred: c_int,
    pub cd: *const CSiftPreaggCubeDesc,
    pub dicts: *const CSiftKeyDict,
    pub gran: *const CSiftPreaggGranPrefix,
    pub pbind: *const CSiftPreaggPredBind,
    pub eb: *const CSiftPreaggElemBind,
    pub psets: *mut CSiftPredSet,
    pub key_dim: c_int,
    pub is_per_fact: bool,
    pub use_vq_cells: bool,
    pub check_month_tz: bool,
}
pub unsafe fn sift_agg_preagg_elem_verify_cells(
    SiftAggPreaggElemVerifyCellsArgs {
        o,
        preds,
        npred,
        cd,
        dicts,
        gran,
        pbind,
        eb,
        psets,
        key_dim,
        is_per_fact,
        use_vq_cells,
        check_month_tz,
    }: SiftAggPreaggElemVerifyCellsArgs,
) -> bool {
    unsafe {
        if !use_vq_cells && !check_month_tz {
            return true;
        }
        if cd.is_null() || gran.is_null() || eb.is_null() {
            return false;
        }
        let (cdr, granr, ebr) = (&*cd, &*gran, &*eb);
        let csize = cdr.cell_size();
        let base = granr.cells.cast::<u8>();
        let mut last_ok_cal_key: Option<i64> = None;
        for c in 0..granr.ncells as usize {
            let grp = base.add(c * csize).cast::<CSiftPreaggGroupHdr>();
            let empty = (*grp).row_count == 0;
            if empty
                || !elem_cell_passes_inner(ElemCellPassesInnerArgs {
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
                    use_vq_cells: false,
                })
            {
                continue;
            }
            let gr = &*grp;
            if use_vq_cells && !ebr.vq.is_null() {
                if ebr.vq_month_dim < 0
                    || ((gr.dim_null_mask >> (ebr.vq_month_dim as u32)) & 1) != 0
                {
                    continue;
                }
                let mv = vqual_cell_verdict(&*ebr.vq, cdr, gr, ebr.vq_month_dim);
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
                    if !cal_value_inner(CalValueInnerArgs {
                        cd,
                        grp,
                        dim: ebr.month_key_dim,
                        stride: ebr.cal_stride,
                        typid: ebr.cal_typid,
                        date_source: date_src,
                        check_tz: true,
                        out: &mut dummy,
                    }) {
                        return false;
                    }
                    last_ok_cal_key = Some(cal_key);
                }
            }
        }
        true
    }
}
pub unsafe fn sift_agg_preagg_dist_dvals_grow(
    cx: *mut HostMemCtx,
    dvals: *mut *mut i64,
    cap: *mut u32,
    need: u32,
) {
    unsafe {
        if dvals.is_null() || cap.is_null() {
            return;
        }
        if need <= *cap {
            return;
        }
        let bytes = (need as usize) * size_of::<i64>();
        let old_ptr = *dvals;
        let new_ptr = if old_ptr.is_null() {
            host_alloc_in(cx, bytes, 8, false)
        } else {
            host_realloc_ptr(old_ptr.cast(), bytes)
        }
        .cast::<i64>();
        if !new_ptr.is_null() {
            *dvals = new_ptr;
            *cap = need;
        }
    }
}
#[derive(Debug)]
pub struct SiftAggPreaggMonthVecPutArgs {
    pub data: *mut u8,
    pub valid: *mut u64,
    pub i32_lane: bool,
    pub cd: *const CSiftPreaggCubeDesc,
    pub eb: *const CSiftPreaggElemBind,
    pub has_const: bool,
    pub const_month: i64,
    pub grp: *const CSiftPreaggGroupHdr,
    pub n: u32,
}
pub unsafe fn sift_agg_preagg_month_vec_put(
    SiftAggPreaggMonthVecPutArgs {
        data,
        valid,
        i32_lane,
        cd,
        eb,
        has_const,
        const_month,
        grp,
        n,
    }: SiftAggPreaggMonthVecPutArgs,
) {
    unsafe {
        let mut val = const_month;
        if !has_const {
            if eb.is_null() || grp.is_null() {
                return;
            }
            let (ebr, gr) = (&*eb, &*grp);
            if ebr.month_key_dim < 0 || ((gr.dim_null_mask >> (ebr.month_key_dim as u32)) & 1) != 0
            {
                return;
            }
            let date_src = if ebr.cal_stride != 0 {
                ebr.cal_date_source
            } else {
                true
            };
            if !cal_value_inner(CalValueInnerArgs {
                cd,
                grp,
                dim: ebr.month_key_dim,
                stride: ebr.cal_stride,
                typid: ebr.cal_typid,
                date_source: date_src,
                check_tz: false,
                out: &mut val,
            }) {
                return;
            }
        }
        let idx = n as usize;
        if i32_lane {
            *data.cast::<i32>().add(idx) = val as i32;
        } else {
            *data.cast::<i64>().add(idx) = val;
        }
        *valid.add(idx >> 6) |= 1u64 << (idx & 63);
    }
}
pub unsafe fn sift_agg_preagg_pred_bind_alloc(
    pbind: *mut CSiftPreaggPredBind,
    npred: c_int,
    zones: bool,
) {
    unsafe {
        if pbind.is_null() {
            return;
        }
        let pbr = &mut *pbind;
        let n = npred.max(1) as usize;
        pbr.pred_nf_dim =
            host_alloc_in(ptr::null_mut(), n * size_of::<c_int>(), 4, false).cast::<c_int>();
        pbr.pred_nf_want = host_alloc_in(ptr::null_mut(), n, 1, false).cast::<u8>();
        if zones {
            pbr.pred_zones =
                host_alloc_in(ptr::null_mut(), n * size_of::<*const SiftZone>(), 8, true)
                    .cast::<*const SiftZone>();
            pbr.pred_zones_done = host_alloc_in(ptr::null_mut(), n, 1, true).cast::<bool>();
        }
    }
}
