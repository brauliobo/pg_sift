//! Rust migration of the execution half of `src/col/f2/agg/scan.c` (part 2):
//! `scan_pass`, `par_pin_win`, and `scan_run`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, HostSnap, SiftErrBuf};
use sift_f2_agg::scan::plan::SC_CUBES;
use sift_f2_agg::scan::plan::SC_PAR;
use sift_f2_agg::scan::plan::SC_PIN;
use sift_f2_agg::scan::plan::SC_PREAGG;
use sift_f2_agg::scan::plan::SC_STAT;
use sift_f2_agg::scan::plan::agg_scan_shortcuts;

use crate::common::err_failed;
use crate::scan::fetch_part::{
    sift_f2_scan_set_bridge, sift_f2_scan_set_pin_win, sift_f2_scan_set_plan,
    sift_f2_scan_set_row_mask, sift_f2_scan_set_tid_range, sift_f2_scan_skip_parts,
};
use crate::scan::fill::CAggScan;
use crate::scan::fill::pg_scan::CF2ScanRelMeta;
use crate::scan::fill::pg_scan::mcxt_cur;
use crate::scan::fill::pg_scan::pg_exec_simple;
use crate::scan::fill::pg_scan::sift_pg_scan_exec_op;
use crate::scan::fill::pg_scan::sift_pg_scan_preagg_par_open;
use crate::scan::fill::pg_scan::sift_pg_scan_prefetch_open;
use crate::scan::fill::pg_scan::sift_pg_scan_rel_meta;
use crate::scan::fill::pg_scan::sift_pg_scan_setup_op;
use crate::scan::fill::pg_scan::sift_r3_host_check_interrupts;
use crate::scan::fill::scan::attach_preagg_gran_sink;
use crate::scan::fill::scan::configure_scan_impl;
use crate::scan::fill::scan::par_part_ok_cb;
use crate::scan::fill::scan::part_whole;
use crate::scan::fill::scan::pin_begin_impl;
use crate::scan::fill::scan::setup::scan_end_impl;
use crate::scan::fill::scan::setup::scan_setup_impl;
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
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::vet::sift_agg_vet_fence;
use sift_pg_agg_plan::plan::abi::scope::CSiftScopeWeights;
use sift_pg_agg_plan::plan::group::driver::sift_agg_spec_count_only;
use sift_pg_f2_storage::storage::cube::scope::SiftScopeRouter;

