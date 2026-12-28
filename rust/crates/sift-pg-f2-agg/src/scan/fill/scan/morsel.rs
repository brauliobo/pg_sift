use crate::common::{err_failed, err_status, host_alloc_in, host_free_ptr};
use crate::scan::fetch_part::{
    sift_f2_scan_count_granules, sift_f2_scan_set_deferred, sift_f2_scan_set_dict_leaves,
};
use crate::scan::fill::pg_scan::{
    CF2ScanRelMeta, mcxt_cur, pg_exec_simple, sift_pg_scan_exec_op, sift_pg_scan_preagg_par_open,
    sift_pg_scan_rel_meta, sift_pg_scan_setup_op, sift_pg_src_store_op,
};
use crate::scan::fill::scan::run::scan_run;
use crate::scan::fill::scan::setup::{scan_end_impl, scan_setup_impl, spec_distinct};
use crate::scan::fill::scan::{
    CSiftParPartRef, SIFT_PAR_PART_ALL_VISIBLE, SIFT_PAR_PART_L0_SLAB, attach_preagg_gran_sink,
    part_visible,
};
use crate::scan::fill::{CAggScan, SIFT_VEC_ALIGN, sift_f2_agg_dict_leaves};
use crate::scan::zones::agg_zones::zone_tests_impl;
use crate::scan::zones::ext_preds::scan_set_ext_impl;
use crate::scan::zones::scan_set_zones_impl;
use crate::source::datum_sink::{sift_f2_agg_flush_grans, sift_f2_agg_scan_leaves};
use crate::source::qual_dim::sift_r3_rs_agg_scan_set_dyn;
use crate::source::table_arms::{
    SiftR3RsAggScanTableRunArgs, sift_r3_rs_agg_scan_set_rows_bound,
    sift_r3_rs_agg_scan_table_morsels, sift_r3_rs_agg_scan_table_run,
};
use crate::stats::colstat::{
    sift_agg_vis_ask_index_ver, sift_agg_vis_fence, sift_agg_vis_free, sift_agg_vis_init,
    sift_agg_vis_trusted,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::CSiftBatchSel;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::vet::sift_agg_vet_fence;
use sift_pg_base::pg::frame::global as pg_global;
pub unsafe extern "C" fn sift_rs_agg_scan_run_ext(
    spec: *const CSiftAggSpec,
    g: *mut sift_abi::handles::SiftAggGroup,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_abi::handles::ScanKeyData,
    nkeys: c_int,
    snap: *mut HostSnap,
    skip: *const u64,
    nskip: c_int,
    router: *const sift_abi::handles::SiftScopeRouter,
    stats: *mut CSiftAggScanStats,
    star: *mut sift_abi::handles::SiftAggStarRun,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _ = {
            let _f = || {
                {
                    let mut s = Box::new(core::mem::zeroed::<CAggScan>());
                    s.spec = spec;
                    s.group = g.cast();
                    s.stats = stats;
                    s.router = router.cast();
                    scan_run(crate::scan::fill::scan::run::ScanRunArgs {
                        s: s.as_mut(),
                        heap,
                        index,
                        keys: keys.cast(),
                        nkeys,
                        snap,
                        skip,
                        nskip,
                        star: star.cast(),
                        next_chunk,
                        chunk_arg,
                        err,
                    });
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        err_status(err)
    }
}
pub unsafe extern "C" fn sift_rs_agg_scan_begin(
    spec: *const CSiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    quals: *const c_void,
    snap: *mut HostSnap,
    stats: *mut CSiftAggScanStats,
    star: *mut c_void,
    rows: *mut c_void,
    emit: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const CSiftBatchSel,
            *const *mut c_void,
            *const *mut c_void,
        ),
    >,
    emit_arg: *mut c_void,
    out: *mut *mut CAggScan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = {
        let _f = || {
            unsafe {
                let s = host_alloc_in(ptr::null_mut(), size_of::<CAggScan>(), SIFT_VEC_ALIGN, true)
                    .cast::<CAggScan>();
                if s.is_null() {
                    (*err).status = SiftStatus::ErrOom as u32;
                    return Ok(());
                }
                (*s).spec = spec;
                (*s).stats = stats;
                (*s).rows = rows;
                (*s).emit = emit;
                (*s).emit_arg = emit_arg;
                if index.is_null() {
                    let _ = sift_r3_rs_agg_scan_table_morsels(
                        s.cast(),
                        heap,
                        quals.cast(),
                        snap,
                        star,
                        err,
                    );
                    if !err_failed(err) {
                        *out = s;
                    }
                    return Ok(());
                }
                (*s).host = index.cast();
                let mut meta = CF2ScanRelMeta::default();
                if !sift_pg_scan_rel_meta(index, false, &mut meta, err) || err_failed(err) {
                    return Ok(());
                }
                scan_setup_impl(s, (*meta.schema).cols, meta.first, star, err);
                return_on_error!(err, Ok(()));
                (*s).leaves = sift_f2_agg_scan_leaves(s.cast(), ptr::addr_of_mut!((*s).nleaves));
                sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
                    op: 1,
                    a0: ptr::addr_of_mut!((*s).vet).cast(),
                    b0: heap.cast(),
                    c0: snap.cast(),
                    d0: stats.cast(),
                    e0: ptr::null_mut(),
                    n: 0,
                    err,
                });
                return_on_error!(err, Ok(()));
                (*s).rows_rel = heap.cast();
                (*s).rows_snap = snap.cast();
                let cur_cx = mcxt_cur();
                sift_agg_vis_init(ptr::addr_of_mut!((*s).vis).cast(), cur_cx);
                let ver = sift_agg_vis_ask_index_ver(ptr::addr_of_mut!((*s).vet).cast(), index);
                sift_agg_vis_fence(ptr::addr_of_mut!((*s).vis).cast(), index, snap, ver);
                sift_agg_vet_fence(
                    ptr::addr_of_mut!((*s).vet),
                    Some(sift_agg_vis_trusted),
                    ptr::addr_of_mut!((*s).vis).cast(),
                );
                (*s).scan = sift_pg_scan_setup_op(
                    5,
                    heap.cast(),
                    index.cast(),
                    snap.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    crate::leaf::ops::scan_execution::SiftPgScanSetupOpArgs { n: nkeys, err },
                )
                .cast();
                return_on_error!(err, Ok(()));
                sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
                    op: 13,
                    a0: (*s).scan.cast(),
                    b0: keys,
                    c0: ptr::null_mut(),
                    d0: ptr::null_mut(),
                    e0: ptr::null_mut(),
                    n: nkeys,
                    err,
                });
                return_on_error!(err, Ok(()));
                sift_f2_scan_set_dict_leaves((*s).scan.cast(), sift_f2_agg_dict_leaves(s));
                sift_f2_scan_set_deferred((*s).scan.cast(), true);
                sift_f2_scan_count_granules((*s).scan.cast(), ptr::addr_of_mut!((*s).grans).cast());
                let _ = sift_r3_rs_agg_scan_set_rows_bound(s.cast(), (*s).scan.cast(), &mut *err);
                return_on_error!(err, Ok(()));
                let mut nzones: c_int = 0;
                let zones = zone_tests_impl(spec, index.cast(), star, &mut nzones, stats, err);
                return_on_error!(err, Ok(()));
                scan_set_zones_impl((*s).scan.cast(), zones, nzones);
                scan_set_ext_impl((*s).scan.cast(), spec, index, err);
                return_on_error!(err, Ok(()));
                let _ =
                    sift_r3_rs_agg_scan_set_dyn((*s).scan.cast(), spec.cast(), index, &mut *err);
                return_on_error!(err, Ok(()));
                if (*s).emit.is_some() && !(*spec).tid_range && !spec_distinct(&*spec) {
                    (*s).preagg = sift_pg_scan_preagg_par_open(
                        crate::leaf::ops::scan_execution::SiftPgScanPreaggParOpenArgs {
                            which: 0,
                            spec: spec.cast(),
                            g: ptr::null_mut(),
                            rows: ptr::null_mut(),
                            stats: stats.cast(),
                            first: meta.first,
                            heap: ptr::null_mut(),
                            index: ptr::null_mut(),
                            snap: ptr::null_mut(),
                            a0: ptr::addr_of_mut!((*s).vet).cast(),
                            b0: ptr::addr_of_mut!((*s).vis).cast(),
                            c0: ptr::null_mut(),
                            n: 0,
                            err: &mut *err,
                        },
                    );
                    return_on_error!(err, Ok(()));
                }
                attach_preagg_gran_sink(s, (*s).scan.cast(), &mut *err);
                *out = s;
            }
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    };
    err_status(err)
}
pub unsafe extern "C" fn sift_rs_agg_scan_morsel(
    s: *mut CAggScan,
    into: *mut sift_abi::handles::SiftAggGroup,
    hdr: *const sift_abi::handles::SiftParPartHdr,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _ = {
            let _f = || {
                {
                    let pref = &*hdr.cast::<CSiftParPartRef>();
                    (*s).into = into.cast();
                    if !(*s).preagg.is_null() {
                        sift_pg_scan_exec_op(
                            crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
                                op: 9,
                                a0: (*s).preagg,
                                b0: into.cast(),
                                c0: ptr::null_mut(),
                                d0: ptr::null_mut(),
                                e0: ptr::null_mut(),
                                n: 0,
                                err: &mut *err,
                            },
                        );
                        return_on_error!(err, Ok(()));
                    }
                    if (*s).scan.is_null() {
                        let sink_fn = sift_pg_scan_setup_op(
                            6,
                            ptr::null(),
                            ptr::null(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            crate::leaf::ops::scan_execution::SiftPgScanSetupOpArgs { n: 1, err },
                        );
                        let _ = sift_pg_src_store_op(
                            4,
                            (*s).store_scan,
                            false,
                            hdr.cast_mut().cast(),
                            first,
                            n,
                            crate::leaf::ops::zone_and_topn::SiftPgSrcStoreOpArgs {
                                sink: sink_fn,
                                sink_arg: s.cast(),
                                err: &mut *err,
                            },
                        );
                        if !err_failed(err) {
                            sift_f2_agg_flush_grans(s.cast());
                        }
                        return Ok(());
                    }
                    if !(*s).plan_fenced {
                        sift_agg_vis_fence(
                            ptr::addr_of_mut!((*s).vis).cast(),
                            (*s).host.cast(),
                            (*s).rows_snap.cast(),
                            pref.manifest_ver,
                        );
                        (*s).plan_fenced = true;
                    }
                    (*s).all_visible = (pref.hdr.flags & SIFT_PAR_PART_ALL_VISIBLE) != 0
                        || ((pref.hdr.flags & SIFT_PAR_PART_L0_SLAB) == 0
                            && part_visible(s, ptr::addr_of!(pref.desc).cast()));
                    sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
                        op: 16,
                        a0: (*s).scan.cast(),
                        b0: hdr.cast_mut().cast(),
                        c0: ((first as usize) as *mut u8).cast(),
                        d0: ptr::null_mut(),
                        e0: ptr::null_mut(),
                        n: n as c_int,
                        err: &mut *err,
                    });
                    if !err_failed(err) {
                        sift_f2_agg_flush_grans(s.cast());
                    }
                    (*s).all_visible = false;
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        err_status(err)
    }
}
pub unsafe extern "C" fn sift_rs_agg_scan_end(
    s: *mut CAggScan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _ = {
            let _f = || {
                {
                    let cubes =
                        (*s).emit.is_some() && (*s).rows.is_null() && !spec_distinct(&*(*s).spec);
                    let _ = sift_pg_scan_setup_op(
                        4,
                        (*s).spec.cast(),
                        ptr::null(),
                        (*s).preagg,
                        if (*s).scan.is_null() {
                            ptr::null_mut()
                        } else {
                            (*s).host.cast()
                        },
                        ((((*(*s).stats).grans.saturating_sub((*s).grans0)) as usize) as *mut u8)
                            .cast(),
                        crate::leaf::ops::scan_execution::SiftPgScanSetupOpArgs {
                            n: c_int::from(cubes),
                            err,
                        },
                    );
                    return_on_error!(err, Ok(()));
                    if (*s).scan.is_null() {
                        let _ = sift_pg_src_store_op(
                            5,
                            (*s).store_scan,
                            false,
                            ptr::null_mut(),
                            0,
                            0,
                            crate::leaf::ops::zone_and_topn::SiftPgSrcStoreOpArgs {
                                sink: ptr::null(),
                                sink_arg: ptr::null_mut(),
                                err: &mut *err,
                            },
                        );
                    } else {
                        pg_exec_simple(14, (*s).scan.cast(), &mut *err);
                        if !err_failed(err) {
                            sift_agg_vis_free(ptr::addr_of_mut!((*s).vis).cast());
                            pg_exec_simple(2, ptr::addr_of_mut!((*s).vet).cast(), &mut *err);
                        }
                    }
                    return_on_error!(err, Ok(()));
                    scan_end_impl(s, &mut *err);
                    return_on_error!(err, Ok(()));
                    host_free_ptr((*s).leaves);
                    host_free_ptr(s);
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        err_status(err)
    }
}
pub unsafe extern "C" fn sift_agg_scan_rows(
    spec: *const CSiftAggSpec,
    rows: *mut sift_abi::handles::SiftAggRows,
    totals: *mut sift_abi::handles::SiftAggGroup,
    star: *mut sift_abi::handles::SiftAggStarRun,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_abi::handles::ScanKeyData,
    nkeys: c_int,
    quals: *const sift_abi::handles::SiftStoreQuals,
    snap: *mut HostSnap,
    router: *const sift_abi::handles::SiftScopeRouter,
    stats: *mut CSiftAggScanStats,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    _keep: *mut sift_abi::handles::SiftRowsKeep,
) {
    unsafe {
        pg_global::call(|eb| {
            if !(*spec).ext.is_null() && (*(*spec).ext).unnest {
                let _ = sift_pg_scan_preagg_par_open(
                    crate::leaf::ops::scan_execution::SiftPgScanPreaggParOpenArgs {
                        which: 7,
                        spec: spec.cast(),
                        g: totals.cast(),
                        rows: rows.cast(),
                        stats: stats.cast(),
                        first: ptr::null(),
                        heap,
                        index,
                        snap,
                        a0: star.cast(),
                        b0: keys.cast(),
                        c0: router.cast_mut().cast(),
                        n: nkeys,
                        err: eb,
                    },
                );
                return err_status(eb);
            }
            let mut s = Box::new(core::mem::zeroed::<CAggScan>());
            s.spec = spec;
            s.rows = rows.cast();
            s.group = totals.cast();
            s.stats = stats;
            s.router = router.cast();
            if index.is_null() {
                let _ = sift_r3_rs_agg_scan_table_run(SiftR3RsAggScanTableRunArgs {
                    s: s.as_mut() as *mut CAggScan as *mut c_void,
                    rel: heap,
                    quals: quals.cast(),
                    snap,
                    skip: ptr::null(),
                    nskip: 0,
                    star: star.cast(),
                    next_chunk,
                    chunk_arg,
                    err: eb,
                });
            } else {
                scan_run(crate::scan::fill::scan::run::ScanRunArgs {
                    s: s.as_mut(),
                    heap,
                    index,
                    keys: keys.cast(),
                    nkeys,
                    snap,
                    skip: ptr::null(),
                    nskip: 0,
                    star: star.cast(),
                    next_chunk,
                    chunk_arg,
                    err: eb,
                });
            }
            err_status(eb)
        });
    }
}
