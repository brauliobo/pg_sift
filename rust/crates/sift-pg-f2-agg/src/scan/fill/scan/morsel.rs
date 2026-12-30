use crate::common::{call_eb, host_alloc_in, host_free_ptr};
use crate::scan::fetch_part::{
    sift_f2_scan_count_granules, sift_f2_scan_set_deferred, sift_f2_scan_set_dict_leaves,
};
use crate::scan::fill::pg_scan::{CF2ScanRelMeta, mcxt_cur, sift_pg_scan_rel_meta};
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
    sift_r3_rs_agg_scan_set_rows_bound, sift_r3_rs_agg_scan_table_morsels,
    sift_r3_rs_agg_scan_table_run,
};
use crate::stats::colstat::{
    sift_agg_vis_ask_index_ver, sift_agg_vis_fence, sift_agg_vis_free, sift_agg_vis_init,
    sift_agg_vis_trusted,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftBatchSel;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::vet::sift_agg_vet_fence;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::leaf;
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
        crate::guard::run_ffi(err, || {
            let mut s = Box::new(<CAggScan as sift_pg_base::zero::FromZeros>::new_zeroed());
            s.spec = spec;
            s.group = g.cast();
            s.stats = stats;
            s.router = router.cast();
            scan_run(
                s.as_mut(),
                heap,
                index,
                keys.cast(),
                nkeys,
                snap,
                skip,
                nskip,
                star.cast(),
                next_chunk,
                chunk_arg,
            )
        })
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
    unsafe {
        crate::guard::run_ffi(err, || {
            let s = host_alloc_in(ptr::null_mut(), size_of::<CAggScan>(), SIFT_VEC_ALIGN, true)
                .cast::<CAggScan>();
            if s.is_null() {
                return Err(SiftError::oom("out of memory", ""));
            }
            let sr = &mut *s;
            sr.spec = spec;
            sr.stats = stats;
            sr.rows = rows;
            sr.emit = emit;
            sr.emit_arg = emit_arg;
            if index.is_null() {
                call_eb(|eb| {
                    sift_r3_rs_agg_scan_table_morsels(s.cast(), heap, quals.cast(), snap, star, eb)
                })?;
                *out = s;
                return Ok(());
            }
            sr.host = index.cast();
            let mut meta = CF2ScanRelMeta::default();
            if !call_eb(|eb| sift_pg_scan_rel_meta(index, false, &mut meta, eb))? {
                return Ok(());
            }
            scan_setup_impl(s, (*meta.schema).cols, meta.first, star)?;
            sr.leaves = sift_f2_agg_scan_leaves(s.cast(), ptr::addr_of_mut!(sr.nleaves));
            pg_try(|eb| {
                leaf::custom_scan::agg_vet_begin(
                    ptr::addr_of_mut!(sr.vet).cast(),
                    heap,
                    snap,
                    stats.cast(),
                    eb,
                )
            })?;
            sr.rows_rel = heap.cast();
            sr.rows_snap = snap.cast();
            let cur_cx = mcxt_cur();
            sift_agg_vis_init(ptr::addr_of_mut!(sr.vis).cast(), cur_cx);
            let ver = sift_agg_vis_ask_index_ver(ptr::addr_of_mut!(sr.vet).cast(), index);
            sift_agg_vis_fence(ptr::addr_of_mut!(sr.vis).cast(), index, snap, ver);
            sift_agg_vet_fence(
                ptr::addr_of_mut!(sr.vet),
                Some(sift_agg_vis_trusted),
                ptr::addr_of_mut!(sr.vis).cast(),
            );
            let mut ib = leaf::custom_scan::IndexBeginscan::new(nkeys, heap, index, snap);
            pg_try(|eb| ib.call(eb))?;
            sr.scan = ib.arg0.cast();
            pg_try(|eb| leaf::preaggregate::index_rescan(sr.scan.cast(), keys, nkeys, eb))?;
            sift_f2_scan_set_dict_leaves(sr.scan.cast(), sift_f2_agg_dict_leaves(s));
            sift_f2_scan_set_deferred(sr.scan.cast(), true);
            sift_f2_scan_count_granules(sr.scan.cast(), ptr::addr_of_mut!(sr.grans).cast());
            call_eb(|eb| sift_r3_rs_agg_scan_set_rows_bound(s.cast(), sr.scan.cast(), &mut *eb))?;
            let mut nzones: c_int = 0;
            let zones = zone_tests_impl(spec, index.cast(), star, &mut nzones, stats)?;
            scan_set_zones_impl(sr.scan.cast(), zones, nzones);
            scan_set_ext_impl(sr.scan.cast(), spec, index)?;
            call_eb(|eb| {
                sift_r3_rs_agg_scan_set_dyn(sr.scan.cast(), spec.cast(), index, &mut *eb)
            })?;
            if sr.emit.is_some() && !(*spec).tid_range && !spec_distinct(&*spec) {
                let mut preagg: *mut c_void = spec.cast_mut().cast();
                pg_try(|eb| {
                    leaf::preaggregate::agg_preagg_begin(
                        &mut preagg,
                        ptr::null_mut(),
                        meta.first.cast_mut().cast(),
                        ptr::addr_of_mut!(sr.vet).cast(),
                        ptr::addr_of_mut!(sr.vis).cast(),
                        stats.cast(),
                        ptr::null_mut(),
                        eb,
                    )
                })?;
                sr.preagg = preagg;
            }
            attach_preagg_gran_sink(s, sr.scan.cast())?;
            *out = s;
            Ok(())
        })
    }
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
        crate::guard::run_ffi(err, || {
            let sr = &mut *s;
            let pref = &*hdr.cast::<CSiftParPartRef>();
            sr.into = into.cast();
            if !sr.preagg.is_null() {
                pg_try(|eb| leaf::preaggregate::agg_preagg_set_group(sr.preagg, into.cast(), eb))?;
            }
            if sr.scan.is_null() {
                let mut sink_fn = ptr::null_mut();
                pg_try(|eb| leaf::preaggregate::agg_preagg_try_granule(&mut sink_fn, 1, eb))?;
                pg_try(|eb| {
                    leaf::preaggregate::f2_store_scan_morsel(
                        sr.store_scan,
                        hdr.cast_mut().cast(),
                        sink_fn.cast(),
                        s.cast(),
                        first,
                        n,
                        eb,
                    )
                })?;
                sift_f2_agg_flush_grans(s.cast());
                return Ok(());
            }
            if !sr.plan_fenced {
                sift_agg_vis_fence(
                    ptr::addr_of_mut!(sr.vis).cast(),
                    sr.host.cast(),
                    sr.rows_snap.cast(),
                    pref.manifest_ver,
                );
                sr.plan_fenced = true;
            }
            sr.all_visible = (pref.hdr.flags & SIFT_PAR_PART_ALL_VISIBLE) != 0
                || ((pref.hdr.flags & SIFT_PAR_PART_L0_SLAB) == 0
                    && part_visible(s, ptr::addr_of!(pref.desc).cast()));
            let tids_unneeded =
                sr.all_visible && sr.rows.is_null() && !sr.members && !(*sr.spec).tid_range;
            sift_pg_f2_storage::storage::root::scan::par::sift_f2_scan_morsel_set_tids_unneeded(
                sr.scan,
                tids_unneeded,
            );
            let res = pg_try(|eb| {
                leaf::preaggregate::f2_scan_morsel(
                    sr.scan.cast(),
                    hdr.cast_mut().cast(),
                    u64::from(first),
                    n as c_int,
                    eb,
                )
            });
            if res.is_ok() {
                sift_f2_agg_flush_grans(s.cast());
            }
            sr.all_visible = false;
            res
        })
    }
}
pub unsafe extern "C" fn sift_rs_agg_scan_end(
    s: *mut CAggScan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let sr = &mut *s;
            let cubes = sr.emit.is_some() && sr.rows.is_null() && !spec_distinct(&*sr.spec);
            pg_try(|eb| {
                leaf::preaggregate::agg_preagg_finish(
                    sr.spec.cast_mut().cast(),
                    sr.preagg,
                    if sr.scan.is_null() {
                        ptr::null_mut()
                    } else {
                        sr.host.cast()
                    },
                    (*sr.stats).grans.saturating_sub(sr.grans0),
                    c_int::from(cubes),
                    eb,
                )
            })?;
            if sr.scan.is_null() {
                pg_try(|eb| leaf::preaggregate::f2_store_scan_close(sr.store_scan, eb))?;
            } else {
                pg_try(|eb| leaf::custom_scan::index_endscan(sr.scan.cast(), eb))?;
                sift_agg_vis_free(ptr::addr_of_mut!(sr.vis).cast());
                pg_try(|eb| leaf::preaggregate::agg_vet_end(ptr::addr_of_mut!(sr.vet).cast(), eb))?;
            }
            scan_end_impl(s)?;
            host_free_ptr(sr.leaves);
            host_free_ptr(s);
            Ok(())
        })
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
        pg_global::result(|| {
            if !(*spec).ext.is_null() && (*(*spec).ext).unnest {
                let mut run: sift_pg_f2_scope::scope::unnest::run::abi::CUnRun =
                    sift_pg_base::zero::FromZeros::new_zeroed();
                return pg_try(|eb| {
                    sift_pg_f2_scope::scope::unnest::run::sift_rs_agg_unnest_scan_rows(
                        sift_pg_f2_scope::scope::unnest::run::SiftRsAggUnnestScanRowsArgs {
                            u_ptr: (&raw mut run).cast(),
                            spec: spec.cast(),
                            rows: rows.cast(),
                            totals: totals.cast(),
                            star: star.cast(),
                            heap,
                            index,
                            keys: keys.cast(),
                            nkeys,
                            snap,
                            router: router.cast_mut().cast(),
                            stats: stats.cast(),
                            err: eb,
                        },
                    )
                });
            }
            let mut s = Box::new(<CAggScan as sift_pg_base::zero::FromZeros>::new_zeroed());
            s.spec = spec;
            s.rows = rows.cast();
            s.group = totals.cast();
            s.stats = stats;
            s.router = router.cast();
            if index.is_null() {
                pg_try(|eb| {
                    sift_r3_rs_agg_scan_table_run(
                        s.as_mut() as *mut CAggScan as *mut c_void,
                        heap,
                        quals.cast(),
                        snap,
                        ptr::null(),
                        0,
                        star.cast(),
                        next_chunk,
                        chunk_arg,
                        eb,
                    )
                })
            } else {
                scan_run(
                    s.as_mut(),
                    heap,
                    index,
                    keys.cast(),
                    nkeys,
                    snap,
                    ptr::null(),
                    0,
                    star.cast(),
                    next_chunk,
                    chunk_arg,
                )
            }
        });
    }
}
