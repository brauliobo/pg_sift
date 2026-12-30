use super::{
    ASRC_DIST, CLiveDistRef, CLiveGran, CLiveGranMap, CLivePatch, CLivePreagg, CLiveReads,
    CLiveStored, CLiveStrCell, CellDicts, SIFT_CD_ATT_TID_REMAP, SIFT_DERIVED_LEAF_BASE,
    SIFT_DV_MASK_WORDS, SIFT_PAG_NBINS, SIFT_PDIST_PATCHED, SIFT_PDIST_U32_LIST, SIFT_PM_IS_NUM64,
    SIFT_PMEAS_F4, SIFT_PMEAS_F8, SIFT_PMEAS_INT64, SIFT_PMEAS_NUM64, SIFT_PREAGG_DEAD_MAX,
    append_patched_i64_dist, extend_key_dict, live_dv_masks, live_filter_pred_dead, live_open_view,
    live_row_changed, patch_kind, sift_col_delta_find_row, sift_col_delta_patch_next,
    sift_col_delta_patches_all,
};
use crate::common::{call_eb, host_alloc_in};
use crate::consts::SIFT_CDCOL_GROUP_REPLACE;
use crate::preagg::cells::CSiftPreaggMeasure;
use crate::preagg::core::abi::{
    CSiftDerivedLeafInput, CSiftPreaggStored, SIFT_COV_CORRECT, SIFT_DERIVED_BATCH_CD,
    SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_UNSETTLED_DV,
};
use crate::preagg::core::host::{
    pp_preagg_v2_subtract, run_pg_res, sift_derived_classify_leaf, sift_f2e_pg_bms_is_member,
    sift_host_current_mcxt, sift_pg_pp_note_stat, sift_preagg_delta_ok,
};
use crate::preagg::core::source::{
    cd_matches_offer_inner, derived_payload_slot, gran_baseline_inner, stored_granule_why_inner,
};
use crate::preagg::core::source_ledger::stored_cd_inner;
use crate::preagg::core::source_live::{cd_is_zero, cd_slot_digest, read_dv_mask64};
use crate::preagg::core::stored_live::prior_cd_for_offer_stored;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::live_elem::{
    elem_patch_matches_group_rs, sift_r3_rs_preagg_elem_live_replay_row,
};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_f2_agg::preagg::live_engine::{
    SIFT_CDCOL_IS_NULL, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_PDIM_DICT32,
    SIFT_PDIM_INT64, SIFT_PDIM_MONTH, SIFT_PDIM_NULLFLAG, collect_live_delta_with_prior,
    filter_non_dead_rows, live_dim_transform, pag_bin_f8, pag_bin_i64,
};
use sift_f2_agg::preagg::plan_live::{collect_live_delta_masks, find_dict_str_code};
use sift_f2_preagg::{DimKind, trunc_stride};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::consts::{
    SIFT_PM_HAS_NAN, SIFT_PM_HAS_NINF, SIFT_PM_HAS_NONNAN, SIFT_PM_HAS_PINF,
};
use sift_pg_f2_storage::manifest::col_delta_overlay::iter::{
    sift_col_delta_gran_map, sift_rs_col_delta_part_map_free,
};
use sift_pg_f2_storage::storage::abi::granule_gp::sift_r3_part_buf_append;
use sift_pg_f2_storage::storage::granule::codes::sift_rs_granule_point_strs;
use sift_pg_f2_storage::storage::granule::core::{
    sift_rs_granule_point_f8, sift_rs_granule_point_ints,
};
const SIFT_PM_IS_FLOAT: u32 = 1 << 4;
const SIFT_PM_SUM_NEG_ZERO: u32 = 1 << 7;
struct PriorCdGuard(*mut sift_abi::handles::SiftColDeltaPartMap);
impl Drop for PriorCdGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = call_eb(|eb| unsafe { sift_rs_col_delta_part_map_free(self.0.cast(), eb) });
        }
    }
}
unsafe fn elem_prior_cd_for_offer(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> Result<(PriorCdGuard, *const CLiveGranMap), SiftError> {
    unsafe {
        let cd_map = stored_cd_inner(stored, record)?;
        if cd_map.is_null() {
            return Ok((PriorCdGuard(ptr::null_mut()), ptr::null()));
        }
        let or = &*o;
        let applied = cd_slot_digest(cd_map.cast(), derived_payload_slot(&*record, or.g));
        if cd_is_zero(applied) {
            return Ok((PriorCdGuard(ptr::null_mut()), ptr::null()));
        }
        let out = prior_cd_for_offer_stored(stored, o, applied)?;
        if out.is_null() {
            return Ok((PriorCdGuard(ptr::null_mut()), ptr::null()));
        }
        let gm = sift_col_delta_gran_map(out.cast(), or.g).cast::<CLiveGranMap>();
        Ok((PriorCdGuard(out), gm))
    }
}
unsafe fn scan_elem_patches(
    map: *const CLiveGranMap,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    eff_inputs: *const c_void,
    mut patched: Option<&mut [u64; SIFT_DV_MASK_WORDS]>,
    elem_patched: &mut [u64; SIFT_DV_MASK_WORDS],
) -> Result<bool, SiftError> {
    if map.is_null() {
        return Ok(false);
    }
    unsafe {
        let mut it = FromZeros::new_zeroed();
        let mut found = false;
        sift_col_delta_patches_all(&mut it, map.cast());
        loop {
            let p = sift_col_delta_patch_next(&mut it);
            let Some(pr) = p.as_ref() else {
                break;
            };
            if pr.attnum == SIFT_CD_ATT_TID_REMAP {
                continue;
            }
            let (w, bit) = (
                (pr.row_ordinal >> 6) as usize,
                1u64 << (pr.row_ordinal & 63),
            );
            if (pr.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 {
                if !elem_patch_matches_group_rs(o, cd, p.cast())? {
                    continue;
                }
                if let Some(ref mut pm) = patched {
                    pm[w] |= bit;
                }
                elem_patched[w] |= bit;
                found = true;
                continue;
            }
            if !sift_f2e_pg_bms_is_member(c_int::from(pr.attnum) - 1, eff_inputs.cast()) {
                continue;
            }
            if let Some(ref mut pm) = patched {
                pm[w] |= bit;
            }
            found = true;
        }
        Ok(found)
    }
}
enum CdCheckOutcome {
    Continue,
    Stop(bool),
}
#[allow(clippy::too_many_arguments)]
unsafe fn elem_cd_check(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    reads_sketches: bool,
    rel_att_bloom: u64,
    rel_inputs: *const c_void,
    patched: &mut [u64; SIFT_DV_MASK_WORDS],
    cur_elem_patched: &mut [u64; SIFT_DV_MASK_WORDS],
    prior_elem_patched: &mut [u64; SIFT_DV_MASK_WORDS],
    prior: &mut [u64; SIFT_DV_MASK_WORDS],
    prior_cd_guard: &mut PriorCdGuard,
    prior_gm: &mut *const CLiveGranMap,
    has_applied_cd: &mut bool,
) -> Result<CdCheckOutcome, SiftError> {
    unsafe {
        let (sr, or, cdr) = (&*stored, &*o, &*cd);
        let offer = crate::views::OfferView::from_ref(or);
        let eff_bloom = if !rel_inputs.is_null() {
            rel_att_bloom
        } else {
            sr.att_bloom
        };
        let eff_inputs = if !rel_inputs.is_null() {
            rel_inputs
        } else {
            sr.inputs.cast()
        };
        let has_batch_cd = record
            .as_ref()
            .is_some_and(|r| (r.link.flags & SIFT_DERIVED_BATCH_CD) != 0);
        let (matched, has_applied) =
            cd_matches_offer_inner(stored, record, o, eff_bloom, eff_inputs.cast())?;
        *has_applied_cd = has_applied;
        if !matched {
            let rel_patch = ((offer.patch_attnum_bloom() & eff_bloom) != 0) || has_batch_cd;
            if !rel_patch || !sr.live || (cdr.nsketches > 0 && reads_sketches) {
                return Ok(CdCheckOutcome::Stop(false));
            }
            if has_batch_cd {
                let (g, gm) = elem_prior_cd_for_offer(stored, record, o)?;
                *prior_cd_guard = g;
                *prior_gm = gm;
                if gm.is_null() {
                    return Ok(CdCheckOutcome::Stop(false));
                }
            }
            let mut has_live_patch = scan_elem_patches(
                or.patch.cast(),
                o,
                cd,
                eff_inputs,
                Some(patched),
                cur_elem_patched,
            )?;
            if !(*prior_gm).is_null() {
                has_live_patch |= scan_elem_patches(
                    *prior_gm,
                    o,
                    cd,
                    eff_inputs,
                    Some(patched),
                    prior_elem_patched,
                )?;
            }
            if !has_live_patch {
                return Ok(CdCheckOutcome::Stop(false));
            }
        } else if has_applied && has_batch_cd {
            let (g, gm) = elem_prior_cd_for_offer(stored, record, o)?;
            *prior_cd_guard = g;
            *prior_gm = gm;
            if !gm.is_null() {
                let _ = scan_elem_patches(gm, o, cd, eff_inputs, None, prior_elem_patched)?;
            }
        }
        if let Some(rr) = record.as_ref()
            && rr.link.src_ndead > 0
        {
            if !crate::preagg::core::source_live::elem_gran_live_ok(sr, &offer)
                || (rr.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_UNSETTLED_DV)) != 0
            {
                let (r, _) = stored_granule_why_inner(stored, o)?;
                return Ok(CdCheckOutcome::Stop(!r.is_null()));
            }
            let Some(bg) = gran_baseline_inner(stored, record, o)? else {
                let (r, _) = stored_granule_why_inner(stored, o)?;
                return Ok(CdCheckOutcome::Stop(!r.is_null()));
            };
            if !bg.is_null() {
                let _ = read_dv_mask64(bg, ptr::null_mut(), prior)?;
            }
        }
        Ok(CdCheckOutcome::Continue)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn elem_live_subtract_rs(
    stored: *mut CLiveStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    dict_cx: *mut HostMemCtx,
    reads_in: *const CLiveReads,
    rel_att_bloom: u64,
    rel_inputs: *const c_void,
    gran: *mut CLiveGran,
) -> Result<bool, SiftError> {
    if o.is_null() || cd.is_null() || reads_in.is_null() || gran.is_null() {
        return Ok(false);
    }
    unsafe {
        let (or, cdr) = (&*o, &*cd);
        let gr = &mut *gran;
        let mut prior = [0u64; SIFT_DV_MASK_WORDS];
        let mut dead = [0u64; SIFT_DV_MASK_WORDS];
        let mut patched = [0u64; SIFT_DV_MASK_WORDS];
        let mut cur_elem_patched = [0u64; SIFT_DV_MASK_WORDS];
        let mut prior_elem_patched = [0u64; SIFT_DV_MASK_WORDS];
        let mut prior_cd_guard = PriorCdGuard(ptr::null_mut());
        let mut prior_gm: *const CLiveGranMap = ptr::null();
        let mut has_applied_cd = false;
        if !stored.is_null() {
            if let CdCheckOutcome::Stop(ok) = elem_cd_check(
                stored.cast(),
                record,
                o,
                cd,
                (*reads_in).sketches,
                rel_att_bloom,
                rel_inputs,
                &mut patched,
                &mut cur_elem_patched,
                &mut prior_elem_patched,
                &mut prior,
                &mut prior_cd_guard,
                &mut prior_gm,
                &mut has_applied_cd,
            )? {
                return Ok(ok);
            }
        }
        if !live_dv_masks(ptr::null(), o, prior.as_mut_ptr(), dead.as_mut_ptr())? {
            return Ok(false);
        }
        let gd_nrows = u32::from((*or.gd).nrows);
        let mut rows = [0u16; SIFT_PREAGG_DEAD_MAX];
        let mut append_rows = [0u16; SIFT_PREAGG_DEAD_MAX];
        let (mut n, mut nappend) = if prior_gm.is_null() {
            let Ok((n0, nappend0, _)) = collect_live_delta_masks(
                &prior,
                &dead,
                &patched,
                None,
                gd_nrows as usize,
                &mut rows,
                Some(&mut append_rows),
            ) else {
                return Ok(false);
            };
            (n0 as u16, nappend0 as u16)
        } else {
            let ignored = [0u64; SIFT_DV_MASK_WORDS];
            let Ok((n0, _, _)) = collect_live_delta_with_prior(
                &prior,
                &dead,
                &patched,
                &ignored,
                gd_nrows as usize,
                &mut rows,
                |r| {
                    let (w, bit) = ((r >> 6) as usize, 1u64 << (r & 63));
                    ((cur_elem_patched[w] | prior_elem_patched[w]) & bit) != 0
                        || stored
                            .as_ref()
                            .is_some_and(|st| live_row_changed(st, or.patch.cast(), prior_gm, r))
                },
            ) else {
                return Ok(false);
            };
            let na = filter_non_dead_rows(&rows[..usize::from(n0)], &dead, &mut append_rows);
            (n0, na as u16)
        };
        if n == 0 {
            return Ok(true);
        }
        if has_applied_cd && prior_gm.is_null() {
            return Ok(false);
        }
        if !prior_gm.is_null()
            && rows[..usize::from(n)]
                .iter()
                .any(|&r| ((prior_elem_patched[(r >> 6) as usize] >> (r & 63)) & 1) != 0)
        {
            return Ok(false);
        }
        let derived_dim = cdr.dim_leaf[..usize::from(cdr.ndims)]
            .iter()
            .any(|&dl| dl >= SIFT_DERIVED_LEAF_BASE);
        if !live_filter_pred_dead(stored.cast(), o, prior_gm, rows.as_mut_ptr(), &mut n)?
            || (nappend > 0
                && !live_filter_pred_dead(
                    stored.cast(),
                    o,
                    or.patch.cast(),
                    append_rows.as_mut_ptr(),
                    &mut nappend,
                )?)
        {
            return Ok(false);
        }
        if n == 0 && nappend == 0 {
            return Ok(true);
        }
        let cov = sift_derived_classify_leaf(&CSiftDerivedLeafInput {
            pruned: false,
            has_derived: true,
            live_enabled: stored.as_ref().is_none_or(|st| st.live),
            has_prior_cd: false,
            cd_matches: false,
            prior_cd_ready: false,
            has_col_delta: false,
            has_dv_delta: true,
            baseline_valid: true,
            has_rel_edit: false,
            delta_bounded: !derived_dim
                && sift_preagg_delta_ok(gd_nrows, n.max(nappend))
                && or.phys.is_null(),
        });
        if cov != SIFT_COV_CORRECT {
            return Ok(false);
        }
        let mut reads = *reads_in;
        reads.prior_patch = prior_gm;
        let mut cell_dicts = CellDicts::new();
        if !dicts.is_null() {
            cell_dicts.bind(cdr, dicts, &mut reads);
        }
        let mut view_buf = [0u64; 32];
        live_open_view(o, cdr, &reads, ptr::null(), view_buf.as_mut_ptr().cast())?;
        let mut cell_cap = gr.ncells + u32::from(nappend);
        let csize = cdr.cell_size();
        let cells = host_alloc_in(
            ptr::null_mut::<HostMemCtx>(),
            (cell_cap as usize) * csize,
            8,
            false,
        )
        .cast::<u8>();
        if cells.is_null() {
            return Ok(false);
        }
        sift_pg_base::guard::copy_opt(gr.cells, cells, (gr.ncells as usize) * csize);
        gr.cells = cells;
        gr.cx = sift_host_current_mcxt();
        gr.borrowed = false;
        gr.span = ptr::null_mut();
        if n > 0 {
            let ok_sub = call_eb(|eb| {
                pp_preagg_v2_subtract(
                    cd.cast_mut().cast(),
                    ptr::from_mut(gr).cast(),
                    view_buf.as_mut_ptr().cast(),
                    rows.as_mut_ptr().cast(),
                    u64::from(n),
                    ptr::from_ref(&reads) as usize as u64,
                    eb,
                )
            })?;
            if !ok_sub {
                return Ok(false);
            }
        }
        for &arow in &append_rows[..usize::from(nappend)] {
            if !sift_r3_rs_preagg_elem_live_replay_row(
                o,
                view_buf.as_ptr().cast(),
                cd,
                dicts,
                dict_cx,
                reads.dist,
                gr,
                &mut cell_cap,
                arow,
            )? {
                return Ok(false);
            }
        }
        let _ = &prior_cd_guard;
        Ok(true)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn elem_live_subtract_inner(
    stored: *mut CLiveStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    dict_cx: *mut HostMemCtx,
    reads_in: *const CLiveReads,
    rel_att_bloom: u64,
    rel_inputs: *const c_void,
    gran: *mut CLiveGran,
    err: *mut sift_abi::SiftErrBuf,
) -> bool {
    match unsafe {
        elem_live_subtract_rs(
            stored,
            record,
            o,
            cd,
            dicts,
            dict_cx,
            reads_in,
            rel_att_bloom,
            rel_inputs,
            gran,
        )
    } {
        Ok(v) => v,
        Err(e) => {
            let _ = unsafe { crate::common::result_to_status(err, Err(e)) };
            false
        }
    }
}
pub unsafe extern "C" fn sift_preagg_elem_live_subtract(
    stored: *mut CLiveStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    reads_in: *const CLiveReads,
    rel_att_bloom: u64,
    rel_inputs: *const sift_abi::PgBitmapset,
    gran: *mut CLiveGran,
) -> bool {
    unsafe {
        run_pg_res(false, || {
            elem_live_subtract_rs(
                stored,
                record,
                o,
                cd,
                dicts,
                ptr::null_mut(),
                reads_in,
                rel_att_bloom,
                rel_inputs.cast(),
                gran,
            )
        })
    }
}
#[inline]
unsafe fn decode_patch_val<T: Copy>(
    pr: &CLivePatch,
    want_kind: u8,
    zero: T,
    val: &mut T,
    is_null: &mut bool,
    read_val: unsafe fn(&CLivePatch) -> T,
) -> bool {
    *is_null = (pr.flags & SIFT_CDCOL_IS_NULL) != 0;
    if !*is_null && patch_kind(pr.flags) != want_kind {
        return false;
    }
    *val = if *is_null {
        zero
    } else {
        unsafe { read_val(pr) }
    };
    true
}
#[inline]
unsafe fn live_value_scalar<T: Copy>(
    o: &CSiftF2GranOffer,
    v: *const c_void,
    leaf: c_int,
    row: u16,
    cell_kind: u8,
    zero: T,
    val: &mut T,
    is_null: &mut bool,
    read_point: unsafe fn(
        *const c_void,
        c_int,
        *const u16,
        u16,
        *mut T,
        *mut bool,
    ) -> Result<(), SiftError>,
    extract: unsafe fn(&CLivePatch) -> T,
) -> Result<bool, SiftError> {
    unsafe {
        let p =
            sift_col_delta_find_row(o.patch.cast(), (leaf + 1) as i16, row).cast::<CLivePatch>();
        let Some(pr) = p.as_ref() else {
            let r = row;
            read_point(v, leaf, &r, 1, val, is_null)?;
            return Ok(true);
        };
        Ok(decode_patch_val(pr, cell_kind, zero, val, is_null, extract))
    }
}
#[inline]
unsafe fn live_value_i64(
    o: &CSiftF2GranOffer,
    v: *const c_void,
    leaf: c_int,
    row: u16,
    val: &mut i64,
    is_null: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        live_value_scalar(
            o,
            v,
            leaf,
            row,
            SIFT_CELL_INT as u8,
            0,
            val,
            is_null,
            |vp, l, rp, n, vo, no| sift_rs_granule_point_ints(vp.cast(), l, rp, n, vo, no),
            |pr| pr.val.i,
        )
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn live_dict_code(
    o: &CSiftF2GranOffer,
    v: *const c_void,
    leaf: c_int,
    row: u16,
    kd: &mut CSiftKeyDict,
    alloc_cx: *mut HostMemCtx,
    code: &mut i64,
    is_null: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        if kd.d.off.is_null() || kd.d.bytes.is_null() {
            return Ok(false);
        }
        let p =
            sift_col_delta_find_row(o.patch.cast(), (leaf + 1) as i16, row).cast::<CLivePatch>();
        let (bytes, len) = if let Some(pr) = p.as_ref() {
            *is_null = (pr.flags & SIFT_CDCOL_IS_NULL) != 0;
            if *is_null {
                return Ok(true);
            }
            if patch_kind(pr.flags) != (SIFT_CELL_STR as u8) {
                return Ok(false);
            }
            (pr.val.s, u32::from(pr.vlen))
        } else {
            let mut sc = CLiveStrCell {
                p: ptr::null(),
                len: 0,
                isnull: false,
            };
            let r = row;
            sift_rs_granule_point_strs(v.cast(), leaf, &r, 1, ptr::addr_of_mut!(sc).cast())?;
            *is_null = sc.isnull;
            if *is_null {
                return Ok(true);
            }
            (sc.p, sc.len)
        };
        let nd = kd.d.n as usize;
        let offs = opt_slice(kd.d.off, nd + 1);
        let blen = offs.get(nd).copied().unwrap_or(0) as usize;
        let dbytes = opt_slice(kd.d.bytes.cast::<u8>(), blen);
        let val = opt_slice(bytes, len as usize);
        let hit = find_dict_str_code(offs, dbytes, val);
        if hit >= 0 {
            *code = i64::from(hit);
            Ok(true)
        } else if let Some(new_code) = extend_key_dict(kd, val, alloc_cx) {
            *code = new_code;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}
#[inline]
fn add_single_i64(a: &mut CSiftPreaggMeasure, x: i64) {
    a.count_nonnull = 1;
    a.flags = (1u32 << 8) | (1u32 << 20);
    a.u.i.sum_lo = x;
    a.u.i.sum_hi = if x < 0 { -1 } else { 0 };
    a.u.i.min_i = x;
    a.u.i.max_i = x;
}
#[inline]
fn add_single_f8(a: &mut CSiftPreaggMeasure, v: f64) {
    let neg_zero = v == 0.0 && v.is_sign_negative();
    a.count_nonnull = 1;
    a.flags = SIFT_PM_IS_FLOAT | if neg_zero { SIFT_PM_SUM_NEG_ZERO } else { 0 };
    if !v.is_finite() || neg_zero {
        a.scale_or_special = 1;
    }
    if v.is_nan() {
        a.u.f.sum_lo = v;
        a.u.f.max_f = v;
        a.u.f.sum_hi = v;
        a.flags |= SIFT_PM_HAS_NAN;
        return;
    }
    if v.is_infinite() {
        a.flags |= if v > 0.0 {
            SIFT_PM_HAS_PINF
        } else {
            SIFT_PM_HAS_NINF
        };
    } else {
        a.u.f.sum_hi = v;
        a.u.f.sum_lo = 0.0;
    }
    a.u.f.min_f = v;
    a.u.f.max_f = v;
    a.flags |= SIFT_PM_HAS_NONNAN | (1u32 << 8) | (1u32 << 20);
}
pub(super) unsafe fn append_live_row(
    pa: &mut CLivePreagg,
    o: &CSiftF2GranOffer,
    v: *const c_void,
    cd: &CSiftPreaggCubeDesc,
    reads: &CLiveReads,
    gran: &mut CLiveGran,
    row: u16,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_pp_note_stat(101);
        let csize = cd.cell_size();
        let base = gran.cells.add((gran.ncells as usize) * csize);
        gran.ncells += 1;
        sift_pg_base::guard::opt_slice_mut(base.cast::<u8>(), csize).fill(0);
        let grp = &mut *base.cast::<CSiftPreaggGroupHdr>();
        grp.row_count = 1;
        let mut bin = SIFT_PAG_NBINS;
        let dict_cx = pa.pcx;
        for d in 0..(cd.ndims as usize) {
            let dk = cd.dim_kind[d];
            let (mut x, mut is_null) = (0i64, false);
            if dk == SIFT_PDIM_DICT32 {
                if !live_dict_code(
                    o,
                    v,
                    c_int::from(cd.dim_leaf[d]),
                    row,
                    &mut pa.pb.dict[d],
                    dict_cx,
                    &mut x,
                    &mut is_null,
                )? {
                    return Ok(false);
                }
            } else if dk == SIFT_PDIM_INT64
                || dk == SIFT_PDIM_NULLFLAG
                || dk == SIFT_PDIM_MONTH
                || DimKind::from_u8(dk).is_some_and(|k| trunc_stride(k) != 0)
            {
                if !live_value_i64(o, v, c_int::from(cd.dim_leaf[d]), row, &mut x, &mut is_null)?
                    || !live_dim_transform(dk, &mut x, &mut is_null)
                {
                    return Ok(false);
                }
            } else {
                return Ok(false);
            }
            if is_null {
                grp.dim_null_mask |= 1u16 << (d as u32);
            } else {
                grp.keys[d] = x;
            }
        }
        for m in 0..(cd.nmeasures as usize) {
            if ((reads.meas >> (m as u32)) & 1) == 0 && usize::from(cd.bin_meas) != m + 1 {
                continue;
            }
            let pm = &mut *base.add(144 + m * 48).cast::<CSiftPreaggMeasure>();
            let mk = cd.meas_kind[m];
            let mleaf = c_int::from(cd.meas_leaf[m]);
            let mut is_null = false;
            if mk == SIFT_PMEAS_F4 || mk == SIFT_PMEAS_F8 {
                let mut f = 0.0f64;
                if !live_value_scalar(
                    o,
                    v,
                    mleaf,
                    row,
                    SIFT_CELL_F8 as u8,
                    0.0,
                    &mut f,
                    &mut is_null,
                    |vp, l, rp, n, vo, no| sift_rs_granule_point_f8(vp.cast(), l, rp, n, vo, no),
                    |pr| pr.val.f,
                )? {
                    return Ok(false);
                }
                if is_null {
                    continue;
                }
                add_single_f8(pm, f);
                if usize::from(cd.bin_meas) == m + 1 {
                    bin = pag_bin_f8(cd.bin_cut, f);
                    let bins = &mut *base
                        .add(144 + (cd.nmeasures as usize) * 48)
                        .cast::<[u32; 5]>();
                    bins[bin] += 1;
                }
            } else if mk == SIFT_PMEAS_INT64 || mk == SIFT_PMEAS_NUM64 {
                let mut x = 0i64;
                if !live_value_i64(o, v, mleaf, row, &mut x, &mut is_null)? {
                    return Ok(false);
                }
                if is_null {
                    continue;
                }
                add_single_i64(pm, x);
                if mk == SIFT_PMEAS_NUM64 {
                    pm.flags |= SIFT_PM_IS_NUM64;
                    let col_def = &*(*o.schema).cols.add(mleaf as usize);
                    pm.scale_or_special = col_def.scale as u32;
                }
                if usize::from(cd.bin_meas) == m + 1 {
                    bin = pag_bin_i64(cd.bin_cut, x);
                    let bins = &mut *base
                        .add(144 + (cd.nmeasures as usize) * 48)
                        .cast::<[u32; 5]>();
                    bins[bin] += 1;
                }
            } else {
                return Ok(false);
            }
        }
        let naggs = (*pa.spec).naggs.max(0) as usize;
        for d in 0..(cd.ndistinct as usize) {
            if ((reads.dist >> (d as u32)) & 1) == 0 {
                continue;
            }
            let slot = if cd.bin_meas != 0 {
                d * (SIFT_PAG_NBINS + 1) + bin
            } else {
                d
            };
            let rref = &mut *base.add(cd.dist_offset(slot)).cast::<CLiveDistRef>();
            let agg_j = opt_slice(pa.pb.agg, naggs)
                .iter()
                .position(|ab| ab.src == ASRC_DIST && ab.idx == d as i32);
            let dleaf = c_int::from(cd.dist_leaf[d]);
            let (mut x, mut is_null) = (0i64, false);
            let is_dict_dist = agg_j.is_some_and(|j| {
                let dk = (*pa.pb.agg.add(j)).dist_kind;
                dk == SIFT_PDIM_DICT32 || dk == 19
            });
            if is_dict_dist {
                let kd = &mut *pa.pb.dist_dict.cast_mut().add(agg_j.unwrap());
                if !live_dict_code(o, v, dleaf, row, kd, dict_cx, &mut x, &mut is_null)? {
                    return Ok(false);
                }
                if is_null {
                    continue;
                }
                let code32 = x as u32;
                *rref = CLiveDistRef {
                    off: gran.dist.len as u32,
                    len: 4,
                    mode: SIFT_PDIST_U32_LIST | SIFT_PDIST_PATCHED,
                    count: 1,
                };
                call_eb(|eb| {
                    let _ = sift_r3_part_buf_append(
                        ptr::addr_of_mut!(gran.dist).cast(),
                        ptr::addr_of!(code32).cast(),
                        4,
                        eb,
                    );
                })?;
            } else {
                if !live_value_i64(o, v, dleaf, row, &mut x, &mut is_null)? {
                    return Ok(false);
                }
                if is_null {
                    continue;
                }
                append_patched_i64_dist(gran, rref, x)?;
            }
        }
        Ok(true)
    }
}
