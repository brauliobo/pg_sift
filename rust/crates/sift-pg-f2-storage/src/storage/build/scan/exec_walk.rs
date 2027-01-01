use crate::f2::consts::INVALID_BLK;
use crate::f2::manifest::col_delta_idx::CColView;
use crate::f2::manifest::core::sift_manifest_overlaps;
use crate::f2::storage::abi::ColSchemaRef;
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::exec_gran::{part_open_slot_impl, scan_span_impl};
use crate::f2::storage::build::scan::op_dispatch::{CollectGuard, ScopedSpans, item_ptr_to_u64, scan_meta_load};
use crate::f2::storage::build::scan::sparse_part::sparse_part_scan_impl;
use crate::f2::storage::build::scan::sparse_run::slab_wanted_impl;
use crate::f2::storage::build::scan::types::{
    CF2Unit, COL_CMP_KEY_EXISTS, CPartCx, CScanBatchView, CScanPgInfo, ExactCxGuard, FLG_COMPILED, FLG_FRONTIER_READY,
    FLG_HAS_GRAN_SINK, FLG_HAS_PART_DICT_SINK, FLG_HAS_PART_SINK, FLG_HAS_PINWIN, FLG_HAS_SINK, FLG_HAS_ZONE_SINK,
    FLG_POSSIBLE, FLG_SURVEY, FLG_TIDS_UNNEEDED, FLG_WHOLE_PARTS, GSTAT_L0_SLABS, GSTAT_PRUNED_DICT,
    STAT_PARTITIONS_TIME_SKIPPED, STAT_PARTS_READ, STAT_PARTS_TIME_SKIPPED, V_MAYBE, V_NO, ensure_part_cx_guard,
    rel_key_sig, scan_pg_set, sift_scan_pg_gran_stat, sift_scan_pg_pdel_has, sift_scan_pg_stat,
};
use crate::f2::storage::build::scan::{
    cur_mcxt, scan_emit_impl, sift_f2_first_reaching, sift_f2_part_wanted, sift_f2_select_entry,
};
use crate::f2::storage::col_delta::{CPlanSnapshotPrefix, check_interrupts, run_pg};
use crate::f2::storage::common::{pg_alloc_in, pg_mcxt_reset};
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::cube::scope::sift_scope_router_filter_spans;
use crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_release;
use crate::f2::storage::l0::ops::stage_exports::sift_r3_stage_dead;
use crate::f2::storage::part::prune::{
    CF2TimeWin, sift_f2_entry_meets_time, sift_f2_l0_bounds_wanted, sift_f2_part_meets_time,
};
use crate::f2::storage::root::entry::sift_f2_staged_index;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr::{self, from_ref};
use sift_abi::{HostF2Scan, HostPendingIndex, HostRel, HostSnap};
use sift_f2_l0::scan_algo::{build_keyp_from_rowbuf, filter_slab_live_rows};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};

#[allow(clippy::too_many_arguments)]
fn sink_leaves_patched(
    rel: &HostRel,
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    e: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    part: &CSiftPart,
    ver: u64,
    snap: Option<&HostSnap>,
) -> Result<bool, SiftError> {
    let info = CScanPgInfo::load(s);
    let Some(snap) = snap else {
        return Ok(true);
    };
    if info.nsink_leaves <= 0 || info.sink_leaves.is_null() {
        return Ok(true);
    }
    let schema_ref = ColSchemaRef::from_ref(schema);
    let mut want_bloom = 0u64;
    for &leaf in unsafe { crate::guard::opt_slice(info.sink_leaves, info.nsink_leaves.max(0) as usize) } {
        let Some(col) = usize::try_from(leaf).ok().and_then(|leaf| schema_ref.col(leaf)) else {
            return Ok(true);
        };
        want_bloom |= schema_ref.attr_delta_bits(col.attno);
    }
    if want_bloom == 0 {
        return Ok(false);
    }
    if let Some(tv) = tv.filter(|t| t.has_col_delta) {
        let mut d = sift_pg_table::cd::api_io::CSiftColDeltaDiskReader {
            rel: rel.as_ptr(),
            part_id: e.part_id as u32,
            snap_manifest_ver: ver,
            head_mask: ptr::null_mut(),
        };
        let head_mask = unsafe { sift_pg_table::cd::io::sift_rs_col_delta_head_mask(&mut d, &*from_ref(tv).cast())? };
        if (head_mask & ((want_bloom | (want_bloom >> 32)) as u32)) == 0 {
            return Ok(false);
        }
    }
    let map = unsafe {
        crate::f2::storage::col_delta::srv_scan::scan_begin_part_impl(
            s,
            None,
            rel,
            schema,
            e,
            tv,
            ver,
            part,
            Some(snap),
        )?
    };
    Ok(!map.is_null() && (unsafe { (*map).dirty_attnum_bloom } & want_bloom) != 0)
}

