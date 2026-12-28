use super::abi::{
    CLivePart, CSiftAggPreagg, CSiftPlanSnapshot, CSiftPreaggMonthDaySplit, CSiftPreaggStored,
    CSiftStoreQuals, RELKIND_INDEX, RELKIND_RELATION, SIFT_DERIVED_GLOBAL_GEN,
    SIFT_DERIVED_GLOBAL_MEMBER, SIFT_PART_FLAG_DV_SETTLED, SIFT_PART_ID_ANY,
    SIFT_PREAGG_FB_GRANULE_NOT_STORED, SIFT_PREAGG_FB_NONE, SIFT_PREAGG_FB_OPEN_FAILED,
    SIFT_PREAGG_FB_PART_MULTI_GRANULE, SIFT_PREAGG_FB_PREDS_UNANSWERABLE,
    SIFT_PREAGG_FB_QUALS_UNUSABLE, SIFT_PREAGG_GLOBAL, SIFT_PREAGG_GRANULE,
    SIFT_PREAGG_UNIT_PER_GRANULE, SIFT_VIS_PART_SETTLED_DV,
};
use super::cost::scan_preds_inner;
use super::host::{
    SiftPgPpCallCArgs, has_err, pg_alloc_cur, pg_bms_free, pg_env, pg_list_free, pg_list_len,
    pg_list_nth, pg_list_nth_oid, pg_mcxt_switch, pg_plan_cache_get, pg_rel_info,
    pg_snapshot_is_mvcc, run_pg_ret, sift_derived_get, sift_derived_record, sift_host_current_mcxt,
    sift_pg_pp_call_c, sift_pg_pp_note_stat, sift_pg_pp_rel_op, store_open_inner,
};
use super::preagg_granule_visible_inner;
use super::pred::compile_qual_inner;
use super::source::{
    LivePartsInnerArgs, copy_cstr_to_buf, derived_payload_slot, live_parts_inner,
    live_record_inner, part_hdr_ngranules, preagg_offer_reads_partials, preagg_record_unit,
    stored_close_inner, stored_ensure_ledger_inner, stored_granule_why_inner, stored_open_inner,
    stored_part_inner, stored_residual_inner,
};
use super::stored_live::{FoldDerivedArgs, fill_live_checks, fold_derived};
use crate::common::{host_free_ptr, sift_host_pg_mcxt_reset};
use crate::preagg::elem_month::{
    CSiftF2GranOffer, sift_agg_preagg_cube_is_day_for_leaf, sift_agg_preagg_cube_is_month_for_leaf,
    sift_agg_preagg_find_date_span,
};
use crate::preagg::source_plan::sift_preagg_fallback_slug;
use crate::preagg::source_preds::{CSiftPreaggPlanPredQuery, sift_rs_preagg_layout_cube_preds_ok};
use crate::preagg::time::CSiftPreaggQual;
use crate::source::pred::set::sift_f2_pred_sets_new;
use crate::source::qual_dim::sift_r3_rs_preagg_stored_implied_preds;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COL_CMP_GE, SIFT_COL_CMP_LE};
use sift_abi::handles::{ScanKeyData, SiftColSchema, SiftScopeRouter};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_agg::preagg::source_rank::{collect_global_member_skips, stored_try_precheck_reason};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftDeltaStats;
use sift_pg_agg_exec::compat::execution_kernels::group_cells::sift_agg_group_takes_cells;
use sift_pg_agg_plan_cold::plan::maint::inspect::sift_maint_rel_obs_note_preagg;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::storage::abi::SiftPartDesc;
use sift_pg_f2_storage::storage::cube::scope::sift_scope_router_wants_part;
use sift_pg_f2_storage::storage::l0::ops::stage_exports::sift_stage_has_pending;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValUnion, SiftColValue};
use sift_pg_f2_storage::storage::part::base::format_exports::sift_r3_part_open_desc;
use sift_pg_f2_storage::storage::part::vis::{
    sift_rs_part_inserts_visible, sift_vis_part_class, sift_vis_snap_xmin,
};
#[inline]
pub(super) unsafe fn note_preagg_fallback(pa: *mut CSiftAggPreagg, why: u32) {
    let slug = sift_preagg_fallback_slug(why);
    if pa.is_null() || slug.is_null() {
        return;
    }
    unsafe {
        let st = (*pa).stats;
        if !st.is_null() && (*st).coverage.reason[0] == 0 {
            let bytes = core::ffi::CStr::from_ptr(slug).to_bytes();
            copy_cstr_to_buf(&mut (*st).coverage.reason, bytes);
        }
    }
}
pub unsafe extern "C" fn sift_agg_preagg_attach(
    pa: *mut CSiftAggPreagg,
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
) {
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |err| {
            if pa.is_null() || (*(*pa).spec).derived_preagg == 0 {
                return;
            }
            let par = &mut *pa;
            let sr = &*par.spec;
            if stored_open_inner(
                &mut par.stored,
                heap,
                base,
                sr.derived_preagg,
                sr.fact_quals,
                -1,
                err,
            ) && !has_err(err)
            {
                par.base = base.cast();
                if !sr.derived_quals_implied && !sr.vqual.is_null() {
                    let res = stored_residual_inner(&par.stored, par.spec, err);
                    return_on_error!(err);
                    let nq = pg_list_len((*res).vqual.cast());
                    par.stored_quals = ptr::null_mut();
                    par.stored_nquals = 0;
                    par.stored_nqual_leaves = 0;
                    par.stored_quals_unusable = false;
                    if nq > 0 {
                        let mut nleaves = 0;
                        let sq = pg_alloc_cur((nq as usize) * size_of::<CSiftPreaggQual>(), true)
                            .cast::<CSiftPreaggQual>();
                        let mut ok = true;
                        for i in 0..nq {
                            if !compile_qual_inner(
                                pg_list_nth((*res).vqual.cast(), i).cast(),
                                sq.add(i as usize),
                                &mut nleaves,
                                err,
                            ) || has_err(err)
                            {
                                ok = false;
                                break;
                            }
                        }
                        return_on_error!(err);
                        if !ok {
                            host_free_ptr(sq);
                            par.stored_quals_unusable = true;
                            note_preagg_fallback(pa, SIFT_PREAGG_FB_QUALS_UNUSABLE);
                        } else {
                            par.stored_quals = sq;
                            par.stored_nquals = nq;
                            par.stored_nqual_leaves = nleaves;
                        }
                    }
                }
            } else if !has_err(err) {
                note_preagg_fallback(pa, SIFT_PREAGG_FB_OPEN_FAILED);
                sift_maint_rel_obs_note_preagg(pg_env().dbid, sr.derived_preagg, 0, 0, 1);
            }
        });
    }
}
pub(crate) unsafe fn close_stored_inner(pa: *mut CSiftAggPreagg, err: *mut SiftErrBuf) {
    if pa.is_null() {
        return;
    }
    unsafe {
        let par = &mut *pa;
        if !par.stored.index.is_null() {
            let relid = pg_rel_info(par.stored.index, false, err).oid;
            if !has_err(err) {
                let dbid = pg_env().dbid;
                if par.stored.scanned {
                    if !par.stats.is_null() && (*par.stats).rows > 0 {
                        sift_maint_rel_obs_note_preagg(dbid, relid, 0, (*par.stats).rows, 0);
                    }
                } else if !par.stats.is_null() && ((*par.stats).rows > 0 || (*par.stats).grans > 0)
                {
                    sift_maint_rel_obs_note_preagg(dbid, relid, 0, 0, 1);
                }
            }
        }
        stored_close_inner(&mut par.stored, &mut *err);
        stored_close_inner(&mut par.month_stored, &mut *err);
    }
}
pub(super) fn merge_delta_stats(dst: &mut CSiftDeltaStats, src: &CSiftDeltaStats) {
    dst.direct += src.direct;
    dst.parts += src.parts;
    dst.granules += src.granules;
    dst.residual += src.residual;
    dst.updates += src.updates;
    dst.ignored += src.ignored;
    dst.deletes += src.deletes;
    dst.inserts += src.inserts;
    dst.peak = dst.peak.max(src.peak);
    dst.partitions += src.partitions;
    dst.pages += src.pages;
    if dst.reason[0] == 0 && src.reason[0] != 0 {
        dst.reason = src.reason;
    }
}
unsafe fn tracked_part_visible(
    par: &mut CSiftAggPreagg,
    desc: *const SiftPartDesc,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        if (*par.vet).heard_xmin == 0 {
            return false;
        }
        sift_host_pg_mcxt_reset(par.gcx, err);
        return_on_error!(err, false);
        let old = pg_mcxt_switch(par.gcx);
        let mut part = ptr::null_mut();
        sift_r3_part_open_desc(
            par.base.cast(),
            desc.cast(),
            SIFT_PART_ID_ANY,
            &mut part,
            err,
        );
        let mut vis = false;
        if !has_err(err) && !part.is_null() {
            crate::guard::run_ffi(err, || {
                sift_rs_part_inserts_visible(
                    par.base.cast(),
                    part.cast_const(),
                    (*par.vet).snap,
                    &mut vis,
                )
            });
        }
        pg_mcxt_switch(old);
        !has_err(err) && vis
    }
}
pub unsafe extern "C" fn sift_agg_preagg_try_part(
    pa: *mut CSiftAggPreagg,
    part: *const SiftPartDesc,
    schema: *const SiftColSchema,
    visible: bool,
) -> bool {
    unsafe {
        run_pg_ret(ptr::null_mut(), false, |err| {
            if pa.is_null()
                || (*pa).stored_nquals != 0
                || (*pa).stored_quals_unusable
                || (*pa).stored.index.is_null()
                || (*pa).stored.granularity == SIFT_PREAGG_GRANULE
                || !sift_agg_group_takes_cells((*pa).group.cast())
            {
                return false;
            }
            let rec = stored_part_inner(&mut (*pa).stored, part, err);
            if has_err(err)
                || rec.is_null()
                || (!visible && !tracked_part_visible(&mut *pa, part, err))
            {
                return false;
            }
            return_on_error!(err, false);
            let mut offer = CSiftF2GranOffer::default();
            offer.rel = (*pa).base.cast();
            offer.schema = schema.cast();
            offer.desc = part.cast();
            let ng = u64::from((*part).ngranules);
            if !fold_derived(FoldDerivedArgs {
                pa,
                record: rec,
                offer: &offer,
                g: 0,
                parts: ptr::null(),
                count: 0,
                ng,
                err,
            }) || has_err(err)
            {
                return false;
            }
            (*(*pa).stats).grans_preagg += ng;
            true
        })
    }
}
unsafe fn stored_plan_preds_ok(
    pa: *const CSiftAggPreagg,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let (par, or) = (&*pa, &*o);
        if (*par.spec).derived_quals_implied || or.npreds == 0 || or.rows_pass {
            return true;
        }
        if par.stored.plan_layout.ncubes <= 0 {
            return false;
        }
        let mut implied = ptr::null_mut();
        if pg_rel_info(par.stored.index, false, err).has_pred && !has_err(err) {
            sift_r3_rs_preagg_stored_implied_preds(
                ptr::addr_of!(par.stored).cast(),
                or.rel.cast(),
                or.schema.cast(),
                or.preds.cast(),
                or.npreds,
                &mut implied,
                &mut *err,
            );
        }
        return_on_error!(err, false);
        let q = CSiftPreaggPlanPredQuery {
            layout: &par.stored.plan_layout,
            offer: o,
            schema: ptr::null(),
            preds: or.preds,
            npred: or.npreds,
            implied,
            psets: ptr::null_mut(),
            want_kind: -1,
            reject_all_uncovered_without_zones: false,
            cube_ok: None,
            cube_arg: ptr::null_mut(),
        };
        let mut ok = false;
        for c in 0..par.stored.plan_layout.ncubes {
            if sift_rs_preagg_layout_cube_preds_ok(&q, c) {
                ok = true;
                break;
            }
        }
        pg_bms_free(implied);
        ok
    }
}
unsafe fn row_open_month_partner(
    par: &mut CSiftAggPreagg,
    o: &CSiftF2GranOffer,
    date_leaf: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        if par.month_stored_tried {
            return !par.month_stored.index.is_null();
        }
        par.month_stored_tried = true;
        let am = pg_env().preagg_am;
        if am == 0 || par.base.is_null() || par.stored.index.is_null() || o.rel.is_null() {
            return false;
        }
        let day_oid = pg_rel_info(par.stored.index, false, err).oid;
        let ri = pg_rel_info(o.rel, false, err);
        return_on_error!(err, false);
        let heap = if ri.relkind == RELKIND_RELATION as u8 {
            o.rel
        } else if ri.relkind == RELKIND_INDEX as u8 && ri.is_index {
            sift_pg_pp_rel_op(
                0,
                ri.indrelid,
                ptr::null_mut(),
                0,
                ptr::null(),
                ptr::null(),
                err,
            )
            .cast()
        } else {
            return false;
        };
        if has_err(err) || heap.is_null() {
            return false;
        }
        let indexes = sift_pg_pp_rel_op(4, 0, heap, 0, ptr::null(), ptr::null(), err);
        let mut found = false;
        if !has_err(err) {
            let n = pg_list_len(indexes.cast());
            for i in 0..n {
                let ixoid = pg_list_nth_oid(indexes.cast(), i);
                if ixoid == day_oid {
                    continue;
                }
                let relam =
                    sift_pg_pp_rel_op(5, ixoid, ptr::null_mut(), 0, ptr::null(), ptr::null(), err)
                        as usize as u32;
                if has_err(err) || relam != am {
                    if has_err(err) {
                        break;
                    }
                    continue;
                }
                let mut st: CSiftPreaggStored = core::mem::zeroed();
                if !stored_open_inner(
                    &mut st,
                    heap,
                    par.base.cast(),
                    ixoid,
                    (*par.spec).fact_quals,
                    -1,
                    err,
                ) || has_err(err)
                {
                    if has_err(err) {
                        break;
                    }
                    continue;
                }
                if st.plan_layout.ncubes > 0
                    && sift_agg_preagg_cube_is_month_for_leaf(&st.plan_layout.cube[0], date_leaf)
                {
                    par.month_stored = st;
                    found = true;
                    break;
                }
                stored_close_inner(&mut st, &mut *err);
                if has_err(err) {
                    break;
                }
            }
        }
        pg_list_free(indexes.cast());
        if heap != o.rel {
            let mut ce = SiftErrBuf::default();
            sift_pg_pp_rel_op(3, 0, heap, 0, ptr::null(), ptr::null(), &mut ce);
        }
        found && !has_err(err)
    }
}
unsafe fn row_try_combine_month_day(
    pa: *mut CSiftAggPreagg,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let par = &mut *pa;
        let or = &*o;
        if or.npreds < 2
            || or.preds.is_null()
            || or.schema.is_null()
            || par.stored.plan_layout.ncubes <= 0
        {
            return false;
        }
        let mut lo_idx = 0;
        let mut hi_idx = 0;
        let mut date_leaf = -1;
        let mut split = CSiftPreaggMonthDaySplit::default();
        if !sift_agg_preagg_find_date_span(
            or.preds,
            or.npreds,
            or.schema,
            &mut lo_idx,
            &mut hi_idx,
            &mut date_leaf,
            ptr::addr_of_mut!(split),
        ) || !sift_agg_preagg_cube_is_day_for_leaf(&par.stored.plan_layout.cube[0], date_leaf)
        {
            return false;
        }
        if !row_open_month_partner(&mut *pa, &*(o), date_leaf, err) || has_err(err) {
            return false;
        }
        let day_rec = stored_granule_why_inner(&mut par.stored, o, ptr::null_mut(), err);
        if has_err(err) || day_rec.is_null() || (*day_rec).link.derived_gen == 0 {
            return false;
        }
        let mut fold_month_now = true;
        let month_rec = if par.month_stored.granularity != SIFT_PREAGG_GRANULE {
            if par.month_part_gen == (*or.desc).part_gen {
                if !par.month_part_ok {
                    return false;
                }
                fold_month_now = false;
                ptr::null()
            } else {
                let mr = stored_part_inner(&mut par.month_stored, or.desc.cast(), err);
                if has_err(err) || mr.is_null() || (*mr).link.derived_gen == 0 {
                    par.month_part_gen = (*or.desc).part_gen;
                    par.month_part_ok = false;
                    return false;
                }
                mr
            }
        } else {
            let mr = stored_granule_why_inner(&mut par.month_stored, o, ptr::null_mut(), err);
            if has_err(err) || mr.is_null() || (*mr).link.derived_gen == 0 {
                return false;
            }
            mr
        };
        let preds = or.preds.cast_mut();
        let orig_lo = *preds.add(lo_idx as usize);
        let orig_hi = *preds.add(hi_idx as usize);
        let mut tmp_lo = SiftColValue {
            v: SiftColValUnion { i: 0 },
            len: 0,
            lo: 0,
            isnull: false,
            overflow: false,
            xp: ptr::null(),
            xplen: 0,
            tag: 0,
        };
        let mut tmp_hi = tmp_lo;
        let tmp_lo_p = ptr::addr_of_mut!(tmp_lo);
        let tmp_hi_p = ptr::addr_of_mut!(tmp_hi);
        (*preds.add(lo_idx as usize)).op = SIFT_COL_CMP_GE;
        (*preds.add(lo_idx as usize)).vals = tmp_lo_p.cast_const();
        (*preds.add(hi_idx as usize)).op = SIFT_COL_CMP_LE;
        (*preds.add(hi_idx as usize)).vals = tmp_hi_p.cast_const();
        let mut ok = true;
        if fold_month_now {
            let mut month_offer = *or;
            let is_part = par.month_stored.granularity != SIFT_PREAGG_GRANULE;
            let slot = if is_part {
                0
            } else {
                derived_payload_slot(&*month_rec, or.g)
            };
            let grans = if is_part {
                u64::from((*or.desc.cast::<SiftPartDesc>()).ngranules)
            } else {
                1
            };
            if is_part {
                month_offer.g = 0;
                month_offer.gd = ptr::null();
                month_offer.phys = ptr::null();
            }
            (*tmp_lo_p).v.i = i64::from(split.interior_lo);
            (*tmp_hi_p).v.i = i64::from(split.interior_hi);
            core::mem::swap(&mut par.stored, &mut par.month_stored);
            par.pb.bound = false;
            par.pb_alt.bound = false;
            ok = stored_plan_preds_ok(pa, &month_offer, err)
                && !has_err(err)
                && fold_derived(FoldDerivedArgs {
                    pa,
                    record: month_rec,
                    offer: &month_offer,
                    g: slot,
                    parts: ptr::null(),
                    count: 0,
                    ng: grans,
                    err,
                });
            core::mem::swap(&mut par.stored, &mut par.month_stored);
            par.pb.bound = false;
            par.pb_alt.bound = false;
            if is_part {
                par.month_part_gen = (*or.desc).part_gen;
                par.month_part_ok = ok;
            }
        }
        for i in 0..(split.nboundary.max(0) as usize) {
            if !ok || has_err(err) {
                break;
            }
            (*tmp_lo_p).v.i = i64::from(split.boundary[i].lo);
            (*tmp_hi_p).v.i = i64::from(split.boundary[i].hi);
            let slot = derived_payload_slot(&*day_rec, or.g);
            ok = fold_derived(FoldDerivedArgs {
                pa,
                record: day_rec,
                offer: o,
                g: slot,
                parts: ptr::null(),
                count: 0,
                ng: 1,
                err,
            });
        }
        *preds.add(lo_idx as usize) = orig_lo;
        *preds.add(hi_idx as usize) = orig_hi;
        ok && !has_err(err)
    }
}
unsafe fn stored_fallback_residual(pa: *mut CSiftAggPreagg, why: u32) -> bool {
    unsafe {
        note_preagg_fallback(pa, why);
        if !(*pa).stats.is_null() {
            (*(*pa).stats).coverage.residual += 1;
        }
    }
    false
}
pub(crate) unsafe fn try_stored_inner(
    pa: *mut CSiftAggPreagg,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let par = &mut *pa;
        let or = &*o;
        if par.stored.index.is_null() {
            if (*par.spec).derived_preagg != 0 && !par.stats.is_null() {
                (*par.stats).coverage.residual += 1;
            }
            return false;
        }
        if !stored_plan_preds_ok(pa, o, err) || has_err(err) {
            return if has_err(err) {
                false
            } else {
                stored_fallback_residual(pa, SIFT_PREAGG_FB_PREDS_UNANSWERABLE)
            };
        }
        let is_gran = par.stored.granularity == SIFT_PREAGG_GRANULE;
        let desc = &*or.desc.cast::<SiftPartDesc>();
        let dv_unsettled = !is_gran
            && desc.dv_blk != INVALID_BLOCK_NUMBER
            && ((u32::from(desc.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0
                || or.snap.is_null()
                || sift_vis_part_class(or.desc.cast(), false, sift_vis_snap_xmin(or.snap))
                    > SIFT_VIS_PART_SETTLED_DV);
        let gran_vis = preagg_granule_visible_inner(pa, o, err);
        return_on_error!(err, false);
        let mut live_ins_vis = false;
        if !gran_vis && par.stored.live && (*par.vet).heard_xmin != 0 {
            crate::guard::run_ffi(err, || {
                sift_rs_part_inserts_visible(or.rel, or.part, or.snap, &mut live_ins_vis)
            });
            return_on_error!(err, false);
        }
        let pre_why = stored_try_precheck_reason(
            or.vis == 2,
            is_gran,
            desc.dv_blk != INVALID_BLOCK_NUMBER,
            dv_unsettled,
            gran_vis,
            live_ins_vis,
        );
        if pre_why != SIFT_PREAGG_FB_NONE {
            return stored_fallback_residual(pa, pre_why);
        }
        if row_try_combine_month_day(pa, o, err) {
            return true;
        }
        return_on_error!(err, false);
        let mut why = SIFT_PREAGG_FB_NONE;
        let mut record =
            if par.stored.live && is_gran && !pg_env().serializable && pg_snapshot_is_mvcc(or.snap)
            {
                live_record_inner(
                    &mut par.stored,
                    or.desc.cast(),
                    or.g,
                    &mut (*par.stats).coverage,
                    err,
                )
            } else {
                stored_granule_why_inner(&mut par.stored, o, &mut why, err)
            };
        return_on_error!(err, false);
        if !record.is_null()
            && !is_gran
            && part_hdr_ngranules(or.part.cast()) != 1
            && preagg_record_unit(&par.stored, record, or.desc.cast())
                != SIFT_PREAGG_UNIT_PER_GRANULE
            && !preagg_offer_reads_partials(&par.stored, &*record, &*o)
        {
            record = ptr::null();
            why = SIFT_PREAGG_FB_PART_MULTI_GRANULE;
        }
        if record.is_null() || (*record).link.derived_gen == 0 {
            return stored_fallback_residual(
                pa,
                if why == SIFT_PREAGG_FB_NONE {
                    SIFT_PREAGG_FB_GRANULE_NOT_STORED
                } else {
                    why
                },
            );
        }
        let slot = derived_payload_slot(&*record, or.g);
        if !fold_derived(FoldDerivedArgs {
            pa,
            record,
            offer: o,
            g: slot,
            parts: ptr::null(),
            count: 0,
            ng: 1,
            err,
        }) {
            if !has_err(err) && !par.stats.is_null() {
                (*par.stats).coverage.residual += 1;
            }
            return false;
        }
        true
    }
}
struct FoldGlobalArgs<'a0, 'a1> {
    pa: *mut CSiftAggPreagg,
    parts: *const CLivePart,
    n: c_int,
    total: c_int,
    filter: &'a0 CSiftF2GranOffer,
    skip: *mut u64,
    nskip: &'a1 mut c_int,
    err: *mut SiftErrBuf,
}
unsafe fn fold_global(
    FoldGlobalArgs {
        pa,
        parts,
        n,
        total,
        filter,
        skip,
        nskip,
        err,
    }: FoldGlobalArgs<'_, '_>,
) -> bool {
    unsafe {
        let par = &mut *pa;
        if !stored_ensure_ledger_inner(&mut par.stored, err) || has_err(err) {
            return false;
        }
        let global = sift_derived_record(&par.stored.ledger, SIFT_DERIVED_GLOBAL_GEN);
        sift_pg_pp_note_stat(104);
        if global.is_null() || (*global).link.derived_gen == 0 {
            return false;
        }
        let mut members: c_int = 0;
        for i in 0..par.stored.ledger.n {
            let mut item = SiftDerivedRecord::default();
            let r = sift_derived_get(&par.stored.ledger, i, &mut item);
            if ((*r).link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0 {
                members += 1;
            }
        }
        if n <= 0 || members <= 0 || members > n {
            return false;
        }
        let chk = fill_live_checks(opt_slice(parts, n as usize), n as usize);
        let skip_sl = opt_slice_mut(skip, n as usize);
        let Some((ns, ng)) = collect_global_member_skips(&chk, members as usize, skip_sl) else {
            return false;
        };
        *nskip = ns as c_int;
        let mut offer = *filter;
        offer.desc = ptr::addr_of!((*global).part).cast();
        if !fold_derived(FoldDerivedArgs {
            pa,
            record: global,
            offer: &offer,
            g: 0,
            parts,
            count: n,
            ng,
            err,
        }) || has_err(err)
        {
            return false;
        }
        let st = &mut *par.stats;
        st.grans_preagg += ng;
        st.global_rollups_used += 1;
        st.unmerged_delta_parts += (total - members) as u64;
        true
    }
}
pub(crate) struct PreaggCoverInnerArgs {
    pub(crate) pa: *mut CSiftAggPreagg,
    pub(crate) heap: *mut HostRel,
    pub(crate) base: *mut u8,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) router: *const c_void,
    pub(crate) preds: *const SiftColPred,
    pub(crate) npreds: c_int,
    pub(crate) skip: *mut *const u64,
    pub(crate) nskip: *mut c_int,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn preagg_cover_inner(
    PreaggCoverInnerArgs {
        pa,
        heap,
        base,
        snap,
        router,
        preds,
        npreds,
        skip,
        nskip,
        err,
    }: PreaggCoverInnerArgs,
) -> *const CSiftPlanSnapshot {
    unsafe {
        if pa.is_null()
            || (*pa).stored.index.is_null()
            || (*pa).stored.granularity == SIFT_PREAGG_GRANULE
            || *nskip != 0
            || pg_env().serializable
            || !pg_snapshot_is_mvcc(snap)
            || !sift_agg_group_takes_cells((*pa).group.cast())
        {
            return ptr::null();
        }
        let par = &mut *pa;
        if !pg_env().in_recovery && sift_stage_has_pending(base.cast()) {
            sift_pg_pp_call_c(
                17,
                base.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                SiftPgPpCallCArgs { u1: 0, err },
            );
            return_on_error!(err, ptr::null());
        }
        let store = store_open_inner(base.cast(), &mut *err);
        let mut plan = if !has_err(err) {
            pg_plan_cache_get(base.cast(), store, false, heap == base.cast(), &mut *err)
        } else {
            ptr::null()
        };
        if has_err(err) || store.is_null() {
            return ptr::null();
        }
        let schema = (*store.cast::<super::abi::CSiftF2StoreView>()).schema;
        let mut filter = CSiftF2GranOffer::default();
        filter.rel = base.cast();
        filter.schema = schema;
        filter.preds = preds;
        filter.npreds = npreds;
        filter.snap = snap;
        if npreds > 0 {
            filter.psets = sift_f2_pred_sets_new(sift_host_current_mcxt(), npreds).cast();
        }
        let (mut total, mut n) = (0, 0);
        let units = live_parts_inner(LivePartsInnerArgs {
            stored: &mut par.stored,
            heap,
            base: base.cast(),
            store,
            plan: &mut plan,
            filter: &filter,
            total: &mut total,
            count: &mut n,
            coverage: &mut (*par.stats).coverage,
            err,
        });
        return_on_error!(err, ptr::null());
        if n > 1 {
            let sl = opt_slice_mut(units, n as usize);
            sift_host::sort::sort_by_key(&mut sl[..], |u| (*u.desc).part_gen);
        }
        let skipped = pg_alloc_cur((n.max(1) as usize) * size_of::<u64>(), false).cast::<u64>();
        let global_done = router.is_null()
            && par.stored.granularity == SIFT_PREAGG_GLOBAL as u32
            && fold_global(FoldGlobalArgs {
                pa,
                parts: units,
                n,
                total,
                filter: &filter,
                skip: skipped,
                nskip: &mut *(nskip),
                err,
            });
        return_on_error!(err, ptr::null());
        if !global_done {
            *nskip = 0;
            for i in 0..(n.max(0) as usize) {
                let mut unit = *units.add(i);
                let part_gen = (*unit.desc).part_gen;
                if !router.is_null() && !sift_scope_router_wants_part(router.cast(), part_gen) {
                    continue;
                }
                if !par.stored.cursor.is_null() {
                    unit.record = live_record_inner(
                        &mut par.stored,
                        unit.desc,
                        0,
                        &mut (*par.stats).coverage,
                        err,
                    );
                    return_on_error!(err, ptr::null());
                    if unit.record.is_null() {
                        continue;
                    }
                }
                filter.desc = unit.desc.cast();
                let ng = u64::from((*unit.desc).ngranules);
                if fold_derived(FoldDerivedArgs {
                    pa,
                    record: unit.record,
                    offer: &filter,
                    g: 0,
                    parts: &unit,
                    count: 1,
                    ng,
                    err,
                }) {
                    let k = *nskip as usize;
                    *skipped.add(k) = part_gen;
                    *nskip += 1;
                    (*par.stats).grans_preagg += ng;
                }
                return_on_error!(err, ptr::null());
            }
        }
        if *nskip == 0 {
            return ptr::null();
        }
        *skip = skipped;
        plan
    }
}
pub unsafe extern "C" fn sift_agg_preagg_cover(
    pa: *mut CSiftAggPreagg,
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    router: *const SiftScopeRouter,
    preds: *const SiftColPred,
    npreds: c_int,
    skip: *mut *const u64,
    nskip: *mut c_int,
) -> *const CSiftPlanSnapshot {
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null(), |eb| {
            preagg_cover_inner(PreaggCoverInnerArgs {
                pa,
                heap,
                base: base.cast(),
                snap,
                router: router.cast(),
                preds,
                npreds,
                skip,
                nskip,
                err: eb,
            })
        })
    }
}
pub unsafe extern "C" fn sift_agg_preagg_index_cover(
    pa: *mut CSiftAggPreagg,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    router: *const SiftScopeRouter,
    keys: *const ScanKeyData,
    nkeys: c_int,
    skip: *mut *const u64,
    nskip: *mut c_int,
) -> *const CSiftPlanSnapshot {
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null(), |err| {
            if pa.is_null()
                || (*pa).stored.index.is_null()
                || (*pa).stored.granularity == SIFT_PREAGG_GRANULE
            {
                return ptr::null();
            }
            let mut quals = CSiftStoreQuals::default();
            quals.possible = true;
            if nkeys > 0 && !(*(*pa).spec).derived_quals_implied {
                quals = scan_preds_inner(index, keys.cast(), nkeys, err);
                return_on_error!(err, ptr::null());
            }
            if !quals.possible || quals.recheck {
                return ptr::null();
            }
            preagg_cover_inner(PreaggCoverInnerArgs {
                pa,
                heap,
                base: index.cast(),
                snap,
                router: router.cast(),
                preds: quals.preds,
                npreds: quals.npreds,
                skip,
                nskip,
                err,
            })
        })
    }
}
