use crate::scan::fill::CAggScan;
use crate::scan::fill::ScanSchema;
use crate::scan::fill::pg_scan::{
    mcxt_cur, sift_pg_scan_prefetch_open, sift_pg_scan_rel_meta, sift_r3_host_check_interrupts,
};
use crate::scan::fill::scan::setup::{scan_end_impl, scan_setup_impl};
use crate::scan::fill::scan::{
    attach_preagg_gran_sink, configure_scan_impl, par_part_ok_cb, part_whole, pin_begin_impl,
};
use crate::scan::layout::scan_state;
use crate::scan::zones::agg_zones::zone_tests_impl;
use crate::source::datum_sink::{sift_f2_agg_can_part_dict, sift_f2_agg_scan_leaves};
use crate::source::table_arms::{sift_f2_agg_has_key, sift_f2_agg_unit_weights, sift_r3_rs_agg_scan_set_rows_bound};
use crate::stats::colstat::{colstat_begin_impl, colstat_end_impl, spec_minmax_only_impl};
use crate::stats::vis::{VisMap, ask_index_ver, sift_agg_vis_trusted};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap};
use sift_f2_agg::scan::plan::{SC_CUBES, SC_PAR, SC_PIN, SC_PREAGG, SC_STAT, agg_scan_shortcuts};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::vet::sift_agg_vet_fence;
use sift_pg_agg_plan::plan::group::driver::sift_agg_spec_count_only;
use sift_pg_base::abi::agg_types::CSiftScanRowMask;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_storage::storage::cube::scope::SiftScopeRouter;
use sift_pg_f2_storage::storage::leaf;
crate::scan::pg_safe_fns! {
    agg_preagg_star_ok_flag(spec: &CSiftAggSpec) -> Result<bool, SiftError> => {
    let mut matched = false;
    {
        pg_try(|eb| {
            leaf::preaggregate::agg_preagg_star_ok(crate::common::host_arg(ptr::from_ref(spec)), &mut matched, eb)
        })?;
    }
    Ok(matched)
    };
}
fn scan_pass<'a>(
    sr: &mut CAggScan<'a>,
    heap: &'a HostRel,
    index: &'a HostRel,
    keys: &[sift_pg_sys::pg::ScanKeyData],
    snap: Option<&'a HostSnap>,
    skip: &[u64],
    bridge: Option<&sift_abi::handles::SiftTidBridge>,
    plan: Option<&sift_pg_table::types::CPlanSnapshot>,
    preopened: Option<&sift_abi::HostIndexScan>,
) -> Result<(), SiftError> {
    let snapshot = snap.map_or(core::ptr::null_mut(), sift_abi::HostSnap::as_ptr);
    unsafe {
        let nkeys = keys.len() as i32;
        let keys = if keys.is_empty() { ptr::null_mut() } else { keys.as_ptr().cast_mut().cast() };
        let (mut skip, mut nskip) = (if skip.is_empty() { ptr::null() } else { skip.as_ptr() }, skip.len() as i32);
        let scan = if let Some(scan) = preopened {
            scan.as_ptr()
        } else {
            let mut ib = leaf::custom_scan::IndexBeginscan::new(nkeys, heap.as_ptr(), index.as_ptr(), snapshot);
            pg_try(|eb| ib.call(eb))?;
            ib.arg0.cast()
        };
        if scan.is_null() {
            return Err(SiftError::invariant("failed to open aggregate index scan"));
        }
        let zones = zone_tests_impl(sr.spec, index, sr.star, Some(sr.stats.as_mut()))?;
        let scan_leaves = sift_f2_agg_scan_leaves(sr, McxtRef::from_raw(ptr::null_mut()))?;
        let (leaves, nleaves) = (scan_leaves.as_ptr().cast_mut(), scan_leaves.count());
        let window = if sr.par.is_none()
            && sr.pin.is_none()
            && sr.group.is_some()
            && sr.rows.is_none()
            && sr.pipe.is_none()
            && sr.emit.is_none()
            && sr.gate.is_none()
            && bridge.is_none()
        {
            let mut w: *mut c_void = crate::common::host_arg(sr.schema.defs().as_ptr());
            pg_try(|eb| {
                leaf::preaggregate::pin_win_json(
                    &mut w,
                    index.as_ptr().cast(),
                    snapshot.cast(),
                    (par_part_ok_cb as *mut u8).cast(),
                    ptr::from_mut(sr).cast(),
                    leaves.cast(),
                    nleaves,
                    eb,
                )
            })?;
            w
        } else {
            ptr::null_mut()
        };
        pg_try(|eb| leaf::preaggregate::index_rescan(scan.cast(), keys, nkeys, eb))?;
        let spec = &*sr.spec;
        if let Some(plan) = plan {
            scan_state(&*scan).pinned_plan.set(ptr::from_ref(plan).cast());
        } else if let Some(left) = spec.cpu_rows.cast::<CSiftScanRowMask>().as_ref() {
            scan_state(&*scan).pinned_plan.set(left.plan.cast());
        } else if spec.derived_preagg != 0
            && bridge.is_none()
            && (sr.star.is_none() || agg_preagg_star_ok_flag(&*sr.spec)?)
            && sr.scope_member_col.is_none()
            && !spec.tid_range
        {
            let mut cover = sr.preagg.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast();
            pg_try(|eb| {
                leaf::preaggregate::agg_preagg_index_cover(
                    &mut cover,
                    heap.as_ptr().cast(),
                    index.as_ptr().cast(),
                    snapshot.cast(),
                    sr.router.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                    keys,
                    ptr::addr_of_mut!(skip).cast(),
                    ptr::addr_of_mut!(nskip).cast(),
                    nkeys,
                    eb,
                )
            })?;
            scan_state(&*scan).pinned_plan.set(cover.cast());
        }
        let state = scan_state(&*scan);
        state.skip_gens.set(skip);
        state.nskip_gens.set(nskip);
        state.row_mask.set(spec.cpu_rows);
        state.bridge.set(bridge.map_or(ptr::null(), |b| b.as_ptr().cast()));
        state.bridge_seen.set(ptr::null_mut());
        state.bridge_skipped.set(ptr::null_mut());
        if spec.tid_range {
            state.tid_range.set(true);
            state.tid_lo.set(spec.tid_lo);
            state.tid_hi.set(spec.tid_hi);
        }
        sift_r3_rs_agg_scan_set_rows_bound(ptr::from_mut(sr).cast(), &*scan)?;
        attach_preagg_gran_sink(sr, &*scan)?;
        let eff_win = if sr.par.is_some() {
            let mut w = sr.par.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast();
            pg_try(|eb| leaf::preaggregate::agg_par_window(&mut w, eb))?;
            w
        } else if sr.pin.is_some() {
            let mut w = sr.pin.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast();
            pg_try(|eb| leaf::preaggregate::agg_pinrun_window(&mut w, eb))?;
            w
        } else {
            window
        };
        scan_state(&*scan).pinwin.set(eff_win);
        configure_scan_impl(sr, &*scan, index, zones, None, None)?;
        pg_try(|eb| {
            leaf::preaggregate::f2_scan_sink(scan.cast(), ptr::from_mut(sr).cast(), leaves.cast(), nleaves, eb)
        })?;
        if !window.is_null() {
            let st = &mut *sr.stats.as_ptr();
            sift_pg_base::pg::pg_try_call(|| {
                use sift_pg_f2_storage::storage::root::scan::pin_slot;
                pin_slot::sift_pin_win_drain(
                    &*window.cast(),
                    &mut st.window_granules,
                    &mut st.window_parts,
                    &mut st.window_batches,
                );
                pin_slot::sift_pin_win_end(&mut *window.cast());
            })?;
        }
        sr.flush_grans();
        if sr.par.is_some() {
            let par = sr.par.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast();
            sr.par = None;
            pg_try(|eb| leaf::preaggregate::agg_par_end(par, eb))?;
        }
        if sr.pin.is_some() {
            let pin = sr.pin.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast();
            sr.pin = None;
            pg_try(|eb| leaf::preaggregate::agg_pinrun_end(pin, eb))?;
        }
        pg_try(|eb| leaf::custom_scan::index_endscan(scan.cast(), eb))
    }
}
pub(crate) fn scan_run<'a>(
    sr: &mut CAggScan<'a>,
    heap: &'a HostRel,
    index: &'a HostRel,
    keys: &[sift_pg_sys::pg::ScanKeyData],
    snap: Option<&'a HostSnap>,
    skip: &[u64],
    star: Option<&'a sift_abi::handles::SiftAggStarRun>,
    chunks: Option<sift_pg_agg_exec::store_scan::ScanCallback<'_, ptr::NonNull<c_void>>>,
) -> Result<(), SiftError> {
    let snapshot = snap.map_or(core::ptr::null_mut(), sift_abi::HostSnap::as_ptr);
    unsafe {
        if let Some(sw) = sr.spec.scope_weights.as_ref()
            && sift_f2_agg_unit_weights(sw)
            && sift_f2_agg_has_key(keys, sw.col.attno as i16)
        {
            sr.drop_scope_weights()?;
        }
        let spec = &*sr.spec;
        sr.count_only = spec.scope_weights.is_null()
            && sr.rows.is_none()
            && spec.ext.is_null()
            && spec.vqual.is_null()
            && sift_agg_spec_count_only(sr.spec);
        sr.host = Some(index);
        let meta = sift_pg_scan_rel_meta(index.as_ptr(), false)?;
        scan_setup_impl(sr, ScanSchema::from_meta(&meta), star)?;
        let star = star.map_or(ptr::null_mut(), |s| s.as_ptr().cast());
        let nkeys = keys.len() as i32;
        sr.minmax_only =
            sr.scope_member_col.is_none() && sr.rows.is_none() && sr.pipe.is_none() && spec_minmax_only_impl(spec);
        let star_ok = !spec.ext.is_null() && agg_preagg_star_ok_flag(spec)?;
        sr.shortcuts = agg_scan_shortcuts(
            sr.emit.is_some(),
            sr.gate.is_some(),
            sr.scope_member_col.is_some(),
            sr.pipe.is_some(),
            sr.rows.is_some(),
            sr.group.is_some(),
            sr.bq.is_some(),
            !spec.ext.is_null(),
            star_ok,
            part_whole(sr),
            spec.tid_range,
            !spec.cpu_rows.is_null(),
            nkeys,
            chunks.is_some(),
            sift_f2_agg_can_part_dict(sr),
        );
        let reads = if sr.pipe.is_none() {
            true
        } else {
            let mut none = false;
            pg_try(|eb| leaf::preaggregate::agg_star_joins_none(star, &mut none, eb))?;
            !none
        };
        let mut prefetched_plan = ptr::null();
        let mut preopened = ptr::null_mut();
        pg_try(|eb| {
            leaf::custom_scan::agg_vet_begin(
                ptr::addr_of_mut!(sr.vet).cast(),
                heap.as_ptr(),
                snapshot,
                sr.stats.as_ptr().cast(),
                eb,
            )
        })?;
        sr.rows_rel = Some(heap);
        sr.rows_snap = snap;
        let cur_cx = mcxt_cur();
        sr.vis = VisMap::new(cur_cx.cast::<sift_abi::HostMemCtx>().as_ref());
        if reads && chunks.is_none() && nkeys == 0 && spec.derived_preagg == 0 {
            let (pp, po) = sift_pg_scan_prefetch_open(sr, heap.as_ptr(), index.as_ptr(), snapshot, nkeys)?;
            prefetched_plan = pp;
            preopened = po;
        } else {
            let ver = ask_index_ver(&mut sr.vet, index)?;
            sr.vis.fence(index, snap, ver);
        }
        sift_agg_vet_fence(
            &mut sr.vet,
            Some(sift_agg_vis_trusted),
            sift_pg_base::pg::borrow::PgRef::from_raw(&raw mut sr.vis),
        );
        let router = sr.router.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast::<SiftScopeRouter>().as_ref();
        set_router_visibility(sr, router);
        if (sr.shortcuts & SC_STAT) != 0 {
            let first = sift_pg_base::guard::opt_slice(meta.first, meta.natts + 1);
            sr.stat = colstat_begin_impl(
                spec,
                sr.group.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                index,
                first,
                &*cur_cx.cast(),
            )?
            .as_mut();
        }
        if (sr.shortcuts & SC_PREAGG) != 0 {
            let mut preagg: *mut c_void = crate::common::host_arg(sr.spec);
            pg_try(|eb| {
                leaf::preaggregate::agg_preagg_begin(
                    &mut preagg,
                    sr.group.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                    crate::common::host_arg(meta.first),
                    ptr::addr_of_mut!(sr.vet).cast(),
                    ptr::addr_of_mut!(sr.vis).cast(),
                    sr.stats.as_ptr().cast(),
                    star,
                    eb,
                )
            })?;
            sr.preagg = preagg.cast::<sift_abi::handles::SiftAggPreagg>().as_ref();
        }
        pg_try(|eb| {
            crate::leaf::pg_req::scan::sift_pg_f2scan_agg_preagg_attach(
                sr.preagg.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                heap,
                index,
                eb,
            )
        })?;
        if chunks.is_none() {
            if (sr.shortcuts & SC_PAR) != 0 && spec.derived_preagg == 0 {
                let mut par: *mut c_void = crate::common::host_arg(sr.spec);
                pg_try(|eb| {
                    leaf::preaggregate::agg_par_begin(
                        &mut par,
                        sr.group.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                        sr.rows.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                        sr.stats.as_ptr().cast(),
                        meta.first,
                        index.as_ptr(),
                        snapshot,
                        (par_part_ok_cb as *mut u8).cast(),
                        ptr::from_mut(sr).cast(),
                        eb,
                    )
                })?;
                sr.par = par.cast::<sift_abi::handles::SiftAggParScan>().as_ref();
            }
            if (sr.shortcuts & SC_PIN) != 0 && sr.par.is_none() {
                sr.pin = pin_begin_impl(sr, index, &meta, snap)?;
            }
            if reads {
                scan_pass(
                    sr,
                    heap,
                    index,
                    keys,
                    snap,
                    skip,
                    None,
                    prefetched_plan.cast::<sift_pg_table::types::CPlanSnapshot>().as_ref(),
                    preopened.cast::<sift_abi::HostIndexScan>().as_ref(),
                )?;
            } else if !preopened.is_null() {
                pg_try(|eb| leaf::custom_scan::index_endscan(preopened.cast(), eb))?;
            }
        }
        if let Some(chunks) = chunks.filter(|_| reads) {
            let (next_chunk, chunk_arg) = chunks.parts();
            loop {
                let mut bridge: *const c_void = ptr::null();
                let mut ntids = 0u64;
                let mut got = false;
                pg_try(|eb| {
                    leaf::preaggregate::ntids(
                        next_chunk.as_ptr(),
                        chunk_arg,
                        ptr::addr_of_mut!(bridge).cast(),
                        &mut ntids,
                        &mut got,
                        eb,
                    )
                })?;
                if !got {
                    break;
                }
                pg_try(|eb| sift_r3_host_check_interrupts(eb))?;
                {
                    let st = &mut *sr.stats.as_ptr();
                    st.chunks += 1;
                    st.bridge_tids += ntids;
                }
                scan_pass(
                    sr,
                    heap,
                    index,
                    keys,
                    snap,
                    skip,
                    bridge.cast::<sift_abi::handles::SiftTidBridge>().as_ref(),
                    None,
                    None,
                )?;
            }
        }
        if sr.pipe.is_some() {
            pg_try(|eb| {
                crate::leaf::pg_req::scan::sift_pg_f2scan_agg_star_scan_end(
                    star.cast(),
                    sr.pipe.map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr).cast(),
                    eb,
                )
            })?;
        }
        if let Some(stat) = sr.stat.as_deref_mut() {
            colstat_end_impl(stat)?;
        }
        sr.vis.close()?;
        pg_try(|eb| crate::leaf::pg_req::scan::sift_pg_f2scan_agg_vet_end(ptr::addr_of_mut!(sr.vet).cast(), eb))?;
        pg_try(|eb| {
            leaf::preaggregate::agg_preagg_finish(
                crate::common::host_arg(sr.spec),
                sr.preagg.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                index.as_ptr().cast(),
                (&*sr.stats.as_ptr()).grans.saturating_sub(sr.grans0),
                c_int::from((sr.shortcuts & SC_CUBES) != 0),
                eb,
            )
        })?;
        scan_end_impl(sr)
    }
}
pub(crate) fn set_router_visibility(s: &mut CAggScan<'_>, router: Option<&SiftScopeRouter>) {
    if let Some(route) = router {
        let sparse = sift_f2_agg::scan::router_is_sparse(route.mask.kept as u32, route.mask.n);
        s.vis.set_sparse(sparse);
    }
}
