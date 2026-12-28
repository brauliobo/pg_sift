use crate::common::err_failed;
use crate::scan::fetch_part::{
    sift_f2_scan_set_bridge, sift_f2_scan_set_pin_win, sift_f2_scan_set_plan,
    sift_f2_scan_set_row_mask, sift_f2_scan_set_tid_range, sift_f2_scan_skip_parts,
};
use crate::scan::fill::CAggScan;
use crate::scan::fill::pg_scan::{
    CF2ScanRelMeta, SiftPgScanPrefetchOpenArgs, mcxt_cur, pg_exec_simple, sift_pg_scan_exec_op,
    sift_pg_scan_preagg_par_open, sift_pg_scan_prefetch_open, sift_pg_scan_rel_meta,
    sift_pg_scan_setup_op, sift_r3_host_check_interrupts,
};
use crate::scan::fill::scan::setup::{scan_end_impl, scan_setup_impl};
use crate::scan::fill::scan::{
    ConfigureScanImplArgs, attach_preagg_gran_sink, configure_scan_impl, par_part_ok_cb,
    part_whole, pin_begin_impl,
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
use sift_abi::{HostRel, HostSnap, SiftErrBuf};
use sift_f2_agg::scan::plan::{
    AggScanShortcutsArgs, SC_CUBES, SC_PAR, SC_PIN, SC_PREAGG, SC_STAT, agg_scan_shortcuts,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::vet::sift_agg_vet_fence;
use sift_pg_agg_plan::plan::abi::scope::CSiftScopeWeights;
use sift_pg_agg_plan::plan::group::driver::sift_agg_spec_count_only;
use sift_pg_f2_storage::storage::cube::scope::SiftScopeRouter;
unsafe fn par_pin_win(which: c_int, ptr_a: *mut c_void, err: &mut SiftErrBuf) -> *mut c_void {
    unsafe {
        sift_pg_scan_preagg_par_open(
            crate::leaf::ops::scan_execution::SiftPgScanPreaggParOpenArgs {
                which,
                spec: ptr::null(),
                g: ptr::null_mut(),
                rows: ptr::null_mut(),
                stats: ptr::null_mut(),
                first: ptr::null(),
                heap: ptr::null_mut(),
                index: ptr::null_mut(),
                snap: ptr::null_mut(),
                a0: ptr_a,
                b0: ptr::null_mut(),
                c0: ptr::null_mut(),
                n: 0,
                err,
            },
        )
    }
}
struct ScanPassArgs {
    s: *mut CAggScan,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut HostSnap,
    skip: *const u64,
    nskip: c_int,
    bridge: *const c_void,
    plan: *const sift_abi::handles::Plan,
    preopened: *mut sift_abi::HostIndexScan,
    err: *mut SiftErrBuf,
}
unsafe fn scan_pass(
    ScanPassArgs {
        s,
        heap,
        index,
        keys,
        nkeys,
        snap,
        mut skip,
        mut nskip,
        bridge,
        plan,
        preopened,
        err,
    }: ScanPassArgs,
) {
    unsafe {
        let scan = if !preopened.is_null() {
            preopened
        } else {
            sift_pg_scan_setup_op(
                5,
                heap.cast(),
                index.cast(),
                snap.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                crate::leaf::ops::scan_execution::SiftPgScanSetupOpArgs { n: nkeys, err },
            )
            .cast()
        };
        if err_failed(err) || scan.is_null() {
            return;
        }
        let mut nzones: c_int = 0;
        let zones = zone_tests_impl(
            (*s).spec,
            index.cast(),
            (*s).star,
            &mut nzones,
            (*s).stats,
            err,
        );
        return_on_error!(err);
        let mut nleaves: c_int = 0;
        let leaves = sift_f2_agg_scan_leaves(s.cast(), &mut nleaves);
        let window = if (*s).par.is_null()
            && (*s).pin.is_null()
            && !(*s).group.is_null()
            && (*s).rows.is_null()
            && (*s).pipe.is_null()
            && (*s).emit.is_none()
            && (*s).gate.is_null()
            && bridge.is_null()
        {
            sift_pg_scan_preagg_par_open(
                crate::leaf::ops::scan_execution::SiftPgScanPreaggParOpenArgs {
                    which: 4,
                    spec: ptr::null(),
                    g: ptr::null_mut(),
                    rows: ptr::null_mut(),
                    stats: ptr::null_mut(),
                    first: ptr::null(),
                    heap: (*s).defs.cast_mut().cast(),
                    index,
                    snap,
                    a0: (par_part_ok_cb as *mut u8).cast(),
                    b0: s.cast(),
                    c0: leaves.cast(),
                    n: nleaves,
                    err: &mut *err,
                },
            )
        } else {
            ptr::null_mut()
        };
        return_on_error!(err);
        sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
            op: 13,
            a0: scan.cast(),
            b0: keys,
            c0: ptr::null_mut(),
            d0: ptr::null_mut(),
            e0: ptr::null_mut(),
            n: nkeys,
            err: &mut *err,
        });
        return_on_error!(err);
        let spec = &*(*s).spec;
        if !plan.is_null() {
            sift_f2_scan_set_plan(scan.cast(), plan.cast());
        } else if spec.derived_preagg != 0
            && bridge.is_null()
            && ((*s).star.is_null()
                || !sift_pg_scan_setup_op(
                    11,
                    (*s).spec.cast(),
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    crate::leaf::ops::scan_execution::SiftPgScanSetupOpArgs { n: 0, err },
                )
                .is_null())
            && (*s).scope_member.is_null()
            && spec.cpu_rows.is_null()
            && !spec.tid_range
        {
            let cover = sift_pg_scan_preagg_par_open(
                crate::leaf::ops::scan_execution::SiftPgScanPreaggParOpenArgs {
                    which: 1,
                    spec: ptr::null(),
                    g: ptr::addr_of_mut!(skip).cast(),
                    rows: ptr::addr_of_mut!(nskip).cast(),
                    stats: ptr::null_mut(),
                    first: ptr::null(),
                    heap,
                    index,
                    snap,
                    a0: (*s).preagg,
                    b0: (*s).router.cast_mut(),
                    c0: keys,
                    n: nkeys,
                    err: &mut *err,
                },
            );
            return_on_error!(err);
            sift_f2_scan_set_plan(scan.cast(), cover.cast());
        }
        sift_f2_scan_skip_parts(scan.cast(), skip, nskip);
        sift_f2_scan_set_row_mask(scan.cast(), spec.cpu_rows);
        sift_f2_scan_set_bridge(scan.cast(), bridge, ptr::null_mut(), ptr::null_mut());
        if spec.tid_range {
            sift_f2_scan_set_tid_range(scan.cast(), spec.tid_lo, spec.tid_hi);
        }
        let _ = sift_r3_rs_agg_scan_set_rows_bound(s.cast(), scan, &mut *err);
        return_on_error!(err);
        attach_preagg_gran_sink(s, scan, &mut *err);
        let eff_win = if !(*s).par.is_null() {
            par_pin_win(5, (*s).par, &mut *err)
        } else if !(*s).pin.is_null() {
            par_pin_win(6, (*s).pin, &mut *err)
        } else {
            window
        };
        sift_f2_scan_set_pin_win(scan.cast(), eff_win);
        configure_scan_impl(ConfigureScanImplArgs {
            s,
            scan,
            index,
            zones,
            nzones,
            dict_leaves: ptr::null_mut(),
            part_sink: ptr::null(),
            err: &mut *err,
        });
        return_on_error!(err);
        sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
            op: 15,
            a0: scan.cast(),
            b0: s.cast(),
            c0: leaves.cast(),
            d0: ptr::null_mut(),
            e0: ptr::null_mut(),
            n: nleaves,
            err: &mut *err,
        });
        return_on_error!(err);
        if !window.is_null() {
            sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
                op: 12,
                a0: window,
                b0: ptr::addr_of_mut!((*(*s).stats).window_granules).cast(),
                c0: ptr::addr_of_mut!((*(*s).stats).window_parts).cast(),
                d0: ptr::addr_of_mut!((*(*s).stats).window_batches).cast(),
                e0: ptr::null_mut(),
                n: 0,
                err: &mut *err,
            });
            return_on_error!(err);
        }
        sift_f2_agg_flush_grans(s.cast());
        if !(*s).par.is_null() {
            pg_exec_simple(10, (*s).par, &mut *err);
            (*s).par = ptr::null_mut();
            return_on_error!(err);
        }
        if !(*s).pin.is_null() {
            pg_exec_simple(11, (*s).pin, &mut *err);
            (*s).pin = ptr::null_mut();
            return_on_error!(err);
        }
        pg_exec_simple(14, scan.cast(), &mut *err);
    }
}
pub(crate) struct ScanRunArgs {
    pub(crate) s: *mut CAggScan,
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) keys: *mut c_void,
    pub(crate) nkeys: c_int,
    pub(crate) snap: *mut HostSnap,
    pub(crate) skip: *const u64,
    pub(crate) nskip: c_int,
    pub(crate) star: *mut c_void,
    pub(crate) next_chunk: *const c_void,
    pub(crate) chunk_arg: *mut c_void,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn scan_run(
    ScanRunArgs {
        s,
        heap,
        index,
        keys,
        nkeys,
        snap,
        skip,
        nskip,
        star,
        next_chunk,
        chunk_arg,
        err,
    }: ScanRunArgs,
) {
    unsafe {
        let mut unit_spec: CSiftAggSpec;
        if !(*(*s).spec).scope_weights.is_null() {
            let sw = (*(*s).spec).scope_weights.cast::<CSiftScopeWeights>();
            if sift_f2_agg_unit_weights(sw.cast())
                && sift_f2_agg_has_key(keys.cast(), nkeys, (*sw).col.attno as i16)
            {
                unit_spec = *(*s).spec;
                unit_spec.scope_weights = ptr::null();
                (*s).spec = ptr::addr_of!(unit_spec);
            }
        }
        let spec = &*(*s).spec;
        (*s).count_only = spec.scope_weights.is_null()
            && (*s).rows.is_null()
            && spec.ext.is_null()
            && spec.vqual.is_null()
            && sift_agg_spec_count_only((*s).spec);
        (*s).host = index.cast();
        let mut meta = CF2ScanRelMeta::default();
        if !sift_pg_scan_rel_meta(index, false, &mut meta, err) || err_failed(err) {
            return;
        }
        let defs = (*meta.schema).cols;
        scan_setup_impl(s, defs, meta.first, star, err);
        return_on_error!(err);
        (*s).minmax_only = (*s).scope_member.is_null()
            && (*s).rows.is_null()
            && (*s).pipe.is_null()
            && spec_minmax_only_impl((*s).spec.cast());
        let star_ok = !spec.ext.is_null()
            && !sift_pg_scan_setup_op(
                11,
                (*s).spec.cast(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                crate::leaf::ops::scan_execution::SiftPgScanSetupOpArgs { n: 0, err },
            )
            .is_null();
        (*s).shortcuts = agg_scan_shortcuts(
            (*s).emit.is_some(),
            !(*s).gate.is_null(),
            !(*s).scope_member.is_null(),
            !(*s).pipe.is_null(),
            !(*s).rows.is_null(),
            !(*s).group.is_null(),
            AggScanShortcutsArgs {
                has_bq: !(*s).bq.is_null(),
                has_ext: !spec.ext.is_null(),
                star_ok,
                part_whole: part_whole(&*s),
                tid_range: spec.tid_range,
                has_cpu_rows: !spec.cpu_rows.is_null(),
                nkeys,
                chunked: !next_chunk.is_null(),
                can_part_dict: sift_f2_agg_can_part_dict(s.cast()),
            },
        );
        let reads = (*s).pipe.is_null()
            || sift_pg_scan_setup_op(
                10,
                star,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                crate::leaf::ops::scan_execution::SiftPgScanSetupOpArgs { n: 0, err },
            )
            .is_null();
        let mut prefetched_plan = ptr::null();
        let mut preopened = ptr::null_mut();
        sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
            op: 1,
            a0: ptr::addr_of_mut!((*s).vet).cast(),
            b0: heap.cast(),
            c0: snap.cast(),
            d0: (*s).stats.cast(),
            e0: ptr::null_mut(),
            n: 0,
            err: &mut *err,
        });
        return_on_error!(err);
        (*s).rows_rel = heap.cast();
        (*s).rows_snap = snap.cast();
        let cur_cx = mcxt_cur();
        sift_agg_vis_init(ptr::addr_of_mut!((*s).vis).cast(), cur_cx);
        if reads && next_chunk.is_null() && nkeys == 0 && spec.derived_preagg == 0 {
            sift_pg_scan_prefetch_open(SiftPgScanPrefetchOpenArgs {
                s,
                heap,
                index,
                snap,
                nkeys,
                plan_out: &mut prefetched_plan,
                scan_out: &mut preopened,
                err: &mut *err,
            });
            return_on_error!(err);
        } else {
            let ver = sift_agg_vis_ask_index_ver(ptr::addr_of_mut!((*s).vet).cast(), index);
            sift_agg_vis_fence(ptr::addr_of_mut!((*s).vis).cast(), index, snap, ver);
        }
        sift_agg_vet_fence(
            ptr::addr_of_mut!((*s).vet),
            Some(sift_agg_vis_trusted),
            ptr::addr_of_mut!((*s).vis).cast(),
        );
        set_router_visibility(s, (*s).router.cast());
        if ((*s).shortcuts & SC_STAT) != 0 {
            (*s).stat = colstat_begin_impl(
                (*s).spec.cast(),
                (*s).group,
                index,
                meta.first,
                cur_cx.cast(),
            )
            .cast();
        }
        if ((*s).shortcuts & SC_PREAGG) != 0 {
            (*s).preagg = sift_pg_scan_preagg_par_open(
                crate::leaf::ops::scan_execution::SiftPgScanPreaggParOpenArgs {
                    which: 0,
                    spec: (*s).spec.cast(),
                    g: (*s).group,
                    rows: ptr::null_mut(),
                    stats: (*s).stats.cast(),
                    first: meta.first,
                    heap: ptr::null_mut(),
                    index: ptr::null_mut(),
                    snap: ptr::null_mut(),
                    a0: ptr::addr_of_mut!((*s).vet).cast(),
                    b0: ptr::addr_of_mut!((*s).vis).cast(),
                    c0: star,
                    n: 0,
                    err: &mut *err,
                },
            );
            return_on_error!(err);
        }
        sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
            op: 8,
            a0: (*s).preagg,
            b0: heap.cast(),
            c0: index.cast(),
            d0: ptr::null_mut(),
            e0: ptr::null_mut(),
            n: 0,
            err: &mut *err,
        });
        return_on_error!(err);
        if next_chunk.is_null() {
            if ((*s).shortcuts & SC_PAR) != 0 && spec.derived_preagg == 0 {
                (*s).par = sift_pg_scan_preagg_par_open(
                    crate::leaf::ops::scan_execution::SiftPgScanPreaggParOpenArgs {
                        which: 2,
                        spec: (*s).spec.cast(),
                        g: (*s).group,
                        rows: (*s).rows,
                        stats: (*s).stats.cast(),
                        first: meta.first,
                        heap: ptr::null_mut(),
                        index,
                        snap,
                        a0: (par_part_ok_cb as *mut u8).cast(),
                        b0: s.cast(),
                        c0: ptr::null_mut(),
                        n: 0,
                        err: &mut *err,
                    },
                );
                return_on_error!(err);
            }
            if ((*s).shortcuts & SC_PIN) != 0 && (*s).par.is_null() {
                (*s).pin = pin_begin_impl(s, index, meta.first, snap, &mut *err);
                return_on_error!(err);
            }
            if reads {
                scan_pass(ScanPassArgs {
                    s,
                    heap,
                    index,
                    keys,
                    nkeys,
                    snap,
                    skip,
                    nskip,
                    bridge: ptr::null(),
                    plan: prefetched_plan.cast(),
                    preopened: preopened.cast(),
                    err,
                });
                return_on_error!(err);
            } else if !preopened.is_null() {
                pg_exec_simple(14, preopened, &mut *err);
                return_on_error!(err);
            }
        }
        while reads && !next_chunk.is_null() {
            let mut bridge: *const c_void = ptr::null();
            let mut ntids = 0u64;
            let got = !sift_pg_scan_setup_op(
                14,
                next_chunk,
                chunk_arg,
                ptr::addr_of_mut!(bridge).cast(),
                ptr::addr_of_mut!(ntids).cast(),
                ptr::null_mut(),
                crate::leaf::ops::scan_execution::SiftPgScanSetupOpArgs { n: 0, err },
            )
            .is_null();
            if err_failed(err) || !got {
                break;
            }
            let _ = sift_r3_host_check_interrupts(err);
            return_on_error!(err);
            (*(*s).stats).chunks += 1;
            (*(*s).stats).bridge_tids += ntids;
            scan_pass(ScanPassArgs {
                s,
                heap,
                index,
                keys,
                nkeys,
                snap,
                skip,
                nskip,
                bridge,
                plan: ptr::null(),
                preopened: ptr::null_mut(),
                err,
            });
            return_on_error!(err);
        }
        if !(*s).pipe.is_null() {
            sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
                op: 6,
                a0: star,
                b0: (*s).pipe,
                c0: ptr::null_mut(),
                d0: ptr::null_mut(),
                e0: ptr::null_mut(),
                n: 0,
                err: &mut *err,
            });
            return_on_error!(err);
        }
        if !(*s).stat.is_null() {
            colstat_end_impl((*s).stat.cast());
        }
        sift_agg_vis_free(ptr::addr_of_mut!((*s).vis).cast());
        pg_exec_simple(2, ptr::addr_of_mut!((*s).vet).cast(), &mut *err);
        return_on_error!(err);
        let _ = sift_pg_scan_setup_op(
            4,
            (*s).spec.cast(),
            ptr::null(),
            (*s).preagg,
            index.cast(),
            ((((*(*s).stats).grans.saturating_sub((*s).grans0)) as usize) as *mut u8).cast(),
            crate::leaf::ops::scan_execution::SiftPgScanSetupOpArgs {
                n: c_int::from(((*s).shortcuts & SC_CUBES) != 0),
                err,
            },
        );
        return_on_error!(err);
        scan_end_impl(s, &mut *err);
    }
}
pub(crate) unsafe fn set_router_visibility(s: *mut CAggScan, router: *const SiftScopeRouter) {
    if let Some(route) = unsafe { router.as_ref() } {
        let sparse = sift_f2_agg::scan::router_is_sparse(route.mask.kept as u32, route.mask.n);
        unsafe { sift_agg_vis_set_sparse(ptr::addr_of_mut!((*s).vis).cast(), sparse) };
    }
}
