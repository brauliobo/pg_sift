//! Direct Rust implementations of `sift_cb_scan_op` sub-ops using `CSiftAggStateTail`,
//! moving non-leaf scan/star/group/par/col-scan orchestration out of `agg_exec_pg_e.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;

use crate::agg::exec::abi::core_args::SiftCoreBArgs;
use crate::agg::exec::abi::pg_leaves::{
    c_try, fast, invariant_check, mcxt_alloc, mcxt_alloc_aligned, mcxt_cur, mcxt_switch, p_u64,
    u64_p,
};
use crate::agg::exec::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::agg::exec::abi::state::agg_state_tail;
use crate::agg::exec::gpu::query_api::sift_agg_gpu_agg;
use crate::agg::exec::group::abi::CSiftAggGroup;
use crate::agg::exec::group::summary::sift_agg_group_set_budget;
use crate::agg::exec::par::node::{sift_agg_par_node_attached, sift_agg_par_node_set_alone};
use crate::agg::exec::par::node_exec::{
    sift_agg_par_node_initialize, sift_agg_par_node_reinitialize, sift_agg_par_node_shutdown,
    sift_agg_par_node_worker,
};
use crate::agg::exec::scan::exec::{SSO_DONE, SSO_SCAN};
use crate::agg_core::plan::qual_exports::{
    sift_agg_bq_open, sift_agg_qual_eval_null_test, sift_agg_qual_optional_param,
};
use crate::agg_core::plan::star_run_exports::sift_agg_star_open_deferred;
use crate::agg_plan_ffi::scope_route_host_rt::{
    sift_agg_scope_route_bind_star, sift_agg_scope_route_clear_star,
};
use crate::agg_plan_pl_rest_ffi::path_build::sift_agg_explain_index;
use crate::f2::preagg::api::build_read::bms_copy;
use crate::ile_ffi::keys_src::sift_agg_source_enter;
use crate::ile_ffi::periodic_text::{sift_agg_text_chunk, sift_agg_text_close, sift_agg_text_open};
use crate::ile_ffi::safety::agg_planned_qual_may_raise;
use crate::ile_ffi::util::sift_agg_rel_open;
use crate::pg::externs::bms_free;
use crate::r3_ajsp_ffi::s1_star_host::{sift_agg_star_passes, sift_agg_star_shared};
use crate::r3_apv_ffi::core_a::node_cb::exec_agg_bind_params;
use crate::sys::crt::host_cb::sift_agg_pg_host_op;
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::abi::pg_sys::{ExecShutdownNode, ExplainPropertyUInteger, bms_add_member},
    pg::externs::MemoryContextReset,
};
use crate::{
    agg::plan::pb::exports::part2::sift_agg_star_scan_keys,
    agg_core::plan::star_run_exports::{
        sift_agg_star_close, sift_agg_star_one_pass, sift_agg_star_open,
    },
    r3_apv_ffi::core_a::group_node::{
        sift_agg_group_finish, sift_agg_group_free, sift_agg_group_next,
    },
    sys::crt::host::runtime_ext::sift_mem_allocset_create,
};

#[inline]
unsafe fn css_info(css: *mut c_void) -> [u64; 9] {
    let mut info = [0u64; 9];
    let _ = fast(18, p_u64(css), p_u64(info.as_mut_ptr()), 0);
    info
}

#[inline]
unsafe fn slot_desc(slot: *mut c_void) -> *mut c_void {
    let mut info = [0u64; 4];
    let _ = fast(17, p_u64(slot), p_u64(info.as_mut_ptr()), 0);
    u64_p(info[2])
}