#[allow(clippy::too_many_arguments)]
unsafe fn scan_pinned(
    rel: &HostRel,
    s: &HostF2Scan,
    f: &CSiftF2Rel,
    schema: &CSiftColSchema,
    e: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    ver: u64,
    pin: &mut CSiftF2PartPin,
    px: Option<&HostPendingIndex>,
    snap: Option<&HostSnap>,
) -> Result<(), SiftError> {
    unsafe {
        let has_cd = tv.is_some_and(|t| t.has_col_delta);
        let info_d = CScanPgInfo::load(s);
        let part = &*pin.part_ptr();
        let dict_cd = has_cd
            && (!info_d.flag(FLG_HAS_PART_DICT_SINK) || sink_leaves_patched(rel, s, schema, e, tv, part, ver, snap)?);
        if super::op_dispatch_ops::scan_part_dicts_answer(rel, s, e, dict_cd, pin, px)? {
            return Ok(());
        }
        let mut spans = ScopedSpans::new();
        let mut nspans = super::op_dispatch_ops::scan_granule_spans(rel, s, f, part, spans.raw_mut())?;
        let info = CScanPgInfo::load(s);
        if !info.router.is_null() {
            nspans = sift_scope_router_filter_spans(info.router.cast(), pin.desc.part_gen, spans.raw().items, nspans);
        }
        sift_scan_pg_stat(STAT_PARTS_READ, 1);
        let items = spans.items(nspans);
        let only_g = if has_cd && items.len() == 1 && items[0][1] == items[0][0] + 1 { items[0][0] } else { u32::MAX };
        if !items.is_empty() {
            let mut cx: CPartCx = sift_pg_base::zero::FromZeros::new_zeroed();
            if part_open_slot_impl(rel, s, None, schema, e, tv, ver, pin, snap, only_g, &mut cx)? {
                if items.len() > 1 && !info.router.is_null() && !info.flag(FLG_SURVEY) && !info.flag(FLG_HAS_GRAN_SINK)
                {
                    let directory = pin.granules();
                    pg_try(|| {
                        crate::host::sift_f2_prefetch_cols(
                            rel,
                            part,
                            directory,
                            &items[..items.len().min(32)],
                            None,
                            true,
                        )
                    })?;
                }
                if info.flag(FLG_FRONTIER_READY) && info.preloaded.is_null() {
                    super::op_dispatch_ops::scan_pinned_frontier(
                        rel,
                        s,
                        schema,
                        pin,
                        &cx.pp,
                        spans.raw(),
                        nspans,
                        px,
                        snap,
                    )?;
                } else {
                    for &sp in items {
                        scan_span_impl(rel, s, schema, pin, &cx.pp, sp[0], sp[1], px, snap)?;
                    }
                }
            } else {
                let total: u64 = items.iter().map(|sp| u64::from(sp[1] - sp[0])).sum();
                sift_scan_pg_gran_stat(s, GSTAT_PRUNED_DICT, total);
            }
        }
        scan_pg_set(s, 3, 0);
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_part(
    rel: &HostRel,
    s: &HostF2Scan,
    f: &CSiftF2Rel,
    schema: &CSiftColSchema,
    e: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    ver: u64,
    d: &CSiftPartDesc,
    px: Option<&HostPendingIndex>,
    snap: Option<&HostSnap>,
) -> Result<(), SiftError> {
    if sparse_part_scan_impl(rel, s, f, schema, e, tv, ver, d, px, snap)? {
        return Ok(());
    }
    let has_cd = tv.is_some_and(|t| t.has_col_delta);
    let mut pin = super::op_dispatch_ops::scan_pin_hold(rel, d, e.part_id as u32)?;
    let info = CScanPgInfo::load(s);
    let use_part_cx = !info.flag(FLG_HAS_PINWIN);
    let (_reset_guard, part_cx) = ensure_part_cx_guard(s, false)?;
    let _mcxt_guard = if use_part_cx && let Some(pcx) = part_cx {
        unsafe {
            pg_mcxt_reset(pcx.as_ptr());
            Some(sift_pg_base::pg::PgMcxtGuard::switch(pcx.as_ptr()))
        }
    } else {
        None
    };
    let part_ref = unsafe { &*pin.part_ptr() };
    let zone_cd =
        has_cd && (!info.flag(FLG_HAS_ZONE_SINK) || sink_leaves_patched(rel, s, schema, e, tv, part_ref, ver, snap)?);
    if !super::op_dispatch_ops::scan_zones_answer(rel, s, &mut pin, e, zone_cd, d, px)? {
        unsafe { scan_pinned(rel, s, f, schema, e, tv, ver, &mut pin, px, snap)? };
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_slab_impl(
    rel: &HostRel,
    s: &HostF2Scan,
    f: &CSiftF2Rel,
    schema: &CSiftColSchema,
    e: &CSiftPartitionEntry,
    l0_head: u32,
    px: Option<&HostPendingIndex>,
    snap: Option<&HostSnap>,
) -> Result<(), SiftError> {
    unsafe {
        let slab_cx = ExactCxGuard::new(McxtRef::from_raw(cur_mcxt()), c"sift f2 scan slab")?;
        let nc = schema.ncols();
        let views_ptr = pg_alloc_in(slab_cx.as_ptr(), nc.max(1) * size_of::<CColView>(), true)?.cast::<CColView>();
        let views = sift_pg_base::guard::opt_slice_mut(views_ptr, nc.max(1));
        let used = pg_alloc_in(slab_cx.as_ptr(), nc.max(1), true)?.cast::<bool>();
        let mut all_used = false;
        (crate::host::bindings().agg.sift_f2_scan_used_cols)(
            s.as_ptr(),
            &*from_ref(schema).cast(),
            used,
            &mut all_used,
        );
        let cols = (!all_used).then(|| crate::guard::opt_slice(used, nc));
        let rows = {
            let _mg = sift_pg_base::pg::PgMcxtGuard::switch(slab_cx.as_ptr());
            super::op_dispatch_ops::scan_slab_rows(rel, f, e, l0_head, snap, cols)?
        };
        for col in (0..rows.cols.len()).filter(|&col| cols.is_none_or(|cols| cols[col])) {
            views[col] = rows.view(col);
        }
        let rbn = rows.nrows.max(0) as usize;
        let tids = crate::guard::opt_slice(rows.tid, rbn);
        let bmask = super::op_dispatch_ops::scan_slab_bridge(s, tids)?;
        let info = CScanPgInfo::load(s);
        let decided = pg_alloc_in(slab_cx.as_ptr(), info.npreds.max(1) as usize, true)?.cast::<bool>();
        for p in sift_pg_base::guard::opt_slice(info.preds, info.npreds.max(0) as usize) {
            if p.op == COL_CMP_KEY_EXISTS {
                let cv = &mut views[p.col as usize];
                if cv.keyp.is_null() {
                    let kp = pg_alloc_in(slab_cx.as_ptr(), rbn.max(1), false)?;
                    let isnull = crate::guard::opt_slice(cv.isnull, rbn);
                    let tags = if cv.tag.is_null() { None } else { Some(crate::guard::opt_slice(cv.tag, rbn)) };
                    let dst = crate::guard::opt_slice_mut(kp.cast::<bool>(), rbn);
                    build_keyp_from_rowbuf(isnull, tags, dst);
                    cv.keyp = kp.cast();
                }
            }
        }
        let has_sink = info.flag(FLG_HAS_SINK);
        let nwords = rbn.div_ceil(64);
        let (live, maybe) = if has_sink {
            let l = pg_alloc_in(slab_cx.as_ptr(), 2 * (nwords + 1) * size_of::<u64>(), true)?.cast::<u64>();
            (l, l.add(nwords + 1))
        } else {
            (ptr::null_mut(), ptr::null_mut())
        };
        let bm_opt = (!bmask.is_null()).then(|| crate::guard::opt_slice(bmask, nwords));
        let mut live_rows = vec![0i32; rbn];
        let nlive = filter_slab_live_rows(
            tids,
            bm_opt,
            |tid| px.is_some_and(|p| sift_scan_pg_pdel_has(p, tid)),
            &mut live_rows,
        );
        for &r in &live_rows[..nlive] {
            let verdict = (crate::host::bindings().agg.sift_f2_row_verdict)(
                &*from_ref(schema).cast(),
                s.as_ptr(),
                views.as_ptr(),
                decided,
                r,
            )? as c_int;
            if has_sink {
                super::op_dispatch_ops::scan_sink_verdict(
                    s,
                    verdict,
                    crate::guard::opt_slice_mut(live, nwords + 1),
                    crate::guard::opt_slice_mut(maybe, nwords + 1),
                    r,
                )?;
            } else if verdict != V_NO as i32 {
                scan_emit_impl(s, schema, tids[r as usize], verdict, Some(views), r)?;
            }
        }
        if has_sink && rbn > 0 {
            sift_scan_pg_gran_stat(s, GSTAT_L0_SLABS, 1);
            let batch = CScanBatchView {
                views: views.as_mut_ptr(),
                tid: tids.as_ptr(),
                live,
                scores: info.bscores,
                maybe,
                part: ptr::null(),
                n: rbn as c_int,
                batch_flags: 0,
                ..CScanBatchView::default()
            };
            super::op_dispatch_ops::scan_call_sink(s, &batch)?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn scan_slab(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    f: *const CSiftF2Rel,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
    px: *const HostPendingIndex,
    snap: *mut HostSnap,
) {
    unsafe {
        let open = sift_pg_base::pg::held(rel);

        run_pg(Some(open), || scan_slab_impl(open, &*s, &*f, &*schema, &*e, l0_head, px.as_ref(), snap.as_ref()));
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn walk_units_impl(
    rel: &HostRel,
    s: &HostF2Scan,
    plan: &CPlanSnapshotPrefix,
    snap: Option<&HostSnap>,
    staged: &[u64],
    want_px: bool,
    fn_cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let info = CScanPgInfo::load(s);
        let mut plan_ptr: *const CPlanSnapshotPrefix = plan;
        let snap_ptr = snap.map_or(ptr::null_mut(), HostSnap::as_ptr);
        let (staged_ptr, nstaged) =
            (if staged.is_empty() { ptr::null() } else { staged.as_ptr() }, staged.len() as c_int);
        if want_px && info.flag(FLG_FRONTIER_READY) {
            return pg_try(move || {
                (crate::host::bindings().agg.sift_f2_walk_units_frontier)(
                    rel.as_ptr(),
                    s.as_ptr().cast(),
                    plan_ptr.cast(),
                    snap_ptr,
                    staged_ptr,
                    nstaged,
                    fn_cb,
                    arg,
                );
            });
        }
        let staged_px = if want_px { sift_f2_staged_index(staged) } else { ptr::null_mut() };
        let tails = if plan.has_tails() {
            plan.tails().as_ptr()
        } else {
            let (new_plan, new_tails) = super::op_dispatch_ops::scan_hydrate_tails(rel, s, plan)?;
            plan_ptr = new_plan;
            new_tails
        };
        let key_sig = rel_key_sig(rel);
        let first = sift_f2_first_reaching(plan_ptr, info.keys_lo);
        let nparts_total = (*plan_ptr).npartitions() as c_int;
        for i in first..nparts_total {
            check_interrupts()?;
            let iu = i as usize;
            let e = &(*plan_ptr).partitions()[i as usize];
            let tv = tails.add(i as usize);
            if !sift_manifest_overlaps(e.key_lo.as_ptr(), e.key_hi.as_ptr(), ptr::null(), info.keys_hi) {
                break;
            }
            let mut win = CF2TimeWin::default();
            if !sift_f2_select_entry(e, tv, info.keys_ptr.cast(), info.time_ptr.cast(), &mut win) {
                continue;
            }
            let in_window = sift_f2_entry_meets_time(from_ref(e).cast(), &win as *const CF2TimeWin);
            super::op_dispatch_ops::scan_maint_note_part(rel, e)?;
            let slab_ok = !info.flag(FLG_SURVEY)
                && sift_f2_l0_bounds_wanted(tv.cast(), info.keys_ptr.cast(), info.time_ptr.cast(), key_sig);
            if !in_window && !slab_ok {
                sift_scan_pg_stat(STAT_PARTITIONS_TIME_SKIPPED, 1);
                sift_scan_pg_stat(STAT_PARTS_TIME_SKIPPED, (*plan_ptr).partition_nparts(iu) as u64);
                continue;
            }
            let mut px: *mut HostPendingIndex = ptr::null_mut();
            let mut loaded = false;
            struct PxGuard(*mut HostPendingIndex, *const HostPendingIndex);
            impl Drop for PxGuard {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe { sift_pdel_idx_release(self.0.cast(), self.1.cast()) };
                    }
                }
            }
            let mut pxg = PxGuard(ptr::null_mut(), staged_px);
            let mut invoke_unit = |d: *const CSiftPartDesc| -> Result<(), SiftError> {
                if want_px && !loaded {
                    px = super::op_dispatch_ops::scan_pending_index_head(
                        rel,
                        e.part_id,
                        (*tv).pd_head,
                        snap,
                        staged_px.as_ref(),
                    )?;
                    pxg.0 = px;
                    loaded = true;
                }
                let unit = CF2Unit { e, d, px, tv, manifest_ver: (*plan_ptr).manifest_version };
                let cb: unsafe extern "C" fn(*mut HostF2Scan, *mut HostRel, *const CF2Unit, *mut c_void) =
                    *(&raw const fn_cb).cast();
                pg_try(|| cb(s.as_ptr(), rel.as_ptr(), &raw const unit, arg))
            };
            let _ = (*plan_ptr).try_visit_parts(rel, iu, |d| {
                let dp: *const CSiftPartDesc = d;
                if !sift_f2_part_wanted(s.as_ptr(), tv, dp) {
                    return Ok(core::ops::ControlFlow::Continue(()));
                }
                if !in_window || !sift_f2_part_meets_time(dp.cast(), &win as *const CF2TimeWin) {
                    sift_scan_pg_stat(STAT_PARTS_TIME_SKIPPED, 1);
                    return Ok(core::ops::ControlFlow::Continue(()));
                }
                invoke_unit(dp)?;
                Ok(core::ops::ControlFlow::Continue::<()>(()))
            })?;
            if slab_ok && slab_wanted_impl(rel, s, e, tv.as_ref())? {
                invoke_unit(ptr::null())?;
            }
            drop(pxg);
        }
        Ok(())
    }
}
pub unsafe extern "C" fn walk_units(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    plan: *const CPlanSnapshotPrefix,
    snap: *mut HostSnap,
    staged: *const u64,
    nstaged: c_int,
    want_px: bool,
    fn_cb: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        let open = sift_pg_base::pg::held(rel);

        run_pg(Some(open), || {
            let st = crate::guard::opt_slice(staged, nstaged.max(0) as usize);
            walk_units_impl(open, &*s, &*plan, snap.as_ref(), st, want_px, fn_cb, arg)
        });
    }
}
#[repr(C)]
struct CollectCtx {
    f: *const CSiftF2Rel,
    schema: *const CSiftColSchema,
    snap: *mut HostSnap,
}
unsafe extern "C" fn collect_unit_cb(s: *mut HostF2Scan, rel: *mut HostRel, u: *const CF2Unit, arg: *mut c_void) {
    unsafe {
        let open = sift_pg_base::pg::held(rel);

        run_pg(Some(open), || {
            let (s_ref, rel_ref) = (&*s, open);
            let c = &*arg.cast::<CollectCtx>();
            let ur = &*u;
            let (f_ref, schema_ref, e_ref) = (&*c.f, &*c.schema, &*ur.e);
            if ur.d.is_null() {
                let l0_head = if ur.tv.is_null() { INVALID_BLK } else { (*ur.tv).l0_head };
                return scan_slab_impl(
                    rel_ref,
                    s_ref,
                    f_ref,
                    schema_ref,
                    e_ref,
                    l0_head,
                    ur.px.as_ref(),
                    c.snap.as_ref(),
                );
            }
            let d_ref = &*ur.d;
            let tv_opt = ur.tv.as_ref();
            let patched = tv_opt.is_some_and(|t| t.has_col_delta);
            scan_pg_set(s_ref, 2, ur.d as usize);
            scan_pg_set(s_ref, 1, 0);
            let info = CScanPgInfo::load(s_ref);
            let mut answered = false;
            if info.flag(FLG_HAS_PART_SINK) && info.npreds == 0 {
                let clean = info.flag(FLG_WHOLE_PARTS) && ur.px.is_null() && d_ref.dv_blk == INVALID_BLK && !patched;
                answered = super::op_dispatch_ops::scan_call_part_sink(s_ref, Some(d_ref), clean)?;
            }
            let info2 = CScanPgInfo::load(s_ref);
            scan_pg_set(s_ref, 1, usize::from(info2.flag(FLG_TIDS_UNNEEDED)));
            if !answered {
                scan_part(
                    rel_ref,
                    s_ref,
                    f_ref,
                    schema_ref,
                    e_ref,
                    tv_opt,
                    ur.manifest_ver,
                    d_ref,
                    ur.px.as_ref(),
                    c.snap.as_ref(),
                )?;
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_f2_scan_collect(scan: *mut sift_abi::HostIndexScan, s: *mut HostF2Scan) {
    unsafe {
        let (s_ref, scan_ref) = (&*s, &*scan);
        let meta = scan_meta_load(s_ref, scan_ref);
        let rel = meta.rel;
        run_pg(rel.as_ref(), || {
            let rel_ref = &*rel;
            let schema_ref = &*meta.schema;
            scan_pg_set(s_ref, 0, 1);
            let info = CScanPgInfo::load(s_ref);
            if !info.flag(FLG_POSSIBLE) {
                return Ok(());
            }
            let old_cx = cur_mcxt();
            scan_pg_set(s_ref, 4, old_cx as usize);
            let _cg = CollectGuard::enter(s_ref, !info.grans.is_null());
            let _mg = sift_pg_base::pg::PgMcxtGuard::switch(info.cx);
            if info.pinned_plan.is_null() && !meta.b0 {
                if let Some(found) = super::op_dispatch_ops::scan_unique_lookup(s_ref, scan_ref)? {
                    scan_pg_set(s_ref, 5, found.plan.as_ptr() as usize);
                    for hit in &found.hits {
                        scan_emit_impl(s_ref, schema_ref, item_ptr_to_u64(&hit.tid), V_MAYBE as i32, None, 0)?;
                    }
                }
            }
            let (mut nstaged, mut staged) = (0i32, ptr::null_mut());
            sift_r3_stage_dead(sift_pg_base::pg::held(rel), meta.snap, &mut nstaged, &mut staged)?;
            if !info.flag(FLG_COMPILED) {
                super::filters::compile(s_ref, schema_ref)?;
            }
            let info2 = CScanPgInfo::load(s_ref);
            let plan = if !info2.pinned_plan.is_null() {
                info2.pinned_plan
            } else {
                super::op_dispatch_ops::scan_plan_hydrated_get_matching(rel_ref, s_ref)?
            };
            if info2.pinned_plan.is_null() {
                scan_pg_set(s_ref, 9, (*plan).manifest_version as usize);
            }
            let mut ctx = CollectCtx { f: meta.f.cast(), schema: meta.schema, snap: meta.snap };
            let staged_sl = crate::guard::opt_slice(staged, nstaged.max(0) as usize);
            walk_units_impl(
                rel_ref,
                s_ref,
                &*plan,
                meta.snap.as_ref(),
                staged_sl,
                true,
                (collect_unit_cb as *const u8).cast(),
                (&raw mut ctx).cast(),
            )?;
            super::filters::finish(s_ref)
        });
    }
}
