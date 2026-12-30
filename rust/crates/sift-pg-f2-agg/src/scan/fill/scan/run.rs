use crate::common::call_eb;
use crate::scan::fetch_part::{
    sift_f2_scan_set_bridge, sift_f2_scan_set_pin_win, sift_f2_scan_set_plan,
    sift_f2_scan_set_row_mask, sift_f2_scan_set_tid_range, sift_f2_scan_skip_parts,
};
use crate::scan::fill::CAggScan;
use crate::scan::fill::pg_scan::{
    CF2ScanRelMeta, mcxt_cur, sift_pg_scan_prefetch_open, sift_pg_scan_rel_meta,
    sift_r3_host_check_interrupts,
};
use crate::scan::fill::scan::setup::{scan_end_impl, scan_setup_impl};
use crate::scan::fill::scan::{
    attach_preagg_gran_sink, configure_scan_impl, par_part_ok_cb, part_whole, pin_begin_impl,
};
use crate::scan::zones::agg_zones::zone_tests_impl;
use crate::source::datum_sink::{
    sift_f2_agg_can_part_dict, sift_f2_agg_flush_grans, sift_f2_agg_scan_leaves,
};
use crate::source::table_arms::{
    sift_f2_agg_has_key, sift_f2_agg_unit_weights, sift_r3_rs_agg_scan_set_rows_bound,
};
use crate::stats::colstat::{
    colstat_begin_impl, colstat_end_impl, sift_agg_vis_ask_index_ver, sift_agg_vis_fence,
    sift_agg_vis_free, sift_agg_vis_init, sift_agg_vis_set_sparse, sift_agg_vis_trusted,
    spec_minmax_only_impl,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap};
