use super::abi::{
    CLivePart, CSiftAggPreagg, CSiftPlanSnapshot, CSiftPreaggMonthDaySplit, CSiftPreaggStored, CSiftStoreQuals,
    RELKIND_INDEX, RELKIND_RELATION, SIFT_DERIVED_GLOBAL_GEN, SIFT_DERIVED_GLOBAL_MEMBER, SIFT_PART_FLAG_DV_SETTLED,
    SIFT_PART_ID_ANY, SIFT_PREAGG_FB_GRANULE_NOT_STORED, SIFT_PREAGG_FB_NONE, SIFT_PREAGG_FB_OPEN_FAILED,
    SIFT_PREAGG_FB_PART_MULTI_GRANULE, SIFT_PREAGG_FB_PREDS_UNANSWERABLE, SIFT_PREAGG_FB_QUALS_UNUSABLE,
    SIFT_PREAGG_GLOBAL, SIFT_PREAGG_GRANULE, SIFT_PREAGG_UNIT_PER_GRANULE, SIFT_VIS_PART_SETTLED_DV,
};
use super::cost::scan_preds_inner;
use super::host::{
    pg_alloc_cur, pg_bms_free, pg_env, pg_list_free, pg_list_len, pg_snapshot_is_mvcc, plan_cache_get,
    pp_rel_index_list, pp_relid_relam, pp_stage_flush, pp_table_close, pp_table_open, rel_info, run_pg_res,
    sift_derived_record, sift_host_current_mcxt, sift_pg_pp_note_stat, store_open,
};
use super::preagg_granule_visible_inner;
use super::pred::compile_qual_inner;
use super::source::{
    copy_cstr_to_buf, derived_payload_slot, live_parts_inner, live_record_inner, preagg_offer_reads_partials,
    preagg_record_unit, stored_close_inner, stored_ensure_ledger_inner, stored_granule_why_inner, stored_open_inner,
    stored_part_inner, stored_residual_inner,
};
use super::stored_live::{fill_live_checks, fold_derived};
use crate::common::{closed, host_free_ptr};
use crate::common::{date_bounded_preds, set_date_bounds};
use crate::map::dpred::sift_r3_pg_preagg_stored_implied_preds;
use crate::preagg::elem_month::{
    CSiftF2GranOffer, sift_agg_preagg_cube_is_day_for_leaf, sift_agg_preagg_cube_is_month_for_leaf,
    sift_agg_preagg_find_date_span,
};
use crate::preagg::source_plan::sift_preagg_fallback_slug;
use crate::preagg::source_preds::PlanPredQuery;
use crate::preagg::time::CSiftPreaggQual;
use crate::source::pred::set::sift_f2_pred_sets_new;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::{SiftColSchema, SiftScopeRouter};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_agg::preagg::source_rank::{collect_global_member_skips, stored_try_precheck_reason};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftDeltaStats;
use sift_pg_agg_exec::compat::execution_kernels::group_cells::sift_agg_group_takes_cells;
use sift_pg_agg_plan_cold::plan::maint::inspect::sift_maint_rel_obs_note_preagg;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::mcxt::host_mcxt_reset;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::abi::SiftPartDesc;
use sift_pg_f2_storage::storage::cube::scope::sift_scope_router_wants_part;
use sift_pg_f2_storage::storage::l0::ops::stage_exports::sift_stage_has_pending;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValue};
use sift_pg_f2_storage::storage::part::base::format_exports::sift_r3_part_open_desc;
use sift_pg_f2_storage::storage::part::vis::{sift_rs_part_inserts_visible, sift_vis_part_class, sift_vis_snap_xmin};
use sift_pg_sys::pg::ScanKeyData;
#[inline]
pub(super) fn note_preagg_fallback(par: &CSiftAggPreagg, why: u32) {
    let Some(slug) = sift_preagg_fallback_slug(why) else { return };
    unsafe {
        if let Some(st) = par.stats.as_mut()
            && st.coverage.reason[0] == 0
        {
            copy_cstr_to_buf(&mut st.coverage.reason, slug.to_bytes());
        }
    }
}
pub extern "C" fn sift_agg_preagg_attach(pa: Option<&mut CSiftAggPreagg>, heap: &HostRel, base: &HostRel) {
    unsafe {
        run_pg_res((), || {
            let Some(par) = pa else {
                return Ok(());
            };
            let sr = &*par.spec;
            if sr.derived_preagg == 0 {
                return Ok(());
            }
            if stored_open_inner(
                &mut par.stored,
                heap,
                base,
                sr.derived_preagg,
                sr.fact_quals.cast::<sift_abi::PgList>().as_ref(),
                -1,
            )? {
                par.base = base.as_ptr().cast();
                if !sr.derived_quals_implied && !sr.vqual.is_null() {
                    let res = stored_residual_inner(&par.stored, &*par.spec)?;
                    let nq = pg_list_len(res.vqual.cast::<sift_abi::PgList>().as_ref());
                    par.stored_quals = ptr::null_mut();
                    par.stored_nquals = 0;
                    par.stored_nqual_leaves = 0;
                    par.stored_quals_unusable = false;
                    if nq > 0 {
                        let mut nleaves = 0;
                        let sq =
                            pg_alloc_cur((nq as usize) * size_of::<CSiftPreaggQual>(), true)?.cast::<CSiftPreaggQual>();
                        let mut ok = true;
                        for (i, vq) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(res.vqual.cast())
                            .take(nq as usize)
                            .enumerate()
                        {
                            match compile_qual_inner(
                                vq.cast::<sift_abi::PgNode>().as_ref(),
                                &mut sift_pg_base::guard::opt_slice_mut(sq, i + 1)[i],
                                &mut nleaves,
                            ) {
                                Ok(true) => {}
                                Ok(false) => {
                                    ok = false;
                                    break;
                                }
                                Err(e) => {
                                    host_free_ptr(sq);
                                    return Err(e);
                                }
                            }
                        }
                        if !ok {
                            host_free_ptr(sq);
                            par.stored_quals_unusable = true;
                            note_preagg_fallback(par, SIFT_PREAGG_FB_QUALS_UNUSABLE);
                        } else {
                            par.stored_quals = sq;
                            par.stored_nquals = nq;
                            par.stored_nqual_leaves = nleaves;
                        }
                    }
                }
            } else {
                note_preagg_fallback(par, SIFT_PREAGG_FB_OPEN_FAILED);
                sift_maint_rel_obs_note_preagg(pg_env().dbid, sr.derived_preagg, 0, 0, 1);
            }
            Ok(())
        });
    }
}
pub(crate) fn close_stored_inner(par: &mut CSiftAggPreagg) -> Result<(), SiftError> {
    unsafe {
        if let Some(index) = par.stored.index.as_ref()
            && let Some(st) = par.stats.as_ref()
        {
            let dbid = pg_env().dbid;
            if par.stored.scanned {
                if st.rows > 0 {
                    sift_maint_rel_obs_note_preagg(dbid, index.oid(), 0, st.rows, 0);
                }
            } else if st.rows > 0 || st.grans > 0 {
                sift_maint_rel_obs_note_preagg(dbid, index.oid(), 0, 0, 1);
            }
        }
        let r1 = stored_close_inner(par.stored_view_mut());
        let r2 = stored_close_inner(par.month_stored_view_mut());
        r1?;
        r2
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
fn tracked_part_visible(par: &mut CSiftAggPreagg, desc: &SiftPartDesc) -> Result<bool, SiftError> {
    unsafe {
        let Some(vet) = par.vet.as_ref().filter(|v| v.heard_xmin != 0) else {
            return Ok(false);
        };
        let vet_snap = vet.snap;
        host_mcxt_reset(par.gcx)?;
        let old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(par.gcx);
        let vis_res = (|| -> Result<bool, SiftError> {
            let part = sift_r3_part_open_desc(&*par.base.cast(), &*ptr::from_ref(desc).cast(), SIFT_PART_ID_ANY)?;
            sift_rs_part_inserts_visible(&*par.base.cast::<sift_abi::HostRel>(), &part, vet_snap.as_ref())
        })();
        drop(old_mcxt);
        vis_res
    }
}
pub extern "C" fn sift_agg_preagg_try_part(
    pa: Option<&mut CSiftAggPreagg>,
    part: Option<&SiftPartDesc>,
    schema: Option<&SiftColSchema>,
    visible: bool,
) -> bool {
    unsafe {
        run_pg_res(false, || {
            let (Some(par), Some(part)) = (pa, part) else {
                return Ok(false);
            };
            if par.stored_nquals != 0
                || par.stored_quals_unusable
                || par.stored.index.is_null()
                || par.stored.granularity == SIFT_PREAGG_GRANULE
                || !sift_agg_group_takes_cells(par.group.cast())
            {
                return Ok(false);
            }
            let Some(rec) = stored_part_inner(par.stored_view_mut(), part)?.copied() else { return Ok(false) };
            if !visible && !tracked_part_visible(par, part)? {
                return Ok(false);
            }
            let offer = GranuleOffer::new(CSiftF2GranOffer {
                rel: par.base.cast(),
                schema: schema.map_or(ptr::null(), ptr::from_ref).cast(),
                desc: ptr::from_ref(part).cast(),
                ..Default::default()
            });
            let ng = u64::from(part.ngranules);
            if !fold_derived(par, &rec, &offer, 0, &[], ng)? {
                return Ok(false);
            }
            (*par.stats).grans_preagg += ng;
            Ok(true)
        })
    }
}
fn stored_plan_preds_ok(par: &crate::views::ParView<'_>, offer: &GranuleOffer<'_>) -> Result<bool, SiftError> {
    unsafe {
        let Some(sr) = par.spec() else {
            return Ok(false);
        };
        if sr.derived_quals_implied || offer.preds().is_empty() || offer.rows_pass() {
            return Ok(true);
        }
        let stored = par.stored();
        if stored.plan_layout.ncubes <= 0 {
            return Ok(false);
        }
        let mut implied = ptr::null_mut();
        if rel_info(stored.index.as_ref(), false)?.has_pred {
            implied = sift_r3_pg_preagg_stored_implied_preds(
                ptr::from_ref(stored).cast(),
                offer.record().rel.cast(),
                offer.columns(),
                offer.preds(),
            )?;
        }
        let q = PlanPredQuery {
            offer: Some(offer),
            columns: &[],
            preds: offer.preds(),
            implied,
            psets: ptr::null_mut(),
            want_kind: None,
            reject_all_uncovered_without_zones: false,
        };
        let ok = stored.plan_layout.cube.iter().take(stored.plan_layout.ncubes as usize).any(|cd| q.answers(cd));
        pg_bms_free(implied);
        Ok(ok)
    }
}
fn row_open_month_partner(par: &mut CSiftAggPreagg, o: &GranuleOffer<'_>, date_leaf: c_int) -> Result<bool, SiftError> {
    unsafe {
        if par.month_stored_tried {
            return Ok(!par.month_stored.index.is_null());
        }
        par.month_stored_tried = true;
        let am = pg_env().preagg_am;
        if am == 0 || par.base.is_null() || par.stored.index.is_null() || o.record().rel.is_null() {
            return Ok(false);
        }
        let day_oid = par.stored.index.as_ref().map_or(0, RelFields::oid);
        let ri = rel_info(o.rel(), false)?;
        let heap = if ri.relkind == RELKIND_RELATION as u8 {
            o.record().rel
        } else if ri.relkind == RELKIND_INDEX as u8 && ri.is_index {
            pp_table_open(ri.indrelid, 0)?.cast()
        } else {
            return Ok(false);
        };
        if heap.is_null() {
            return Ok(false);
        }
        let body = (|| -> Result<bool, SiftError> {
            let indexes = pp_rel_index_list(&*heap, 0)?;
            let search = (|| -> Result<bool, SiftError> {
                for ixoid in sift_pg_base::pg::ast::list_iter_oid(indexes.cast()) {
                    if ixoid == day_oid || pp_relid_relam(ixoid)? != am {
                        continue;
                    }
                    let mut st: CSiftPreaggStored = sift_pg_base::zero::FromZeros::new_zeroed();
                    if !stored_open_inner(
                        &mut st,
                        &*heap,
                        &*par.base.cast(),
                        ixoid,
                        (*par.spec).fact_quals.cast::<sift_abi::PgList>().as_ref(),
                        -1,
                    )? {
                        continue;
                    }
                    if st.plan_layout.ncubes > 0
                        && sift_agg_preagg_cube_is_month_for_leaf(&st.plan_layout.cube[0], date_leaf)
                    {
                        par.month_stored = st;
                        return Ok(true);
                    }
                    stored_close_inner(super::views::StoredViewMut::new(&mut st))?;
                }
                Ok(false)
            })();
            pg_list_free(indexes.cast());
            search
        })();
        if heap == o.record().rel {
            return body;
        }
        closed(body, pp_table_close(&*heap, 0))
    }
}
fn row_try_combine_month_day(par: &mut CSiftAggPreagg, o: &GranuleOffer<'_>) -> Result<bool, SiftError> {
    unsafe {
        if o.preds().len() < 2 || o.schema().is_none() || par.stored.plan_layout.ncubes <= 0 {
            return Ok(false);
        }
        let (mut lo_idx, mut hi_idx, mut date_leaf) = (0, 0, -1);
        let mut split = CSiftPreaggMonthDaySplit::default();
        if !sift_agg_preagg_find_date_span(o.preds(), o.schema(), &mut lo_idx, &mut hi_idx, &mut date_leaf, &mut split)
            || !sift_agg_preagg_cube_is_day_for_leaf(&par.stored.plan_layout.cube[0], date_leaf)
        {
            return Ok(false);
        }
        if !row_open_month_partner(par, o, date_leaf)? {
            return Ok(false);
        }
        let (day_rec, _) = stored_granule_why_inner(par.stored_view_mut(), o)?;
        let Some(day_rec) = day_rec else { return Ok(false) };
        let Some(desc) = o.desc() else {
            return Ok(false);
        };
        let is_part = par.month_stored.granularity != SIFT_PREAGG_GRANULE;
        let month_rec = if is_part && par.month_part_gen == desc.part_gen {
            if !par.month_part_ok {
                return Ok(false);
            }
            None
        } else {
            let record = if is_part {
                stored_part_inner(par.month_stored_view_mut(), desc)?.copied()
            } else {
                stored_granule_why_inner(par.month_stored_view_mut(), o)?.0
            };
            let Some(record) = record else {
                if is_part {
                    par.month_part_gen = desc.part_gen;
                    par.month_part_ok = false;
                }
                return Ok(false);
            };
            Some(record)
        };
        let mut tmp_lo: SiftColValue = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut tmp_hi = tmp_lo;
        let values = [&raw mut tmp_lo, &raw mut tmp_hi];
        let preds = date_bounded_preds(o.preds(), [lo_idx, hi_idx], values);
        let decided = o.undecided([lo_idx, hi_idx]);
        let offer = o.with_rewritten(&preds, &decided);
        let mut ok = true;
        if let Some(month_rec) = &month_rec {
            let slot = if is_part { 0 } else { derived_payload_slot(month_rec, o.g()) };
            let grans = if is_part { u64::from(desc.ngranules) } else { 1 };
            let month_offer = if is_part { offer.for_whole_part() } else { offer };
            set_date_bounds(values, split.interior_lo, split.interior_hi);
            core::mem::swap(&mut par.stored, &mut par.month_stored);
            par.pb.bound = false;
            par.pb_alt.bound = false;
            let month_res = (|| -> Result<bool, SiftError> {
                let par_view = crate::views::ParView::from_ref(par);
                Ok(stored_plan_preds_ok(&par_view, &month_offer)?
                    && fold_derived(par, month_rec, &month_offer, slot, &[], grans)?)
            })();
            core::mem::swap(&mut par.stored, &mut par.month_stored);
            par.pb.bound = false;
            par.pb_alt.bound = false;
            ok = month_res?;
            if is_part {
                par.month_part_gen = desc.part_gen;
                par.month_part_ok = ok;
            }
        }
        for i in 0..(split.nboundary.max(0) as usize) {
            if !ok {
                break;
            }
            set_date_bounds(values, split.boundary[i].lo, split.boundary[i].hi);
            let slot = derived_payload_slot(&day_rec, o.g());
            ok = fold_derived(par, &day_rec, &offer, slot, &[], 1)?;
        }
        Ok(ok)
    }
}
fn stored_fallback_residual(par: &mut CSiftAggPreagg, why: u32) -> bool {
    unsafe {
        note_preagg_fallback(par, why);
        if let Some(st) = par.stats.as_mut() {
            st.coverage.residual += 1;
        }
    }
    false
}
pub(crate) fn try_stored_inner(par: &mut CSiftAggPreagg, o: &GranuleOffer<'_>) -> Result<bool, SiftError> {
    unsafe {
        let par_view = crate::views::ParView::from_ref(par);
        if par_view.stored().index.is_null() {
            if par_view.spec().is_some_and(|s| s.derived_preagg != 0)
                && let Some(st) = par.stats.as_mut()
            {
                st.coverage.residual += 1;
            }
            return Ok(false);
        }
        if !stored_plan_preds_ok(&par_view, &o)? {
            return Ok(stored_fallback_residual(par, SIFT_PREAGG_FB_PREDS_UNANSWERABLE));
        }
        let is_gran = par_view.stored().granularity == SIFT_PREAGG_GRANULE;
        let Some(desc) = o.desc() else {
            return Ok(false);
        };
        let dv_unsettled = !is_gran
            && desc.dv_blk != INVALID_BLOCK_NUMBER
            && ((u32::from(desc.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0
                || o.record().snap.is_null()
                || sift_vis_part_class(&*ptr::from_ref(desc).cast(), false, sift_vis_snap_xmin(o.record().snap))
                    > SIFT_VIS_PART_SETTLED_DV);
        let gran_vis = preagg_granule_visible_inner(par, o)?;
        let live_ins_vis = if !gran_vis && par_view.stored().live && par_view.has_heard_xmin() {
            sift_rs_part_inserts_visible(&*o.record().rel, &*o.record().part, o.snap())?
        } else {
            false
        };
        let pre_why = stored_try_precheck_reason(
            o.vis() == 2,
            is_gran,
            desc.dv_blk != INVALID_BLOCK_NUMBER,
            dv_unsettled,
            gran_vis,
            live_ins_vis,
        );
        if pre_why != SIFT_PREAGG_FB_NONE {
            return Ok(stored_fallback_residual(par, pre_why));
        }
        if row_try_combine_month_day(par, o)? {
            return Ok(true);
        }
        let (mut record, mut why) =
            if par.stored.live && is_gran && !pg_env().serializable && pg_snapshot_is_mvcc(o.snap()) {
                let cov = &mut (*par.stats).coverage;
                (live_record_inner(par.stored_view_mut(), desc, o.g(), cov)?.copied(), SIFT_PREAGG_FB_NONE)
            } else {
                stored_granule_why_inner(par.stored_view_mut(), o)?
            };
        if let Some(rr) = record.as_ref()
            && !is_gran
            && (*o.record().part).hdr().ngranules != 1
            && preagg_record_unit(&par.stored, Some(rr), o.desc()) != SIFT_PREAGG_UNIT_PER_GRANULE
            && !preagg_offer_reads_partials(&par.stored, rr, &o)
        {
            record = None;
            why = SIFT_PREAGG_FB_PART_MULTI_GRANULE;
        }
        let Some(rr) = record.as_ref() else {
            return Ok(stored_fallback_residual(
                par,
                if why == SIFT_PREAGG_FB_NONE { SIFT_PREAGG_FB_GRANULE_NOT_STORED } else { why },
            ));
        };
        let slot = derived_payload_slot(rr, o.g());
        if !fold_derived(par, rr, o, slot, &[], 1)? {
            if let Some(st) = par.stats.as_mut() {
                st.coverage.residual += 1;
            }
            return Ok(false);
        }
        Ok(true)
    }
}
fn fold_global(
    par: &mut CSiftAggPreagg,
    parts: &[CLivePart],
    total: c_int,
    filter: &GranuleOffer<'_>,
    skip_sl: &mut [u64],
    nskip: &mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        if !stored_ensure_ledger_inner(par.stored_view_mut())? {
            return Ok(false);
        }
        let global = sift_derived_record(&par.stored.ledger, SIFT_DERIVED_GLOBAL_GEN);
        sift_pg_pp_note_stat(104);
        let Some(gr) = global.as_ref().filter(|g| g.link.derived_gen != 0) else {
            return Ok(false);
        };
        let mut members: c_int = 0;
        for i in 0..par.stored.ledger.n {
            let item = par.stored.ledger.record(i as usize)?;
            if (item.link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0 {
                members += 1;
            }
        }
        if members <= 0 || members as usize > parts.len() {
            return Ok(false);
        }
        let chk = fill_live_checks(parts);
        let Some((ns, ng)) = collect_global_member_skips(&chk, members as usize, skip_sl) else {
            return Ok(false);
        };
        *nskip = ns as c_int;
        let mut offer = *filter.record();
        offer.desc = ptr::addr_of!(gr.part).cast();
        let offer = GranuleOffer::new(offer);
        if !fold_derived(par, gr, &offer, 0, parts, ng)? {
            return Ok(false);
        }
        let st = &mut *par.stats;
        st.grans_preagg += ng;
        st.global_rollups_used += 1;
        st.unmerged_delta_parts += (total - members) as u64;
        Ok(true)
    }
}
pub(crate) struct PartCoverage {
    pub plan: ptr::NonNull<CSiftPlanSnapshot>,
    pub skip: ptr::NonNull<u64>,
    pub count: c_int,
}
pub(crate) fn preagg_cover_inner(
    par: &mut CSiftAggPreagg,
    heap: &HostRel,
    base: &HostRel,
    snap: Option<&sift_abi::HostSnap>,
    router: Option<&SiftScopeRouter>,
    preds: &[SiftColPred],
) -> Result<Option<PartCoverage>, SiftError> {
    unsafe {
        if par.stored.index.is_null()
            || par.stored.granularity == SIFT_PREAGG_GRANULE
            || pg_env().serializable
            || !pg_snapshot_is_mvcc(snap)
            || !sift_agg_group_takes_cells(par.group.cast())
        {
            return Ok(None);
        }
        if !pg_env().in_recovery && sift_stage_has_pending(base.as_ptr().cast()) {
            pp_stage_flush(base)?;
        }
        let Some(store) = store_open(base)? else { return Ok(None) };
        let plan = plan_cache_get(base, Some(store), false, ptr::eq(heap, base))?;
        let schema = store.as_ref().schema.cast();
        let mut offer = CSiftF2GranOffer {
            rel: base.as_ptr().cast(),
            schema,
            preds: preds.as_ptr(),
            npreds: preds.len() as c_int,
            snap: snap.map_or(core::ptr::null_mut(), sift_abi::HostSnap::as_ptr),
            ..Default::default()
        };
        if !preds.is_empty() {
            offer.psets = sift_f2_pred_sets_new(sift_host_current_mcxt(), preds.len() as c_int);
        }
        let filter = GranuleOffer::new(offer);
        let cov = &mut (*par.stats).coverage;
        let Some((mut units, total, plan)) = live_parts_inner(
            par.stored_view_mut(),
            heap,
            base,
            super::views::StoreView::new(store.as_ref()),
            plan,
            &filter,
            cov,
        )?
        else {
            return Ok(None);
        };
        if units.is_empty() {
            return Ok(None);
        }
        sift_host::sort::sort_by_key(&mut units, |u| (*u.desc).part_gen);
        let skip = pg_alloc_cur(units.len() * size_of::<u64>(), true)?.cast::<u64>();
        let skipped = opt_slice_mut(skip, units.len());
        let mut count = 0;
        let global_done = router.is_none()
            && par.stored.granularity == SIFT_PREAGG_GLOBAL as u32
            && fold_global(par, &units, total, &filter, skipped, &mut count)?;
        if !global_done {
            count = 0;
            for mut unit in units {
                let Some(udesc) = unit.desc.as_ref() else {
                    continue;
                };
                let part_gen = udesc.part_gen;
                if router.is_some_and(|r| {
                    !sift_scope_router_wants_part(
                        ptr::from_ref(r).cast::<sift_pg_f2_storage::storage::cube::scope::SiftScopeRouter>().as_ref(),
                        part_gen,
                    )
                }) {
                    continue;
                }
                let snapshot;
                if !par.stored.cursor.is_null() {
                    let cov = &mut (*par.stats).coverage;
                    let Some(record) = live_record_inner(par.stored_view_mut(), udesc, 0, cov)? else {
                        continue;
                    };
                    snapshot = *record;
                    unit.record = ptr::from_ref(&snapshot);
                }
                offer.desc = unit.desc.cast();
                let ng = u64::from(udesc.ngranules);
                if fold_derived(par, &*unit.record, &GranuleOffer::new(offer), 0, core::slice::from_ref(&unit), ng)? {
                    skipped[count as usize] = part_gen;
                    count += 1;
                    (*par.stats).grans_preagg += ng;
                }
            }
        }
        Ok(ptr::NonNull::new(skip).filter(|_| count > 0).map(|skip| PartCoverage { plan, skip, count }))
    }
}
pub unsafe extern "C" fn sift_agg_preagg_index_cover(
    pa: Option<&mut CSiftAggPreagg>,
    heap: &HostRel,
    index: &HostRel,
    snap: Option<&sift_abi::HostSnap>,
    router: Option<&SiftScopeRouter>,
    keys: *const ScanKeyData,
    nkeys: c_int,
    skip: *mut *const u64,
    nskip: *mut c_int,
) -> *const CSiftPlanSnapshot {
    unsafe {
        run_pg_res(ptr::null(), || {
            let Some(par) = pa else {
                return Ok(ptr::null());
            };
            if *nskip != 0 || par.stored.index.is_null() || par.stored.granularity == SIFT_PREAGG_GRANULE {
                return Ok(ptr::null());
            }
            let mut quals = CSiftStoreQuals { possible: true, ..Default::default() };
            if nkeys > 0 && !(*par.spec).derived_quals_implied {
                quals = scan_preds_inner(index, sift_pg_base::guard::opt_slice(keys, nkeys as usize))?;
            }
            if !quals.possible || quals.recheck {
                return Ok(ptr::null());
            }
            let Some(coverage) = preagg_cover_inner(
                par,
                heap,
                index,
                snap,
                router,
                sift_pg_base::guard::opt_slice(quals.preds, quals.npreds.max(0) as usize),
            )?
            else {
                return Ok(ptr::null());
            };
            *skip = coverage.skip.as_ptr();
            *nskip = coverage.count;
            Ok(coverage.plan.as_ptr().cast_const())
        })
    }
}
