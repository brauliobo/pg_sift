//! Rust migration of the execution half of `src/col/f2/agg/scan.c` (part 3):
//! `sift_rs_agg_scan_{run_ext,begin,morsel,end}` and `sift_agg_scan_rows`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};

use crate::common::{err_failed, err_status, host_alloc_in, host_free_ptr};
use crate::scan::fetch_part::{
    sift_f2_scan_count_granules, sift_f2_scan_set_deferred, sift_f2_scan_set_dict_leaves,
};
use crate::scan::fill::CAggScan;
use crate::scan::fill::SIFT_VEC_ALIGN;
use crate::scan::fill::pg_scan::CF2ScanRelMeta;
use crate::scan::fill::pg_scan::mcxt_cur;
use crate::scan::fill::pg_scan::pg_exec_simple;
use crate::scan::fill::pg_scan::sift_pg_scan_exec_op;
use crate::scan::fill::pg_scan::sift_pg_scan_preagg_par_open;
use crate::scan::fill::pg_scan::sift_pg_scan_rel_meta;
use crate::scan::fill::pg_scan::sift_pg_scan_setup_op;
use crate::scan::fill::pg_scan::sift_pg_src_store_op;
use crate::scan::fill::scan::CSiftParPartRef;
use crate::scan::fill::scan::SIFT_PAR_PART_ALL_VISIBLE;
use crate::scan::fill::scan::SIFT_PAR_PART_L0_SLAB;
use crate::scan::fill::scan::attach_preagg_gran_sink;
use crate::scan::fill::scan::part_visible;
use crate::scan::fill::scan::run::scan_run;
use crate::scan::fill::scan::setup::scan_end_impl;
use crate::scan::fill::scan::setup::scan_setup_impl;
use crate::scan::fill::scan::setup::spec_distinct;
use crate::scan::fill::sift_f2_agg_dict_leaves;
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
use sift_pg_agg_exec::CSiftBatchSel;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::vet::sift_agg_vet_fence;
use sift_pg_f2_storage::storage::common::pg_rs_call;

/// Rust entrypoint for `sift_agg_scan_run_ext` (via 1-line `SIFT_RS_CALL` in `f2_agg_pg_scan.c`).
///
/// # Safety
/// All pointers must match `sift_agg_scan_run_ext`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_scan_run_ext(
    spec: *const CSiftAggSpec,
    g: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut HostSnap,
    skip: *const u64,
    nskip: c_int,
    router: *const c_void,
    stats: *mut CSiftAggScanStats,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = {
        let _f = || {
            // SAFETY: allocates zeroed `CAggScan` on heap (6.2 KB) and runs `scan_run`.
            unsafe {
                let mut s = Box::new(core::mem::zeroed::<CAggScan>());
                s.spec = spec;
                s.group = g;
                s.stats = stats;
                s.router = router;
                scan_run(
                    s.as_mut(),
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
                );
            }
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    };
    err_status(err)
}

/// Rust entrypoint for `sift_agg_scan_begin` (via 1-line `SIFT_RS_CALL` in `f2_agg_pg_scan.c`).
///
/// # Safety
/// All pointers must match `sift_agg_scan_begin`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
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
            // SAFETY: allocates aligned `CAggScan` in `CurrentMemoryContext`.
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
                sift_pg_scan_exec_op(
                    1,
                    ptr::addr_of_mut!((*s).vet).cast(),
                    heap.cast(),
                    snap.cast(),
                    stats.cast(),
                    ptr::null_mut(),
                    0,
                    err,
                );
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
                    nkeys,
                    err,
                );
                return_on_error!(err, Ok(()));
                sift_pg_scan_exec_op(
                    13,
                    (*s).scan,
                    keys,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    nkeys,
                    err,
                );
                return_on_error!(err, Ok(()));
                sift_f2_scan_set_dict_leaves((*s).scan, sift_f2_agg_dict_leaves(s));
                sift_f2_scan_set_deferred((*s).scan, true);
                sift_f2_scan_count_granules((*s).scan, ptr::addr_of_mut!((*s).grans).cast());
                let _ = sift_r3_rs_agg_scan_set_rows_bound(s.cast(), (*s).scan, err);
                return_on_error!(err, Ok(()));
                let mut nzones: c_int = 0;
                let zones = zone_tests_impl(spec, index.cast(), star, &mut nzones, stats, err);
                return_on_error!(err, Ok(()));
                scan_set_zones_impl((*s).scan, zones, nzones);
                scan_set_ext_impl((*s).scan, spec, index, err);
                return_on_error!(err, Ok(()));
                let _ = sift_r3_rs_agg_scan_set_dyn((*s).scan, spec.cast(), index, err);
                return_on_error!(err, Ok(()));
                if (*s).emit.is_some() && !(*spec).tid_range && !spec_distinct(&*spec) {
                    (*s).preagg = sift_pg_scan_preagg_par_open(
                        0,
                        spec.cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        stats.cast(),
                        meta.first,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::addr_of_mut!((*s).vet).cast(),
                        ptr::addr_of_mut!((*s).vis).cast(),
                        ptr::null_mut(),
                        0,
                        err,
                    );
                    return_on_error!(err, Ok(()));
                }
                attach_preagg_gran_sink(s, (*s).scan, err);
                *out = s;
            }
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    };
    err_status(err)
}