#[inline]
pub(crate) fn try_cb_scan_state(op: u32, a: &mut SiftCoreBArgs) -> Option<Result<(), SiftError>> {
    match op {
        10 => Some((|| unsafe {
            let st = agg_state_tail(a.p0);
            let sp = &*st.spec;
            if sp.text_indexoid != 0 {
                let info = css_info(a.p0);
                let snap = u64_p::<c_void>(info[6]);
                let heap = (*st.sources).heap;
                a.p1 = c_try(|| sift_agg_text_open(st.spec.cast(), heap, snap, mcxt_cur().cast()))?;
            } else {
                a.p1 = ptr::null_mut();
            }
            Ok(())
        })()),
        12 => Some(unsafe {
            let st = agg_state_tail(a.p0);
            let star = st.star;
            c_try(|| {
                st.star_passes = sift_agg_star_passes(star.cast());
                st.star_shared = sift_agg_star_shared(star.cast());
                sift_agg_star_close(star.cast());
            })
        }),
        13 => Some((|| unsafe {
            let st = agg_state_tail(a.p0);
            let mut pass = *st.sources.add(a.i0 as usize);
            pass.spec = a.p1.cast();
            if !st.star.is_null() && !pass.index.is_null() {
                let in_max = (*(*pass.ops).zone).in_keys_max;
                let nk_in = if a.b0 { 0 } else { pass.nkeys };
                pass.keys = c_try(|| {
                    sift_agg_star_scan_keys(
                        st.star,
                        pass.index,
                        pass.keys,
                        nk_in,
                        in_max,
                        (&raw mut pass.nkeys).cast(),
                    )
                })?;
            } else if a.b0 {
                pass.nkeys = 0;
            }
            if a.b0 {
                let f: unsafe extern "C" fn(
                    *const CSiftAggSpec,
                    *mut CSiftAggGroup,
                    *mut c_void,
                    *mut c_void,
                    *mut c_void,
                    c_int,
                    *mut c_void,
                    *const c_void,
                    *mut CSiftAggScanStats,
                    *mut c_void,
                ) = crate::agg::exec::abi::pg_leaves::fn_ptr((*(*pass.ops).jsonb).unnest_run);
                let snap = a.p2;
                c_try(|| {
                    f(
                        pass.spec,
                        st.group,
                        pass.heap,
                        pass.index,
                        pass.keys,
                        pass.nkeys,
                        snap,
                        pass.router,
                        &raw mut st.stats,
                        st.star,
                    );
                })?;
            } else {
                let text = if (*st.spec).text_indexoid != 0 {
                    let snap = u64_p::<c_void>(css_info(a.p0)[6]);
                    c_try(|| {
                        sift_agg_text_open(
                            st.spec.cast(),
                            (*st.sources).heap,
                            snap,
                            mcxt_cur().cast(),
                        )
                    })?
                } else {
                    ptr::null_mut()
                };
                let chunk_fn: *const c_void = if text.is_null() {
                    ptr::null()
                } else {
                    sift_agg_text_chunk as *const () as *const c_void
                };
                let snap = a.p2;
                let res = c_try(|| {
                    if pass.index.is_null() {
                        let f: unsafe extern "C" fn(
                            *const CSiftAggSpec,
                            *mut CSiftAggGroup,
                            *mut c_void,
                            *mut c_void,
                            *mut c_void,
                            *const u64,
                            c_int,
                            *mut CSiftAggScanStats,
                            *mut c_void,
                            *const c_void,
                            *mut c_void,
                        ) = crate::agg::exec::abi::pg_leaves::fn_ptr(
                            (*(*pass.ops).zone).scan_table,
                        );
                        f(
                            pass.spec,
                            st.group,
                            pass.heap,
                            pass.quals,
                            snap,
                            st.gpu.skip,
                            st.gpu.nskip,
                            &raw mut st.stats,
                            st.star,
                            chunk_fn,
                            text,
                        );
                    } else {
                        let f: unsafe extern "C" fn(
                            *const CSiftAggSpec,
                            *mut CSiftAggGroup,
                            *mut c_void,
                            *mut c_void,
                            *mut c_void,
                            c_int,
                            *mut c_void,
                            *const u64,
                            c_int,
                            *const c_void,
                            *mut CSiftAggScanStats,
                            *mut c_void,
                            *const c_void,
                            *mut c_void,
                        ) = crate::agg::exec::abi::pg_leaves::fn_ptr((*(*pass.ops).zone).scan_run);
                        f(
                            pass.spec,
                            st.group,
                            pass.heap,
                            pass.index,
                            pass.keys,
                            pass.nkeys,
                            snap,
                            st.gpu.skip,
                            st.gpu.nskip,
                            pass.router,
                            &raw mut st.stats,
                            st.star,
                            chunk_fn,
                            text,
                        );
                    }
                });
                if !text.is_null() {
                    let _ = c_try(|| sift_agg_text_close(text));
                }
                res?;
            }
            Ok(())
        })()),
        14 => Some((|| unsafe {
            let st = agg_state_tail(a.p0);
            let src = &*st.sources.add(a.i0 as usize);
            if !a.b0 {
                let mut paths = ptr::null_mut();
                let n = a.i1 as usize;
                let ids = a.p1.cast::<c_int>();
                for i in 0..n {
                    paths = c_try(|| bms_add_member(paths, *ids.add(i)))?;
                }
                let f: unsafe extern "C" fn(*mut c_void, bool, *const c_void, f64) -> bool =
                    crate::agg::exec::abi::pg_leaves::fn_ptr(
                        (*(*src.ops).jsonb).float8_paths_bounded,
                    );
                let rel = if src.index.is_null() {
                    src.heap
                } else {
                    src.index
                };
                let is_tbl = src.index.is_null();
                let res = c_try(|| f(rel, is_tbl, paths, f64::from_bits(0x58F0_0000_0000_0000)));
                let _ = c_try(|| bms_free(paths));
                a.b0 = res?;
            } else {
                let cx = c_try(|| {
                    sift_mem_allocset_create(mcxt_cur().cast(), c"sift avg bounds".as_ptr())
                })?;
                let old = mcxt_switch(cx.cast());
                let res = (|| -> Result<(), SiftError> {
                    let mut stats: CSiftAggScanStats = core::mem::zeroed();
                    let g = c_try(|| {
                        crate::r3_apv_ffi::core_a::group_node::sift_agg_group_new(
                            a.p1.cast(),
                            cx.cast(),
                            ptr::null_mut(),
                        )
                    })?
                    .cast::<CSiftAggGroup>();
                    let n = a.i1 as usize;
                    let vals = mcxt_alloc(cx.cast(), n * size_of::<u64>())?.cast::<u64>();
                    let snap = a.p2;
                    let res_scan = c_try(|| {
                        if src.index.is_null() {
                            let f: unsafe extern "C" fn(
                                *const CSiftAggSpec,
                                *mut CSiftAggGroup,
                                *mut c_void,
                                *mut c_void,
                                *mut c_void,
                                *const u64,
                                c_int,
                                *mut CSiftAggScanStats,
                                *mut c_void,
                                *const c_void,
                                *mut c_void,
                            ) = crate::agg::exec::abi::pg_leaves::fn_ptr(
                                (*(*src.ops).zone).scan_table,
                            );
                            f(
                                a.p1.cast(),
                                g,
                                src.heap,
                                src.quals,
                                snap,
                                ptr::null(),
                                0,
                                &raw mut stats,
                                ptr::null_mut(),
                                ptr::null(),
                                ptr::null_mut(),
                            );
                        } else {
                            let f: unsafe extern "C" fn(
                                *const CSiftAggSpec,
                                *mut CSiftAggGroup,
                                *mut c_void,
                                *mut c_void,
                                *mut c_void,
                                c_int,
                                *mut c_void,
                                *const u64,
                                c_int,
                                *const c_void,
                                *mut CSiftAggScanStats,
                                *mut c_void,
                                *const c_void,
                                *mut c_void,
                            ) = crate::agg::exec::abi::pg_leaves::fn_ptr(
                                (*(*src.ops).zone).scan_run,
                            );
                            f(
                                a.p1.cast(),
                                g,
                                src.heap,
                                src.index,
                                src.keys,
                                src.nkeys,
                                snap,
                                ptr::null(),
                                0,
                                src.router,
                                &raw mut stats,
                                ptr::null_mut(),
                                ptr::null(),
                                ptr::null_mut(),
                            );
                        }
                        sift_agg_group_finish(g);
                    });
                    if let Err(e) = res_scan {
                        let _ = c_try(|| sift_agg_group_free(g));
                        return Err(e);
                    }
                    let got = c_try(|| sift_agg_group_next(g, vals.cast(), a.p3.cast()))?;
                    if !got {
                        let _ = c_try(|| sift_agg_group_free(g));
                        return invariant_check(false, "the average bounds have no row");
                    }
                    let nulls = a.p3.cast::<bool>();
                    let outs = a.p4.cast::<f64>();
                    for j in 0..n {
                        *outs.add(j) = if *nulls.add(j) {
                            0.0
                        } else {
                            f64::from_bits(*vals.add(j))
                        };
                    }
                    let _ = c_try(|| sift_agg_group_free(g));
                    Ok(())
                })();
                mcxt_switch(old);
                let _ = c_try(|| MemoryContextDelete(cx.cast()));
                res?;
            }
            Ok(())
        })()),
        16 => Some(unsafe {
            let st = agg_state_tail(a.p0);
            if a.b0 {
                st.path_avgs_unsafe = a.b1;
                st.path_avgs_checked = true;
            } else {
                a.p1 = st.star;
                a.p2 = st.gcx.cast();
                a.i0 = i64::from(st.nsources);
                a.i1 = i64::from(st.path_avgs);
                a.u0 = u64::from(!st.sources.is_null());
                a.b0 = st.path_avgs_checked;
                a.b1 = st.path_avgs_unsafe;
                a.p0 = st.spec.cast();
            }
            Ok(())
        }),
        19 => Some((|| unsafe {
            let st = agg_state_tail(a.p0);
            if a.b0 {
                let res =
                    c_try(|| sift_agg_star_open(st.star.cast(), a.u0 as u32, st.nsources as u32))?;
                a.i0 = i64::from(res);
            } else {
                let pass0 = if st.star_preopened {
                    st.star_preopened = false;
                    SSO_SCAN as c_int
                } else if (a.i0 as c_int) >= 0 {
                    let nsrc = if !st.sources.is_null() {
                        st.nsources
                    } else {
                        1
                    };
                    c_try(|| {
                        sift_agg_star_open_deferred(st.star.cast(), nsrc as u32, a.i0 as c_int)
                            as c_int
                    })?
                } else {
                    c_try(|| sift_agg_star_open(st.star.cast(), 0, st.nsources as u32))? as c_int
                };
                if pass0 == SSO_SCAN as c_int {
                    let qcx = u64_p::<c_void>(css_info(a.p0)[5]);
                    c_try(|| {
                        sift_agg_scope_route_bind_star(
                            st.spec.cast(),
                            st.sources.cast(),
                            st.nsources,
                            st.star,
                            a.p1,
                            qcx,
                        );
                    })?;
                } else {
                    c_try(|| {
                        sift_agg_scope_route_clear_star(
                            st.spec.cast(),
                            st.sources.cast(),
                            st.nsources,
                        );
                    })?;
                }
                let mp = pass0 != SSO_DONE as c_int
                    && !c_try(|| sift_agg_star_one_pass(st.star.cast()))?;
                a.b0 = mp;
                st.star_multipass |= mp;
                a.i0 = i64::from(pass0);
            }
            Ok(())
        })()),
        21 => Some((|| unsafe {
            let st = agg_state_tail(a.p0);
            let sp = &*a.p1.cast::<CSiftAggSpec>();
            let info = css_info(a.p0);
            let desc = slot_desc(u64_p(info[1]));
            if sp.nparts == 0 && sp.ext.is_null() && sp.text_indexoid == 0 {
                let mut ca = crate::r3_apv_ffi::core_a::CoreAArgs::default();
                ca.p[0] = a.p0;
                crate::r3_apv_ffi::core_a::ca_op(35, &mut ca)?;
                let has_qual = !ca.p[6].is_null();
                let plan_rows = crate::agg::exec::abi::pg_leaves::node_fields(15, ca.p[1])
                    .map_or(0.0, |r| f64::from_bits(r[5]));
                let s0 = &*st.sources;
                st.group = c_try(|| {
                    sift_agg_gpu_agg(
                        a.p1.cast(),
                        s0.heap,
                        s0.index,
                        a.p2,
                        plan_rows,
                        has_qual,
                        st.gcx,
                        desc,
                        &raw mut st.gpu,
                    )
                })?
                .cast();
            }
            if sp.part_finish {
                st.pcx = c_try(|| {
                    sift_mem_allocset_create(st.gcx.cast(), c"sift agg partition groups".as_ptr())
                })?
                .cast();
            }
            if st.group.is_null() {
                let cx = if sp.part_finish { st.pcx } else { st.gcx };
                st.group = c_try(|| {
                    crate::r3_apv_ffi::core_a::group_node::sift_agg_group_new(
                        a.p1.cast(),
                        cx.cast(),
                        desc,
                    )
                })?
                .cast();
            }
            c_try(|| sift_agg_group_set_budget(st.group.cast(), st.exec_budget))?;
            a.b0 = st.gpu.nskip > 0 || !st.gpu.cpu_rows.is_null();
            Ok(())
        })()),
        22 => Some((|| unsafe {
            let st = agg_state_tail(a.p0);
            let desc = slot_desc(u64_p(css_info(a.p0)[1]));
            a.b0 = c_try(|| {
                crate::agg::exec::sweep::exec::sift_agg_dist_sweep(
                    (&raw mut st.group).cast(),
                    st.gcx,
                    st.spec,
                    st.sources,
                    st.nsources,
                    a.p1,
                    &raw mut st.stats,
                    desc,
                )
            })?;
            Ok(())
        })()),
        23 => Some(unsafe {
            let st = agg_state_tail(a.p0);
            let res = c_try(|| sift_agg_group_finish(st.group));
            if res.is_ok() && a.b0 {
                mcxt_switch(a.p1.cast());
            }
            res
        }),
        24 => Some((|| unsafe {
            let st = agg_state_tail(a.p0);
            let next_ok = (*st.spec).part_finish && {
                st.part_at += 1;
                st.part_at < st.nsources
            };
            a.b0 = next_ok;
            if next_ok {
                let info = css_info(a.p0);
                let desc = slot_desc(u64_p(info[1]));
                a.p2 = mcxt_switch(st.rcx).cast();
                c_try(|| {
                    sift_agg_group_free(st.group);
                    MemoryContextReset(st.pcx.cast());
                })?;
                st.group = c_try(|| {
                    crate::r3_apv_ffi::core_a::group_node::sift_agg_group_new(
                        st.spec.cast(),
                        st.pcx.cast(),
                        desc,
                    )
                })?
                .cast();
                c_try(|| sift_agg_group_set_budget(st.group.cast(), st.exec_budget))?;
                a.i0 = i64::from(st.part_at);
                a.p1 = u64_p(info[6]);
            }
            Ok(())
        })()),
        25 if a.u0 != 2 => Some((|| unsafe {
            let st = agg_state_tail(a.p0);
            if a.u0 == 1 {
                if !st.source_entered {
                    st.source_entered = true;
                    let mut es_info = [0u64; 2];
                    let _ = fast(24, p_u64(a.p1), p_u64(es_info.as_mut_ptr()), 0);
                    let snap = u64_p::<c_void>(es_info[0]);
                    for k in 0..(st.nsources as usize) {
                        let s = &*st.sources.add(k);
                        let (rel, is_tbl) = if !s.index.is_null() {
                            (s.index, false)
                        } else {
                            (s.heap, true)
                        };
                        c_try(|| sift_agg_source_enter(rel, is_tbl, snap))?;
                    }
                }
            } else {
                if !st.par.is_null() {
                    c_try(|| {
                        sift_agg_par_node_shutdown(st.par.cast());
                    })?;
                }
                if !st.pg_fallback.is_null() {
                    c_try(|| ExecShutdownNode(st.pg_fallback))?;
                }
            }
            Ok(())
        })()),
        27 => Some((|| unsafe {
            let st = agg_state_tail(a.p0);
            match a.u0 {
                4 => {
                    a.b0 = st.path_avgs != 0;
                    if a.b0 {
                        st.path_avgs_checked = false;
                        a.p1 = u64_p(css_info(a.p0)[6]);
                    }
                }
                5 => {
                    c_try(|| {
                        sift_agg_par_node_set_alone(st.par.cast(), a.b0);
                    })?;
                }
                u => {
                    c_try(|| {
                        if u == 1 {
                            sift_agg_par_node_initialize(st.par.cast(), a.p1, a.p2);
                        } else if u == 2 {
                            exec_agg_bind_params(a.p0);
                            sift_agg_par_node_reinitialize(st.par.cast(), a.p1, a.p2);
                        } else {
                            exec_agg_bind_params(a.p0);
                            sift_agg_par_node_worker(st.par.cast(), a.p2);
                        }
                        if !st.par.is_null() && sift_agg_par_node_attached(st.par.cast()) {
                            crate::plan_pg_ffi::plan_fuse_scope::sift_agg_fuse_detach(
                                &raw mut st.arm,
                            );
                        }
                    })?;
                }
            }
            Ok(())
        })()),
        29 => Some(unsafe {
            let st = agg_state_tail(a.p0);
            let src = &*st.sources.add(a.i0 as usize);
            let info = css_info(a.p0);
            a.u0 = info[2];
            a.u1 = p_u64(st.group);
            a.u2 = p_u64(&raw mut st.stats);
            a.b0 = !(*st.spec).ext.is_null() && (*(*st.spec).ext).unnest;
            a.b1 = (*src.ops).zone.is_null();
            a.p1 = st.gpu.cpu_rows.cast_mut().cast();
            a.p2 = src.ops.cast_mut().cast();
            a.p3 = src.heap;
            a.p4 = src.index;
            a.p0 = src.spec.cast_mut().cast();
            Ok(())
        }),
        48 if a.b0 => Some({
            let _ = fast(16, p_u64(a.p0), 1, p_u64(a.p1));
            Ok(())
        }),
        49 if a.b0 => Some((|| unsafe {
            let cx = u64_p::<sift_abi::HostMemCtx>(a.u1);
            let estate = u64_p::<c_void>(css_info(a.p0)[2]);
            let in_ptr = a.p1;
            let rel =
                c_try(|| sift_agg_rel_open(estate, in_ptr.cast(), a.p2.cast(), false))?.cast();
            let bs = if !a.p3.is_null() {
                mcxt_alloc_aligned(
                    cx,
                    size_of::<crate::agg::exec::abi::vec::CSiftBatchSel>(),
                    64,
                    true,
                )?
            } else {
                ptr::null_mut()
            };
            let bq = if !a.p3.is_null() {
                c_try(|| {
                    sift_agg_bq_open(
                        cx.cast(),
                        a.p3,
                        in_ptr,
                        u64_p(a.u0),
                        a.p4,
                        ptr::null(),
                        false,
                    )
                })?
            } else {
                ptr::null_mut()
            };
            a.p0 = rel;
            a.p1 = bs;
            a.p2 = bq;
            Ok(())
        })()),
        50 if a.u0 == 0 => Some({
            a.p1 = u64_p(fast(16, p_u64(a.p0), 0, 0));
            Ok(())
        }),
        51 if a.u0 != 1 => Some((|| unsafe {
            let es = a.p0;
            c_try(|| sift_agg_explain_index(es, a.u1 as u32, false))?;
            let flags = fast(19, p_u64(es), 0, 0);
            if (flags & 2) != 0 && a.b0 {
                c_try(|| {
                    ExplainPropertyUInteger(
                        c"Rows Reread From Heap".as_ptr(),
                        ptr::null(),
                        a.u2,
                        es,
                    );
                })?;
            }
            Ok(())
        })()),
        _ => None,
    }
}

