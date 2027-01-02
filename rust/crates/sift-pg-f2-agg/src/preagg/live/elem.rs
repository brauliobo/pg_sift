use super::{
    ASRC_DIST, CLiveGranMap, CLivePatch, CLiveStrCell, CSiftAggPreagg, CellDicts, SIFT_CD_ATT_TID_REMAP,
    SIFT_DERIVED_LEAF_BASE, SIFT_DV_MASK_WORDS, SIFT_PAG_NBINS, SIFT_PDIST_PATCHED, SIFT_PDIST_U32_LIST,
    SIFT_PM_IS_NUM64, SIFT_PMEAS_F4, SIFT_PMEAS_F8, SIFT_PMEAS_INT64, SIFT_PMEAS_NUM64, SIFT_PREAGG_DEAD_MAX,
    SiftPreaggReadsC, append_patched_i64_dist, extend_key_dict, live_dv_masks, live_filter_pred_dead, live_open_view,
    live_row_changed, patch_kind, sift_col_delta_patch_next, sift_col_delta_patches_all,
};
use crate::common::closed;
use crate::consts::SIFT_CDCOL_GROUP_REPLACE;
use crate::preagg::cells::CSiftPreaggMeasure;
use crate::preagg::core::abi::{
    CSiftDerivedLeafInput, CSiftPreaggStored, SIFT_COV_CORRECT, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GRANULE_PAYLOAD,
    SIFT_DERIVED_UNSETTLED_DV,
};
use crate::preagg::core::host::{
    pp_preagg_v2_subtract, run_pg_res, sift_derived_classify_leaf, sift_f2e_pg_bms_is_member, sift_host_current_mcxt,
    sift_pg_pp_note_stat, sift_preagg_delta_ok,
};
use crate::preagg::core::source::{
    cd_matches_offer_inner, derived_payload_slot, gran_baseline_inner, stored_granule_why_inner,
};
use crate::preagg::core::source_ledger::stored_cd_inner;
use crate::preagg::core::source_live::read_dv_mask64;
use crate::preagg::core::stored_live::prior_cd_for_offer_stored;
use crate::preagg::core::views::{LiveGranMapRef, LiveGranuleView, PreaggGranMut, StoredView, StoredViewMut};
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::live_elem::{elem_patch_matches_group_rs, sift_r3_rs_preagg_elem_live_replay_row};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_f2_agg::preagg::live_engine::{
    SIFT_CDCOL_IS_NULL, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_MONTH,
    SIFT_PDIM_NULLFLAG, collect_live_delta_with_prior, filter_non_dead_rows, live_dim_transform, pag_bin_f8,
    pag_bin_i64,
};
use sift_f2_agg::preagg::plan_live::{collect_live_delta_masks, find_dict_str_code};
use sift_f2_preagg::wire::SIFT_PM_IS_FLOAT;
use sift_f2_preagg::{DimKind, trunc_stride};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::mem::palloc_aligned_in_checked;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::consts::{SIFT_PM_HAS_NAN, SIFT_PM_HAS_NINF, SIFT_PM_HAS_NONNAN, SIFT_PM_HAS_PINF};
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::manifest::col_delta_overlay::iter::{sift_col_delta_gran_map, sift_rs_col_delta_part_map_free};
use sift_pg_f2_storage::storage::abi::granule_gp::sift_r3_part_buf_append;
use sift_pg_f2_storage::storage::granule::codes::sift_rs_granule_point_strs;
use sift_pg_f2_storage::storage::granule::core::{sift_rs_granule_point_f8, sift_rs_granule_point_ints};
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggDistRef;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
const SIFT_PM_SUM_NEG_ZERO: u32 = 1 << 7;
#[derive(Default)]
pub(crate) struct PriorCdGuard(Option<ptr::NonNull<sift_abi::handles::SiftColDeltaPartMap>>);
impl PriorCdGuard {
    pub(crate) fn from_opt(map: Option<&mut sift_abi::handles::SiftColDeltaPartMap>) -> Self {
        Self(map.map(ptr::NonNull::from))
    }
    pub(crate) fn close(self) -> Result<(), SiftError> {
        let Some(map) = self.0 else { return Ok(()) };
        pg_try(|eb| unsafe { sift_rs_col_delta_part_map_free(map.as_ptr().cast(), eb) })
    }
}
fn elem_prior_cd_for_offer(
    mut stored: StoredViewMut<'_>,
    record: &SiftDerivedRecord,
    o: &GranuleOffer<'_>,
) -> Result<(PriorCdGuard, Option<ptr::NonNull<CLiveGranMap>>), SiftError> {
    unsafe {
        let applied = sift_pg_f2_scope::preagg::api::cd_stamp::stamp_at(
            stored_cd_inner(stored.reborrow(), record)?,
            derived_payload_slot(record, o.g()),
        );
        if applied.is_zero() {
            return Ok((PriorCdGuard::default(), None));
        }
        let Some(out) = prior_cd_for_offer_stored(stored.as_ref(), o, applied)? else {
            return Ok((PriorCdGuard::default(), None));
        };
        let mut out = out;
        let gm = sift_col_delta_gran_map(out.as_ptr().cast(), o.g()).cast::<CLiveGranMap>();
        Ok((PriorCdGuard::from_opt(Some(out.as_mut())), ptr::NonNull::new(gm.cast_mut())))
    }
}
fn scan_elem_patches(
    map: Option<LiveGranMapRef<'_>>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    eff_inputs: Option<&sift_abi::PgBitmapset>,
    mut patched: Option<&mut [u64; SIFT_DV_MASK_WORDS]>,
    elem_patched: &mut [u64; SIFT_DV_MASK_WORDS],
) -> Result<bool, SiftError> {
    let Some(map) = map else { return Ok(false) };
    unsafe {
        let mut it = FromZeros::new_zeroed();
        let mut found = false;
        sift_col_delta_patches_all(&mut it, map.raw());
        while let Some(pr) = sift_col_delta_patch_next(&mut it) {
            if pr.attnum == SIFT_CD_ATT_TID_REMAP {
                continue;
            }
            let (w, bit) = ((pr.row_ordinal >> 6) as usize, 1u64 << (pr.row_ordinal & 63));
            if (pr.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 {
                if !elem_patch_matches_group_rs(o, Some(cd), Some(pr))? {
                    continue;
                }
                if let Some(ref mut pm) = patched {
                    pm[w] |= bit;
                }
                elem_patched[w] |= bit;
                found = true;
                continue;
            }
            if !sift_f2e_pg_bms_is_member(c_int::from(pr.attnum) - 1, eff_inputs.map_or(ptr::null(), ptr::from_ref)) {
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
fn elem_cd_check(
    mut stored: StoredViewMut<'_>,
    record: Option<&SiftDerivedRecord>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    reads_sketches: bool,
    rel_att_bloom: u64,
    rel_inputs: Option<&sift_abi::PgBitmapset>,
    patched: &mut [u64; SIFT_DV_MASK_WORDS],
    cur_elem_patched: &mut [u64; SIFT_DV_MASK_WORDS],
    prior_elem_patched: &mut [u64; SIFT_DV_MASK_WORDS],
    prior: &mut [u64; SIFT_DV_MASK_WORDS],
    prior_cd: &mut PriorCdGuard,
    prior_gm: &mut Option<ptr::NonNull<CLiveGranMap>>,
    has_applied_cd: &mut bool,
) -> Result<CdCheckOutcome, SiftError> {
    unsafe {
        let eff_bloom = if rel_inputs.is_some() { rel_att_bloom } else { stored.att_bloom };
        let eff_inputs = rel_inputs.or_else(|| stored.inputs.as_ref());
        let batch = record.filter(|r| (r.link.flags & SIFT_DERIVED_BATCH_CD) != 0);
        let (matched, has_applied) = cd_matches_offer_inner(stored.reborrow(), record, o, eff_bloom, eff_inputs)?;
        *has_applied_cd = has_applied;
        if !matched {
            let rel_patch = ((o.patch_attnum_bloom() & eff_bloom) != 0) || batch.is_some();
            if !rel_patch || !stored.live || (cd.nsketches > 0 && reads_sketches) {
                return Ok(CdCheckOutcome::Stop(false));
            }
            if let Some(record) = batch {
                let (g, gm) = elem_prior_cd_for_offer(stored.reborrow(), record, o)?;
                *prior_cd = g;
                *prior_gm = gm;
                if gm.is_none() {
                    return Ok(CdCheckOutcome::Stop(false));
                }
            }
            let mut has_live_patch =
                scan_elem_patches(LiveGranMapRef::from_offer(o), o, cd, eff_inputs, Some(patched), cur_elem_patched)?;
            if prior_gm.is_some() {
                has_live_patch |= scan_elem_patches(
                    prior_gm.map(|p| LiveGranMapRef::new(p.as_ref())),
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
        } else if has_applied && let Some(record) = batch {
            let (g, gm) = elem_prior_cd_for_offer(stored.reborrow(), record, o)?;
            *prior_cd = g;
            *prior_gm = gm;
            if gm.is_some() {
                let _ = scan_elem_patches(
                    gm.map(|p| LiveGranMapRef::new(p.as_ref())),
                    o,
                    cd,
                    eff_inputs,
                    None,
                    prior_elem_patched,
                )?;
            }
        }
        if let Some(rr) = record
            && rr.link.src_ndead > 0
        {
            if !crate::preagg::core::source_live::elem_gran_live_ok(&stored, o)
                || (rr.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_UNSETTLED_DV)) != 0
            {
                let (r, _) = stored_granule_why_inner(stored.reborrow(), o)?;
                return Ok(CdCheckOutcome::Stop(r.is_some()));
            }
            let crate::preagg::core::source_ledger::GranuleBaseline::Available(bg) =
                gran_baseline_inner(stored.reborrow(), rr, o)?
            else {
                let (r, _) = stored_granule_why_inner(stored.reborrow(), o)?;
                return Ok(CdCheckOutcome::Stop(r.is_some()));
            };
            if let Some(bg) = bg {
                let _ = read_dv_mask64(bg.as_ref(), None, prior)?;
            }
        }
        Ok(CdCheckOutcome::Continue)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn elem_live_subtract_rs(
    mut stored: Option<&mut CSiftPreaggStored>,
    record: Option<&SiftDerivedRecord>,
    o: &GranuleOffer<'_>,
    cd: Option<&CSiftPreaggCubeDesc>,
    dicts: &mut [CSiftKeyDict],
    dict_cx: Option<&HostMemCtx>,
    reads_in: &SiftPreaggReadsC,
    rel_att_bloom: u64,
    rel_inputs: Option<&sift_abi::PgBitmapset>,
    gr: &mut CPreaggGran,
) -> Result<bool, SiftError> {
    let Some(cd) = cd else { return Ok(false) };

    unsafe {
        let mut prior = [0u64; SIFT_DV_MASK_WORDS];
        let mut dead = [0u64; SIFT_DV_MASK_WORDS];
        let mut patched = [0u64; SIFT_DV_MASK_WORDS];
        let mut cur_elem_patched = [0u64; SIFT_DV_MASK_WORDS];
        let mut prior_elem_patched = [0u64; SIFT_DV_MASK_WORDS];
        let mut prior_cd = PriorCdGuard::default();
        let body = (|| -> Result<bool, SiftError> {
            let mut prior_gm = None;
            let mut has_applied_cd = false;
            if let Some(stored) = stored.as_deref_mut() {
                if let CdCheckOutcome::Stop(ok) = elem_cd_check(
                    StoredViewMut::new(stored),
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
                    &mut prior_cd,
                    &mut prior_gm,
                    &mut has_applied_cd,
                )? {
                    return Ok(ok);
                }
            }
            let prior_gm = prior_gm.map(|p| LiveGranMapRef::new(p.as_ref()));
            if !live_dv_masks(None, o, &mut prior, &mut dead)? {
                return Ok(false);
            }
            let gd_nrows = o.granule_rows();
            let mut rows = [0u16; SIFT_PREAGG_DEAD_MAX];
            let mut append_rows = [0u16; SIFT_PREAGG_DEAD_MAX];
            let (mut n, mut nappend) = if prior_gm.is_none() {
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
                            || stored.as_ref().is_some_and(|st| {
                                live_row_changed(StoredView::new(st), LiveGranMapRef::from_offer(o), prior_gm, r)
                            })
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
            if has_applied_cd && prior_gm.is_none() {
                return Ok(false);
            }
            if prior_gm.is_some()
                && rows[..usize::from(n)]
                    .iter()
                    .any(|&r| ((prior_elem_patched[(r >> 6) as usize] >> (r & 63)) & 1) != 0)
            {
                return Ok(false);
            }
            let derived_dim = cd.dim_leaf[..usize::from(cd.ndims)].iter().any(|&dl| dl >= SIFT_DERIVED_LEAF_BASE);
            let stored_view = stored.as_deref().map(|s| StoredView::new(s));
            if !live_filter_pred_dead(stored_view, o, prior_gm, &mut rows, &mut n)?
                || (nappend > 0
                    && !live_filter_pred_dead(
                        stored_view,
                        o,
                        LiveGranMapRef::from_offer(o),
                        &mut append_rows,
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
                delta_bounded: !derived_dim && sift_preagg_delta_ok(gd_nrows, n.max(nappend)) && !o.is_remapped(),
            });
            if cov != SIFT_COV_CORRECT {
                return Ok(false);
            }
            let mut reads = *reads_in;
            reads.prior_patch = prior_gm.map_or(ptr::null(), |v| ptr::from_ref(v.raw())).cast();
            let mut cell_dicts = CellDicts::new();
            if !dicts.is_empty() {
                cell_dicts.bind(cd, dicts, &mut reads);
            }
            let view = live_open_view(o, cd, &reads, None)?;
            let mut cell_cap = gr.ncells + u32::from(nappend);
            let csize = cd.cell_size();
            let cells =
                palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), (cell_cap as usize) * csize, 8, false)?
                    .cast::<c_void>();

            sift_pg_base::guard::copy_opt(gr.cells, cells, (gr.ncells as usize) * csize);
            gr.cells = cells;
            gr.cx = sift_host_current_mcxt();
            gr.borrowed = false;
            gr.span = ptr::null_mut();
            if n > 0 {
                let ok_sub = pp_preagg_v2_subtract(
                    cd,
                    gr,
                    view.raw(),
                    &rows[0],
                    u64::from(n),
                    ptr::from_ref(&reads) as usize as u64,
                )?;
                if !ok_sub {
                    return Ok(false);
                }
            }
            for &arow in &append_rows[..usize::from(nappend)] {
                if !sift_r3_rs_preagg_elem_live_replay_row(
                    o,
                    &view,
                    cd,
                    dicts,
                    dict_cx,
                    reads.dist,
                    PreaggGranMut::new(gr),
                    &mut cell_cap,
                    arow,
                )? {
                    return Ok(false);
                }
            }
            Ok(true)
        })();
        closed(body, prior_cd.close())
    }
}
pub extern "C" fn sift_preagg_elem_live_subtract(
    stored: Option<&mut CSiftPreaggStored>,
    record: Option<&SiftDerivedRecord>,
    o: &GranuleOffer<'_>,
    cd: Option<&CSiftPreaggCubeDesc>,
    dicts: Option<&mut [CSiftKeyDict; crate::preagg::elem_month::SIFT_PREAGG_MAX_DIMS]>,
    reads_in: Option<&SiftPreaggReadsC>,
    rel_att_bloom: u64,
    rel_inputs: Option<&sift_abi::PgBitmapset>,
    gran: Option<&mut CPreaggGran>,
) -> bool {
    run_pg_res(false, || {
        let Some((reads, gran)) = reads_in.zip(gran) else { return Ok(false) };
        let ndims = cd.map_or(0, |c| usize::from(c.ndims));
        let dicts = dicts.map_or(&mut [][..], |d| &mut d[..ndims]);
        elem_live_subtract_rs(stored, record, o, cd, dicts, None, reads, rel_att_bloom, rel_inputs, gran)
    })
}
#[inline]
fn decode_patch_val<T: Copy>(
    pr: &CLivePatch,
    want_kind: u8,
    zero: T,
    val: &mut T,
    is_null: &mut bool,
    read_val: fn(&CLivePatch) -> T,
) -> bool {
    *is_null = (pr.flags & SIFT_CDCOL_IS_NULL) != 0;
    if !*is_null && patch_kind(pr.flags) != want_kind {
        return false;
    }
    *val = if *is_null { zero } else { read_val(pr) };
    true
}
#[inline]
fn live_value_scalar<T: Copy>(
    o: &GranuleOffer<'_>,
    v: &LiveGranuleView,
    leaf: c_int,
    row: u16,
    cell_kind: u8,
    zero: T,
    val: &mut T,
    is_null: &mut bool,
    read_point: unsafe fn(
        &sift_pg_col::host::types::CGranuleView,
        c_int,
        &[u16],
        &mut [T],
        &mut [bool],
    ) -> Result<(), SiftError>,
    extract: fn(&CLivePatch) -> T,
) -> Result<bool, SiftError> {
    unsafe {
        let p = crate::preagg::live::row_patch(LiveGranMapRef::from_offer(o), leaf, row);
        let Some(pr) = p else {
            read_point(v.raw(), leaf, &[row], core::slice::from_mut(val), core::slice::from_mut(is_null))?;
            return Ok(true);
        };
        Ok(decode_patch_val(pr, cell_kind, zero, val, is_null, extract))
    }
}
#[inline]
fn live_value_i64(
    o: &GranuleOffer<'_>,
    v: &LiveGranuleView,
    leaf: c_int,
    row: u16,
    val: &mut i64,
    is_null: &mut bool,
) -> Result<bool, SiftError> {
    live_value_scalar(o, v, leaf, row, SIFT_CELL_INT as u8, 0, val, is_null, sift_rs_granule_point_ints, |pr| unsafe {
        pr.val.i
    })
}
#[allow(clippy::too_many_arguments)]
fn live_dict_code(
    o: &GranuleOffer<'_>,
    v: &LiveGranuleView,
    leaf: c_int,
    row: u16,
    kd: &mut CSiftKeyDict,
    alloc_cx: Option<&HostMemCtx>,
    code: &mut i64,
    is_null: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        if kd.d.off.is_null() || kd.d.bytes.is_null() {
            return Ok(false);
        }
        let p = crate::preagg::live::row_patch(LiveGranMapRef::from_offer(o), leaf, row);
        let (bytes, len) = if let Some(pr) = p {
            *is_null = (pr.flags & SIFT_CDCOL_IS_NULL) != 0;
            if *is_null {
                return Ok(true);
            }
            if patch_kind(pr.flags) != (SIFT_CELL_STR as u8) {
                return Ok(false);
            }
            (pr.val.s, u32::from(pr.vlen))
        } else {
            let mut sc = CLiveStrCell { p: ptr::null(), len: 0, isnull: false };
            let r = row;
            sift_rs_granule_point_strs(v.raw(), leaf, &[r], core::slice::from_mut(&mut *ptr::addr_of_mut!(sc).cast()))?;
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
        } else if let Some(new_code) = extend_key_dict(kd, val, alloc_cx)? {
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
        a.flags |= if v > 0.0 { SIFT_PM_HAS_PINF } else { SIFT_PM_HAS_NINF };
    } else {
        a.u.f.sum_hi = v;
        a.u.f.sum_lo = 0.0;
    }
    a.u.f.min_f = v;
    a.u.f.max_f = v;
    a.flags |= SIFT_PM_HAS_NONNAN | (1u32 << 8) | (1u32 << 20);
}
pub(super) fn append_live_row(
    pa: &mut CSiftAggPreagg,
    o: &GranuleOffer<'_>,
    v: &LiveGranuleView,
    cd: &CSiftPreaggCubeDesc,
    reads: &SiftPreaggReadsC,
    mut gran: PreaggGranMut<'_>,
    row: u16,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_pp_note_stat(101);
        let csize = cd.cell_size();
        let cell_idx = gran.ncells as usize;
        gran.ncells += 1;
        let all_cells = opt_slice_mut(gran.cells.cast::<u8>(), (cell_idx + 1) * csize);
        let cell = &mut all_cells[cell_idx * csize..];
        cell.fill(0);
        let grp = crate::preagg::cells::view::cell_at_mut::<CSiftPreaggGroupHdr>(cell, 0);
        grp.row_count = 1;
        let mut bin = SIFT_PAG_NBINS;
        let dict_cx = pa.pcx.as_ref();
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
            let pm = crate::preagg::cells::view::cell_at_mut::<CSiftPreaggMeasure>(cell, 144 + m * 48);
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
                    sift_rs_granule_point_f8,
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
                    let bins =
                        crate::preagg::cells::view::cell_at_mut::<[u32; 5]>(cell, 144 + (cd.nmeasures as usize) * 48);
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
                    let col_def = &o.columns()[mleaf as usize];
                    pm.scale_or_special = col_def.scale as u32;
                }
                if usize::from(cd.bin_meas) == m + 1 {
                    bin = pag_bin_i64(cd.bin_cut, x);
                    let bins =
                        crate::preagg::cells::view::cell_at_mut::<[u32; 5]>(cell, 144 + (cd.nmeasures as usize) * 48);
                    bins[bin] += 1;
                }
            } else {
                return Ok(false);
            }
        }
        let naggs = (&*pa.spec).calls.len();
        let aggs = opt_slice(pa.pb.agg, naggs);
        let dist_dicts = opt_slice_mut(pa.pb.dist_dict, naggs);
        for d in 0..(cd.ndistinct as usize) {
            if ((reads.dist >> (d as u32)) & 1) == 0 {
                continue;
            }
            let slot = if cd.bin_meas != 0 { d * (SIFT_PAG_NBINS + 1) + bin } else { d };
            let rref = crate::preagg::cells::view::cell_at_mut::<SiftPreaggDistRef>(cell, cd.dist_offset(slot));
            let agg_j = aggs.iter().position(|ab| ab.src == ASRC_DIST && ab.idx == d as i32);
            let dleaf = c_int::from(cd.dist_leaf[d]);
            let (mut x, mut is_null) = (0i64, false);
            let dict_dist_j = agg_j.filter(|&j| {
                let dk = aggs[j].dist_kind as u8;
                dk == SIFT_PDIM_DICT32 || dk == 19
            });
            if let Some(j) = dict_dist_j {
                let kd = &mut dist_dicts[j];
                if !live_dict_code(o, v, dleaf, row, kd, dict_cx, &mut x, &mut is_null)? {
                    return Ok(false);
                }
                if is_null {
                    continue;
                }
                let code32 = x as u32;
                *rref = SiftPreaggDistRef {
                    off: gran.dist.len as u32,
                    len: 4,
                    mode: SIFT_PDIST_U32_LIST | SIFT_PDIST_PATCHED,
                    count: 1,
                };
                pg_try(|eb| {
                    sift_r3_part_buf_append(
                        &mut *ptr::addr_of_mut!(gran.dist).cast(),
                        core::slice::from_ref(&code32),
                        &mut *eb,
                    )
                })?;
            } else {
                if !live_value_i64(o, v, dleaf, row, &mut x, &mut is_null)? {
                    return Ok(false);
                }
                if is_null {
                    continue;
                }
                append_patched_i64_dist(gran.reborrow(), rref, x)?;
            }
        }
        Ok(true)
    }
}