/// Rust entrypoint for `sift_agg_scan_morsel` (via 1-line `SIFT_RS_CALL` in `f2_agg_pg_scan.c`).
///
/// # Safety
/// All pointers must match `sift_agg_scan_morsel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_scan_morsel(
    s: *mut CAggScan,
    into: *mut c_void,
    hdr: *const c_void,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = {
        let _f = || {
            // SAFETY: `s` and `hdr` (`CSiftParPartRef`) are valid.
            unsafe {
                let pref = &*hdr.cast::<CSiftParPartRef>();
                (*s).into = into;
                if !(*s).preagg.is_null() {
                    sift_pg_scan_exec_op(
                        9,
                        (*s).preagg,
                        into,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        err,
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
                        1,
                        err,
                    );
                    let _ = sift_pg_src_store_op(
                        4,
                        (*s).store_scan,
                        false,
                        hdr.cast_mut(),
                        first,
                        n,
                        sink_fn,
                        s.cast(),
                        err,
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
                sift_pg_scan_exec_op(
                    16,
                    (*s).scan,
                    hdr.cast_mut(),
                    (first as usize) as *mut c_void,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    n as c_int,
                    err,
                );
                if !err_failed(err) {
                    sift_f2_agg_flush_grans(s.cast());
                }
                (*s).all_visible = false;
            }
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    };
    err_status(err)
}

/// Rust entrypoint for `sift_agg_scan_end` (via 1-line `SIFT_RS_CALL` in `f2_agg_pg_scan.c`).
///
/// # Safety
/// `s` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_scan_end(
    s: *mut CAggScan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = {
        let _f = || {
            // SAFETY: `s` is a valid scan allocated by `sift_rs_agg_scan_begin`.
            unsafe {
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
                        (*s).host
                    },
                    (((*(*s).stats).grans.saturating_sub((*s).grans0)) as usize) as *mut c_void,
                    c_int::from(cubes),
                    err,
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
                        ptr::null(),
                        ptr::null_mut(),
                        err,
                    );
                } else {
                    pg_exec_simple(14, (*s).scan, err);
                    if !err_failed(err) {
                        sift_agg_vis_free(ptr::addr_of_mut!((*s).vis).cast());
                        pg_exec_simple(2, ptr::addr_of_mut!((*s).vet).cast(), err);
                    }
                }
                return_on_error!(err, Ok(()));
                scan_end_impl(s, err);
                return_on_error!(err, Ok(()));
                host_free_ptr((*s).leaves);
                host_free_ptr(s);
            }
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    };
    err_status(err)
}

/// Direct C-ABI export of `sift_agg_scan_rows` (called by `col/f2/store/ops_ext.c`).
///
/// # Safety
/// All pointers must match `sift_agg_scan_rows` in `col/f2/agg/ffi.h`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_scan_rows(
    spec: *const CSiftAggSpec,
    rows: *mut c_void,
    totals: *mut c_void,
    star: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    quals: *const c_void,
    snap: *mut HostSnap,
    router: *const c_void,
    stats: *mut CSiftAggScanStats,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    _keep: *mut c_void,
) {
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            if !(*spec).ext.is_null() && (*(*spec).ext).unnest {
                let _ = sift_pg_scan_preagg_par_open(
                    7,
                    spec.cast(),
                    totals,
                    rows,
                    stats.cast(),
                    ptr::null(),
                    heap,
                    index,
                    snap,
                    star,
                    keys,
                    router.cast_mut(),
                    nkeys,
                    eb,
                );
                return err_status(eb);
            }
            let mut s = Box::new(core::mem::zeroed::<CAggScan>());
            s.spec = spec;
            s.rows = rows;
            s.group = totals;
            s.stats = stats;
            s.router = router;
            if index.is_null() {
                let _ = sift_r3_rs_agg_scan_table_run(
                    s.as_mut() as *mut CAggScan as *mut c_void,
                    heap,
                    quals.cast(),
                    snap,
                    ptr::null(),
                    0,
                    star,
                    next_chunk,
                    chunk_arg,
                    eb,
                );
            } else {
                scan_run(
                    s.as_mut(),
                    heap,
                    index,
                    keys,
                    nkeys,
                    snap,
                    ptr::null(),
                    0,
                    star,
                    next_chunk,
                    chunk_arg,
                    eb,
                );
            }
            err_status(eb)
        });
    }
}