use sift_f2_agg::scan::plan::{SC_CUBES, SC_PAR, SC_PIN, SC_PREAGG, SC_STAT, agg_scan_shortcuts};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::vet::sift_agg_vet_fence;
use sift_pg_agg_plan::plan::abi::scope::CSiftScopeWeights;
use sift_pg_agg_plan::plan::group::driver::sift_agg_spec_count_only;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::cube::scope::SiftScopeRouter;
use sift_pg_f2_storage::storage::leaf;
unsafe fn agg_preagg_star_ok_flag(spec: *const CSiftAggSpec) -> Result<bool, SiftError> {
    let mut matched = false;
    unsafe {
        pg_try(|eb| {
            leaf::preaggregate::agg_preagg_star_ok(spec.cast_mut().cast(), &mut matched, eb)
        })?;
    }
    Ok(matched)
}
unsafe fn scan_pass(
    s: *mut CAggScan,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut HostSnap,
    mut skip: *const u64,
    mut nskip: c_int,
    bridge: *const c_void,
    plan: *const sift_abi::handles::Plan,
    preopened: *mut sift_abi::HostIndexScan,
) -> Result<(), SiftError> {
    unsafe {
        let sr = &mut *s;
        let scan = if !preopened.is_null() {
            preopened
        } else {
            let mut ib = leaf::custom_scan::IndexBeginscan::new(nkeys, heap, index, snap);
            pg_try(|eb| ib.call(eb))?;
            ib.arg0.cast()
        };
        if scan.is_null() {
            return Ok(());
        }
        let mut nzones: c_int = 0;
        let zones = zone_tests_impl(sr.spec, index.cast(), sr.star, &mut nzones, sr.stats)?;
        let mut nleaves: c_int = 0;
        let leaves = sift_f2_agg_scan_leaves(s.cast(), &mut nleaves);
        let window = if sr.par.is_null()
            && sr.pin.is_null()
            && !sr.group.is_null()
            && sr.rows.is_null()
            && sr.pipe.is_null()
            && sr.emit.is_none()
            && sr.gate.is_null()
            && bridge.is_null()
        {
            let mut w: *mut c_void = sr.defs.cast_mut().cast();
            pg_try(|eb| {
                leaf::preaggregate::pin_win_json(
                    &mut w,
                    index.cast(),
                    snap.cast(),
                    (par_part_ok_cb as *mut u8).cast(),
                    s.cast(),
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
        if !plan.is_null() {
            sift_f2_scan_set_plan(scan.cast(), plan.cast());
        } else if spec.derived_preagg != 0
            && bridge.is_null()
            && (sr.star.is_null() || agg_preagg_star_ok_flag(sr.spec)?)
            && sr.scope_member.is_null()
            && spec.cpu_rows.is_null()
            && !spec.tid_range
        {
            let mut cover = sr.preagg;
            pg_try(|eb| {
                leaf::preaggregate::agg_preagg_index_cover(
                    &mut cover,
                    heap.cast(),
                    index.cast(),
                    snap.cast(),
                    sr.router.cast_mut(),
                    keys,
                    ptr::addr_of_mut!(skip).cast(),
                    ptr::addr_of_mut!(nskip).cast(),
                    nkeys,
                    eb,
                )
            })?;
            sift_f2_scan_set_plan(scan.cast(), cover.cast());
        }
        sift_f2_scan_skip_parts(scan.cast(), skip, nskip);
        sift_f2_scan_set_row_mask(scan.cast(), spec.cpu_rows);
        sift_f2_scan_set_bridge(scan.cast(), bridge, ptr::null_mut(), ptr::null_mut());
        if spec.tid_range {
            sift_f2_scan_set_tid_range(scan.cast(), spec.tid_lo, spec.tid_hi);
        }
        call_eb(|eb| sift_r3_rs_agg_scan_set_rows_bound(s.cast(), scan, &mut *eb))?;
        attach_preagg_gran_sink(s, scan)?;
        let eff_win = if !sr.par.is_null() {
            let mut w = sr.par;
            pg_try(|eb| leaf::preaggregate::agg_par_window(&mut w, eb))?;
            w
        } else if !sr.pin.is_null() {
            let mut w = sr.pin;
            pg_try(|eb| leaf::preaggregate::agg_pinrun_window(&mut w, eb))?;
            w
        } else {
            window
        };
        sift_f2_scan_set_pin_win(scan.cast(), eff_win);
        configure_scan_impl(s, scan, index, zones, nzones, ptr::null_mut(), ptr::null())?;
        pg_try(|eb| {
            leaf::preaggregate::f2_scan_sink(scan.cast(), s.cast(), leaves.cast(), nleaves, eb)
        })?;
        if !window.is_null() {
            pg_try(|eb| {
                leaf::preaggregate::pin_win_drain(
                    window,
                    ptr::addr_of_mut!((*sr.stats).window_granules),
                    ptr::addr_of_mut!((*sr.stats).window_parts),
                    ptr::addr_of_mut!((*sr.stats).window_batches),
                    eb,
                )
            })?;
        }
        sift_f2_agg_flush_grans(s.cast());
        if !sr.par.is_null() {
            let par = sr.par;
            sr.par = ptr::null_mut();
            pg_try(|eb| leaf::preaggregate::agg_par_end(par, eb))?;
        }
        if !sr.pin.is_null() {
            let pin = sr.pin;
            sr.pin = ptr::null_mut();
            pg_try(|eb| leaf::preaggregate::agg_pinrun_end(pin, eb))?;
        }
        pg_try(|eb| leaf::custom_scan::index_endscan(scan.cast(), eb))
    }
}
pub(crate) unsafe fn scan_run(
    s: *mut CAggScan,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut HostSnap,
    skip: *const u64,
    nskip: c_int,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let sr = &mut *s;
        let mut unit_spec: CSiftAggSpec;
        if !(*sr.spec).scope_weights.is_null() {
            let sw = (*sr.spec).scope_weights.cast::<CSiftScopeWeights>();
            if sift_f2_agg_unit_weights(sw.cast())
                && sift_f2_agg_has_key(keys.cast(), nkeys, (*sw).col.attno as i16)
            {
                unit_spec = *sr.spec;
                unit_spec.scope_weights = ptr::null();
                sr.spec = ptr::addr_of!(unit_spec);
            }
        }
        let spec = &*sr.spec;
        sr.count_only = spec.scope_weights.is_null()
            && sr.rows.is_null()
            && spec.ext.is_null()
            && spec.vqual.is_null()
            && sift_agg_spec_count_only(sr.spec);
        sr.host = index.cast();
        let mut meta = CF2ScanRelMeta::default();
        if !call_eb(|eb| sift_pg_scan_rel_meta(index, false, &mut meta, eb))? {
            return Ok(());
        }
        let defs = (*meta.schema).cols;
        scan_setup_impl(s, defs, meta.first, star)?;
        sr.minmax_only = sr.scope_member.is_null()
            && sr.rows.is_null()
            && sr.pipe.is_null()
            && spec_minmax_only_impl(sr.spec.cast());
        let star_ok = !spec.ext.is_null() && agg_preagg_star_ok_flag(sr.spec)?;
        sr.shortcuts = agg_scan_shortcuts(
            sr.emit.is_some(),
            !sr.gate.is_null(),
            !sr.scope_member.is_null(),
            !sr.pipe.is_null(),
            !sr.rows.is_null(),
            !sr.group.is_null(),
            !sr.bq.is_null(),
            !spec.ext.is_null(),
            star_ok,
            part_whole(sr),
            spec.tid_range,
            !spec.cpu_rows.is_null(),
            nkeys,
            !next_chunk.is_null(),
            sift_f2_agg_can_part_dict(s.cast()),
        );
        let reads = if sr.pipe.is_null() {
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
                heap,
                snap,
                sr.stats.cast(),
                eb,
            )
        })?;
        sr.rows_rel = heap.cast();
        sr.rows_snap = snap.cast();
        let cur_cx = mcxt_cur();
        sift_agg_vis_init(ptr::addr_of_mut!(sr.vis).cast(), cur_cx);
        if reads && next_chunk.is_null() && nkeys == 0 && spec.derived_preagg == 0 {
            call_eb(|eb| {
                sift_pg_scan_prefetch_open(
                    s,
                    heap,
                    index,
                    snap,
                    nkeys,
                    &mut prefetched_plan,
                    &mut preopened,
                    eb,
                )
            })?;
        } else {
            let ver = sift_agg_vis_ask_index_ver(ptr::addr_of_mut!(sr.vet).cast(), index);
            sift_agg_vis_fence(ptr::addr_of_mut!(sr.vis).cast(), index, snap, ver);
        }
        sift_agg_vet_fence(
            ptr::addr_of_mut!(sr.vet),
            Some(sift_agg_vis_trusted),
            ptr::addr_of_mut!(sr.vis).cast(),
        );
        set_router_visibility(s, sr.router.cast());
        if (sr.shortcuts & SC_STAT) != 0 {
            sr.stat =
                colstat_begin_impl(sr.spec.cast(), sr.group, index, meta.first, cur_cx.cast())
                    .cast();
        }
        if (sr.shortcuts & SC_PREAGG) != 0 {
            let mut preagg: *mut c_void = sr.spec.cast_mut().cast();
            pg_try(|eb| {
                leaf::preaggregate::agg_preagg_begin(
                    &mut preagg,
                    sr.group,
                    meta.first.cast_mut().cast(),
                    ptr::addr_of_mut!(sr.vet).cast(),
                    ptr::addr_of_mut!(sr.vis).cast(),
                    sr.stats.cast(),
                    star,
                    eb,
                )
            })?;
            sr.preagg = preagg;
        }
        pg_try(|eb| leaf::preaggregate::agg_preagg_attach(sr.preagg, heap, index, eb))?;
        if next_chunk.is_null() {
            if (sr.shortcuts & SC_PAR) != 0 && spec.derived_preagg == 0 {
                let mut par: *mut c_void = sr.spec.cast_mut().cast();
                pg_try(|eb| {
                    leaf::preaggregate::agg_par_begin(
                        &mut par,
                        sr.group.cast(),
                        sr.rows.cast(),
                        sr.stats.cast(),
                        meta.first,
                        index,
                        snap,
                        (par_part_ok_cb as *mut u8).cast(),
                        s.cast(),
                        eb,
                    )
                })?;
                sr.par = par;
            }
            if (sr.shortcuts & SC_PIN) != 0 && sr.par.is_null() {
                sr.pin = pin_begin_impl(s, index, meta.first, snap)?;
            }
            if reads {
                scan_pass(
                    s,
                    heap,
                    index,
                    keys,
                    nkeys,
                    snap,
                    skip,
                    nskip,
                    ptr::null(),
                    prefetched_plan.cast(),
                    preopened.cast(),
                )?;
            } else if !preopened.is_null() {
                pg_try(|eb| leaf::custom_scan::index_endscan(preopened.cast(), eb))?;
            }
        }
        while reads && !next_chunk.is_null() {
            let mut bridge: *const c_void = ptr::null();
            let mut ntids = 0u64;
            let mut got = false;
            pg_try(|eb| {
                leaf::preaggregate::ntids(
                    next_chunk.cast_mut(),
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
            (*sr.stats).chunks += 1;
            (*sr.stats).bridge_tids += ntids;
            scan_pass(
                s,
                heap,
                index,
                keys,
                nkeys,
                snap,
                skip,
                nskip,
                bridge,
                ptr::null(),
                ptr::null_mut(),
            )?;
        }
        if !sr.pipe.is_null() {
            pg_try(|eb| leaf::preaggregate::agg_star_scan_end(star, sr.pipe, eb))?;
        }
        if !sr.stat.is_null() {
            colstat_end_impl(sr.stat.cast());
        }
        sift_agg_vis_free(ptr::addr_of_mut!(sr.vis).cast());
        pg_try(|eb| leaf::preaggregate::agg_vet_end(ptr::addr_of_mut!(sr.vet).cast(), eb))?;
        pg_try(|eb| {
            leaf::preaggregate::agg_preagg_finish(
                sr.spec.cast_mut().cast(),
                sr.preagg,
                index.cast(),
                (*sr.stats).grans.saturating_sub(sr.grans0),
                c_int::from((sr.shortcuts & SC_CUBES) != 0),
                eb,
            )
        })?;
        scan_end_impl(s)
    }
}
pub(crate) unsafe fn set_router_visibility(s: *mut CAggScan, router: *const SiftScopeRouter) {
    if let Some(route) = unsafe { router.as_ref() } {
        let sparse = sift_f2_agg::scan::router_is_sparse(route.mask.kept as u32, route.mask.n);
        unsafe { sift_agg_vis_set_sparse(ptr::addr_of_mut!((*s).vis).cast(), sparse) };
    }
}