#[inline]
pub(crate) fn try_cb_prune_extra(op: u32, a: &mut SiftCoreBArgs) -> Option<Result<(), SiftError>> {
    match op {
        5 => Some((|| unsafe {
            unsafe extern "C" {
                fn list_make1_impl(t: c_int, d: *mut c_void) -> *mut c_void;
            }
            let ri = crate::agg::exec::abi::pg_leaves::list_nth_ptr(a.p1, a.i0 as c_int);
            let rf = crate::agg::exec::abi::pg_leaves::node_fields(13, ri)?;
            let pseudo = rf[0] != 0;
            let cl = u64_p::<c_void>(rf[1]);
            let mut guard = ptr::null_mut();
            if !pseudo && c_try(|| agg_planned_qual_may_raise(a.p0, cl))? {
                a.i0 = 1;
            } else {
                let other = c_try(|| sift_agg_qual_optional_param(cl, &raw mut guard))?;
                if other.is_null() {
                    a.i0 = 0;
                } else {
                    a.i0 = 2;
                    a.p0 = c_try(|| crate::agg::exec::abi::pg_sys::copyObjectImpl(guard))?;
                    let mut tag_out = [0u64; 4];
                    let _ = crate::guard::host_try(|eb| {
                        sift_agg_pg_host_op(9, p_u64(other), 0, 0, tag_out.as_mut_ptr(), eb)
                    })?;
                    #[repr(C)]
                    struct CBoolExpr {
                        _tag: c_int,
                        boolop: c_int,
                        args: *mut c_void,
                    }
                    let is_and = tag_out[0] == 6 && (*other.cast::<CBoolExpr>()).boolop == 0;
                    a.p1 = if is_and {
                        (*other.cast::<CBoolExpr>()).args
                    } else {
                        c_try(|| list_make1_impl(1, other))?
                    };
                }
            }
            Ok(())
        })()),
        13 => Some((|| unsafe {
            #[repr(C)]
            struct CPruneKeepCx {
                prune_cxt: *mut sift_abi::HostMemCtx,
                scratch: *mut sift_abi::HostMemCtx,
                old: *mut sift_abi::HostMemCtx,
                slot: *mut c_void,
                values: *mut c_void,
                nulls: *mut c_void,
                n: c_int,
                keep: *mut c_void,
            }
            let kc = &*a.p0.cast::<CPruneKeepCx>();
            mcxt_switch(kc.old);
            let res = if a.b0 {
                c_try(|| bms_copy(kc.keep))?
            } else {
                ptr::null_mut()
            };
            c_try(|| MemoryContextDelete(kc.prune_cxt.cast()))?;
            a.p0 = res;
            Ok(())
        })()),
        15 => Some((|| unsafe {
            let opt = crate::agg::exec::abi::pg_leaves::list_nth_ptr(a.p0, a.i0 as c_int);
            let mut css_i = [0u64; 9];
            let _ = fast(18, p_u64(a.p1), p_u64(css_i.as_mut_ptr()), 0);
            let params = u64_p::<c_void>(css_i[7]);
            let mut guard = false;
            let nt = crate::agg::exec::abi::pg_leaves::list_nth_ptr(opt, 0);
            a.b0 = c_try(|| sift_agg_qual_eval_null_test(nt, params, &raw mut guard))? && !guard;
            a.p0 = crate::agg::exec::abi::pg_leaves::list_nth_ptr(opt, 1);
            a.p1 = crate::agg::exec::abi::pg_leaves::list_nth_ptr(opt, 2);
            a.p2 = crate::agg::exec::abi::pg_leaves::list_nth_ptr(opt, 3);
            Ok(())
        })()),
        _ => None,
    }
}