unsafe fn par_pin_win(which: c_int, ptr_a: *mut c_void, err: *mut SiftErrBuf) -> *mut c_void {
    // SAFETY: op 5=par_window, 6=pinrun_window.
    unsafe {
        sift_pg_scan_preagg_par_open(
            which,
            ptr::null(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr_a,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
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
    plan: *const c_void,
    preopened: *mut c_void,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s`, `heap`, `index`, `snap` are valid.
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
                nkeys,
                err,
            )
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
                4,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
                (*s).defs.cast_mut().cast(),
                index,
                snap,
                par_part_ok_cb as *mut c_void,
                s.cast(),
                leaves.cast(),
                nleaves,
                err,
            )
        } else {
            ptr::null_mut()
        };
        return_on_error!(err);
        sift_pg_scan_exec_op(
            13,
            scan,
            keys,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            nkeys,
            err,
        );
        return_on_error!(err);
        let spec = &*(*s).spec;
        if !plan.is_null() {
            sift_f2_scan_set_plan(scan, plan);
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
                    0,
                    err,
                )
                .is_null())
            && (*s).scope_member.is_null()
            && spec.cpu_rows.is_null()
            && !spec.tid_range
        {
            let cover = sift_pg_scan_preagg_par_open(
                1,
                ptr::null(),
                ptr::addr_of_mut!(skip).cast(),
                ptr::addr_of_mut!(nskip).cast(),
                ptr::null_mut(),
                ptr::null(),
                heap,
                index,
                snap,
                (*s).preagg,
                (*s).router.cast_mut(),
                keys,
                nkeys,
                err,
            );
            return_on_error!(err);
            sift_f2_scan_set_plan(scan, cover);
        }
        sift_f2_scan_skip_parts(scan, skip, nskip);
        sift_f2_scan_set_row_mask(scan, spec.cpu_rows);
        sift_f2_scan_set_bridge(scan, bridge, ptr::null_mut(), ptr::null_mut());
        if spec.tid_range {
            sift_f2_scan_set_tid_range(scan, spec.tid_lo, spec.tid_hi);
        }
        let _ = sift_r3_rs_agg_scan_set_rows_bound(s.cast(), scan, err);
        return_on_error!(err);
        attach_preagg_gran_sink(s, scan, err);
        let eff_win = if !(*s).par.is_null() {
            par_pin_win(5, (*s).par, err)
        } else if !(*s).pin.is_null() {
            par_pin_win(6, (*s).pin, err)
        } else {
            window
        };
        sift_f2_scan_set_pin_win(scan, eff_win);
        configure_scan_impl(
            s,
            scan,
            index,
            zones,
            nzones,
            ptr::null_mut(),
            ptr::null(),
            err,
        );
        return_on_error!(err);
        sift_pg_scan_exec_op(
            15,
            scan,
            s.cast(),
            leaves.cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            nleaves,
            err,
        );
        return_on_error!(err);
        if !window.is_null() {
            sift_pg_scan_exec_op(
                12,
                window,
                ptr::addr_of_mut!((*(*s).stats).window_granules).cast(),
                ptr::addr_of_mut!((*(*s).stats).window_parts).cast(),
                ptr::addr_of_mut!((*(*s).stats).window_batches).cast(),
                ptr::null_mut(),
                0,
                err,
            );
            return_on_error!(err);
        }
        sift_f2_agg_flush_grans(s.cast());
        if !(*s).par.is_null() {
            pg_exec_simple(10, (*s).par, err);
            (*s).par = ptr::null_mut();
            return_on_error!(err);
        }
        if !(*s).pin.is_null() {
            pg_exec_simple(11, (*s).pin, err);
            (*s).pin = ptr::null_mut();
            return_on_error!(err);
        }
        pg_exec_simple(14, scan, err);
    }
}

#[allow(clippy::too_many_arguments)]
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
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s`, `heap`, `index`, `snap` are live.
    unsafe {
        let mut unit_spec: CSiftAggSpec;
        if !(*(*s).spec).scope_weights.is_null() {
            let sw = (*(*s).spec).scope_weights.cast::<CSiftScopeWeights>();
            if sift_f2_agg_unit_weights(sw.cast())
                && sift_f2_agg_has_key(keys, nkeys, (*sw).col.attno as i16)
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
                0,
                err,
            )
            .is_null();
        (*s).shortcuts = agg_scan_shortcuts(
            (*s).emit.is_some(),
            !(*s).gate.is_null(),
            !(*s).scope_member.is_null(),
            !(*s).pipe.is_null(),
            !(*s).rows.is_null(),
            !(*s).group.is_null(),
            !(*s).bq.is_null(),
            !spec.ext.is_null(),
            star_ok,
            part_whole(&*s),
            spec.tid_range,
            !spec.cpu_rows.is_null(),
            nkeys,
            !next_chunk.is_null(),
            sift_f2_agg_can_part_dict(s.cast()),
        );
        let reads = (*s).pipe.is_null()
            || sift_pg_scan_setup_op(
                10,
                star,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                err,
            )
            .is_null();
        let mut prefetched_plan = ptr::null();
        let mut preopened = ptr::null_mut();

        sift_pg_scan_exec_op(
            1,
            ptr::addr_of_mut!((*s).vet).cast(),
            heap.cast(),
            snap.cast(),
            (*s).stats.cast(),
            ptr::null_mut(),
            0,
            err,
        );
        return_on_error!(err);
        (*s).rows_rel = heap.cast();
        (*s).rows_snap = snap.cast();
        let cur_cx = mcxt_cur();
        sift_agg_vis_init(ptr::addr_of_mut!((*s).vis).cast(), cur_cx);
        if reads && next_chunk.is_null() && nkeys == 0 && spec.derived_preagg == 0 {
            sift_pg_scan_prefetch_open(
                s,
                heap,
                index,
                snap,
                nkeys,
                &mut prefetched_plan,
                &mut preopened,
                err,
            );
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
        set_router_visibility(s, (*s).router);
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
                0,
                (*s).spec.cast(),
                (*s).group,
                ptr::null_mut(),
                (*s).stats.cast(),
                meta.first,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::addr_of_mut!((*s).vet).cast(),
                ptr::addr_of_mut!((*s).vis).cast(),
                star,
                0,
                err,
            );
            return_on_error!(err);
        }
        sift_pg_scan_exec_op(
            8,
            (*s).preagg,
            heap.cast(),
            index.cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            err,
        );
        return_on_error!(err);
        if next_chunk.is_null() {
            if ((*s).shortcuts & SC_PAR) != 0 && spec.derived_preagg == 0 {
                (*s).par = sift_pg_scan_preagg_par_open(
                    2,
                    (*s).spec.cast(),
                    (*s).group,
                    (*s).rows,
                    (*s).stats.cast(),
                    meta.first,
                    ptr::null_mut(),
                    index,
                    snap,
                    par_part_ok_cb as *mut c_void,
                    s.cast(),
                    ptr::null_mut(),
                    0,
                    err,
                );
                return_on_error!(err);
            }
            if ((*s).shortcuts & SC_PIN) != 0 && (*s).par.is_null() {
                (*s).pin = pin_begin_impl(s, index, meta.first, snap, err);
                return_on_error!(err);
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
                    prefetched_plan,
                    preopened,
                    err,
                );
                return_on_error!(err);
            } else if !preopened.is_null() {
                pg_exec_simple(14, preopened, err);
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
                0,
                err,
            )
            .is_null();
            if err_failed(err) || !got {
                break;
            }
            let _ = sift_r3_host_check_interrupts(err);
            return_on_error!(err);
            (*(*s).stats).chunks += 1;
            (*(*s).stats).bridge_tids += ntids;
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
                err,
            );
            return_on_error!(err);
        }
        if !(*s).pipe.is_null() {
            sift_pg_scan_exec_op(
                6,
                star,
                (*s).pipe,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                err,
            );
            return_on_error!(err);
        }
        if !(*s).stat.is_null() {
            colstat_end_impl((*s).stat.cast());
        }
        sift_agg_vis_free(ptr::addr_of_mut!((*s).vis).cast());
        pg_exec_simple(2, ptr::addr_of_mut!((*s).vet).cast(), err);
        return_on_error!(err);
        let _ = sift_pg_scan_setup_op(
            4,
            (*s).spec.cast(),
            ptr::null(),
            (*s).preagg,
            index.cast(),
            (((*(*s).stats).grans.saturating_sub((*s).grans0)) as usize) as *mut c_void,
            c_int::from(((*s).shortcuts & SC_CUBES) != 0),
            err,
        );
        return_on_error!(err);
        scan_end_impl(s, err);
    }
}

pub(crate) unsafe fn set_router_visibility(s: *mut CAggScan, router: *const c_void) {
    if let Some(route) = unsafe { router.cast::<SiftScopeRouter>().as_ref() } {
        let sparse = sift_f2_agg::scan::router_is_sparse(route.mask.kept as u32, route.mask.n);
        unsafe { sift_agg_vis_set_sparse(ptr::addr_of_mut!((*s).vis).cast(), sparse) };
    }
}
