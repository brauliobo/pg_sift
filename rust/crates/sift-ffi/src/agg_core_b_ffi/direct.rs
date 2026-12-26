//! Direct Rust-to-Rust and `c_try`-guarded PG-exported implementations of
//! `cb_core`, `cb_explain`, `cb_pipe`, `cb_prune`, `cb_scan`, `cb_sql_stream`, and `cb_two`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_host::SiftError;

use super::SiftCoreBArgs;
use crate::abi::consts::SIFT_AGG_BQ_RELID;
use crate::agg_exec_f2_ffi::CSiftVec;
use crate::agg_pwt_ffi::abi::{CSiftStoreOps, CSiftTournOps};
use crate::agg_pwt_ffi::pg_leaves::{
    c_try, list_len, list_nth_ptr, mcxt_alloc0, mcxt_cur, mcxt_switch, node_fields,
};
use crate::agg_pwt_ffi::pg_sys::{
    ExplainPropertyInteger, ExplainPropertyList, ExplainPropertyText, ExplainPropertyUInteger,
    FunctionCall2Coll, MemoryContextDelete, bms_is_member, float_overflow_error, lappend, pstrdup,
};
use crate::agg_pwt_ffi::sift_externs::sift_mem_allocset_create;
use crate::agg1_exec_ffi::abi::CSiftAggVexpr;
use crate::bm25::pg_b::pg_syms::{InitMaterializedSRF, get_atttypetypmodcoll};
use crate::pg::externs::get_rel_name;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::group_abi::CSiftRadixShape;
use crate::r3_aex_ffi::win_partsort::CSiftAggSource;
use crate::r3_apv_ffi::vexpr_plan_ffi::{
    CSiftAggInput, sift_agg_input_bind, sift_agg_input_init_rel, sift_agg_input_init_table,
    sift_agg_vexpr_quals,
};

unsafe extern "C" {
    fn get_collation_name(oid: u32) -> *mut c_char;
    fn bms_int_members(a: *mut c_void, b: *const c_void) -> *mut c_void;
    fn pull_varattnos(node: *const c_void, varno: u32, varattnos: *mut *mut c_void);
    fn list_make4_impl(
        t: c_int,
        d1: *mut c_void,
        d2: *mut c_void,
        d3: *mut c_void,
        d4: *mut c_void,
    ) -> *mut c_void;
    fn float_underflow_error() -> !;
    fn float_zero_divide_error() -> !;
    pub(super) fn sift_cb_raise_ed(ed: *mut c_void, rethrow: bool) -> !;
    fn sift_datebin_raise(st: u32);
}

#[inline]
unsafe fn commit_arm_fold(st: *mut c_void, afold: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let tail = crate::r3_aex_ffi::two_abi::state_tail(st);
        let cells = crate::r3_aex_ffi::two_fold::sift_two_fold_cells(afold.cast());
        let g = c_try(|| crate::r3_aex_ffi::c_api::sift_two_fold_finish(afold.cast()))?;
        tail.cells += cells;
        *tail.arm_groups.add(tail.n_arm_groups as usize) = g;
        tail.n_arm_groups += 1;
        Ok(())
    }
}

const CB_ERR_FOVF: u64 = 1;
const CB_ERR_FUNF: u64 = 2;
const CB_ERR_FDIV0: u64 = 3;
const T_LIST: c_int = 1;

#[repr(C)]
struct CSiftRecMergeHead {
    shape: *const CSiftRadixShape,
}

#[repr(C)]
struct CRecAct {
    action: u32,
    has_merge: bool,
    slot: *mut c_void,
    dst_ext: *mut u8,
    src_ext: *const u8,
    src_slot: crate::flip5_agg_exec::CSiftAggSlot64,
}

#[repr(C)]
struct CPruneInfoHead {
    _type: c_int,
    prune_infos: *mut c_void,
}

#[inline]
pub(super) fn try_cb_core(op: u32, a: &mut SiftCoreBArgs) -> Option<Result<(), SiftError>> {
    match op {
        3 => Some(unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64) =
                crate::agg_pwt_ffi::pg_leaves::fn_ptr(a.p0);
            let p1 = a.p1;
            let u0 = a.u0;
            c_try(|| f(p1, u0))
        }),
        4 => Some(unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u32, u64) =
                crate::agg_pwt_ffi::pg_leaves::fn_ptr(a.p0);
            let p1 = a.p1;
            let u0 = a.u0 as u32;
            let u1 = a.u1;
            c_try(|| f(p1, u0, u1))
        }),
        5 => Some(unsafe {
            let f: unsafe extern "C" fn(*mut c_void, *mut c_void, u32) =
                crate::agg_pwt_ffi::pg_leaves::fn_ptr(a.p0);
            let p1 = a.p1;
            let p2 = a.p2;
            let u0 = a.u0 as u32;
            c_try(|| f(p1, p2, u0))
        }),
        6 => Some(unsafe {
            let ops = &*a.p0.cast::<CSiftTournOps>();
            let f_opt = match a.u0 {
                1 => ops.expand,
                2 => ops.frontier_next,
                _ => ops.scan,
            };
            let (p1, p2, p3) = (a.p1, a.p2, a.p3);
            c_try(|| {
                if let Some(f) = f_opt {
                    f(p1, p2, p3);
                }
            })
        }),
        8 => Some((|| unsafe {
            if a.u1 == 1 {
                a.b0 = crate::agg_pwt_ffi::inline_helpers::sift_collate_is_c(a.u0 as u32);
                Ok(())
            } else {
                a.p0 = c_try(|| get_collation_name(a.u0 as u32))?.cast();
                Ok(())
            }
        })()),
        9 => Some(unsafe {
            let (p0, p1, u0, b0) = (a.p0, a.p1, a.u0 as u32, a.b0);
            c_try(|| {
                if b0 {
                    crate::r3_apv_ffi::core_a::ht_pg::sift_gspill_put_bucket_ht(p0, u0, p1.cast());
                } else {
                    crate::r3_apv_ffi::core_a::ht_pg::sift_gspill_put_ht(p0, p1.cast());
                }
            })
        }),
        10 => Some(unsafe {
            let u0 = a.u0;
            let (p0, p1, p2, p3, p4) = (a.p0, a.p1, a.p2, a.p3, a.p4);
            let (u1, u2) = (a.u1, a.u2 as u32);
            c_try(|| match u0 {
                1 => {
                    let sh = &*p0.cast::<CSiftRadixShape>();
                    let f: unsafe extern "C" fn(
                        *const c_void,
                        *mut c_void,
                        *mut c_void,
                        *const c_void,
                        *mut c_void,
                    ) = crate::agg_pwt_ffi::pg_leaves::fn_ptr(sh.flush);
                    f(p0, p1, p2, p3, p4);
                }
                2 => {
                    let f: unsafe extern "C" fn(*mut c_void, u64, *const c_void, u32) =
                        crate::agg_pwt_ffi::pg_leaves::fn_ptr(p0);
                    f(p1, u1, p2, u2);
                }
                3 => {
                    let sh = &*(*p0.cast::<CSiftRecMergeHead>()).shape;
                    let act = &*p1.cast::<CRecAct>();
                    let f: unsafe extern "C" fn(*const CSiftRadixShape, *mut c_void, *mut u8) =
                        crate::agg_pwt_ffi::pg_leaves::fn_ptr(sh.init);
                    f(sh, act.slot, act.dst_ext);
                }
                4 => {
                    let sh = &*(*p0.cast::<CSiftRecMergeHead>()).shape;
                    let act = &*p1.cast::<CRecAct>();
                    let f: unsafe extern "C" fn(
                        *const CSiftRadixShape,
                        *mut c_void,
                        *mut u8,
                        *const crate::flip5_agg_exec::CSiftAggSlot64,
                        *const u8,
                    ) = crate::agg_pwt_ffi::pg_leaves::fn_ptr(sh.merge);
                    f(
                        sh,
                        act.slot,
                        act.dst_ext,
                        &raw const act.src_slot,
                        act.src_ext,
                    );
                }
                _ => {
                    let sh = &*(*p0.cast::<CSiftRecMergeHead>()).shape;
                    let f: unsafe extern "C" fn(
                        *const CSiftRadixShape,
                        *mut c_void,
                        *const c_void,
                    ) = crate::agg_pwt_ffi::pg_leaves::fn_ptr(sh.merge_rec);
                    f(sh, p0, p2);
                }
            })
        }),
        13 => Some(unsafe {
            let (u0, p0) = (a.u0, a.p0);
            c_try(|| match u0 {
                CB_ERR_FOVF => float_overflow_error(),
                CB_ERR_FUNF => float_underflow_error(),
                CB_ERR_FDIV0 => float_zero_divide_error(),
                _ => sift_cb_raise_ed(p0, true),
            })
        }),
        16 if a.u1 == 1 => {
            a.d0 = unsafe { crate::plan_pg_ffi::sift_f4_datum_wide(a.u0 as usize) };
            Some(Ok(()))
        }
        _ => None,
    }
}

#[inline]
pub(super) fn try_cb_explain(op: u32, a: &mut SiftCoreBArgs) -> Option<Result<(), SiftError>> {
    match op {
        1 => Some(unsafe { c_try(|| ExplainPropertyText(a.p1.cast(), a.p2.cast(), a.p0)) }),
        2 => {
            Some(unsafe { c_try(|| ExplainPropertyInteger(a.p1.cast(), ptr::null(), a.i0, a.p0)) })
        }
        3 => {
            Some(unsafe { c_try(|| ExplainPropertyUInteger(a.p1.cast(), ptr::null(), a.u0, a.p0)) })
        }
        4 => Some((|| unsafe {
            let (p0, p1) = (a.p0, a.p1);
            a.p0 = c_try(|| lappend(p0, pstrdup(p1.cast()).cast()))?;
            Ok(())
        })()),
        5 => Some(unsafe { c_try(|| ExplainPropertyList(a.p1.cast(), a.p2, a.p0)) }),
        11 => Some(unsafe {
            c_try(|| {
                crate::r3_apv_ffi::core_a::explain_stats::sift_agg_explain(
                    a.p1,
                    a.p2.cast(),
                    a.p3.cast(),
                    0,
                    0,
                );
            })
        }),
        14 => Some((|| unsafe {
            a.p0 = c_try(|| get_rel_name(a.u0 as u32))?.cast();
            Ok(())
        })()),
        15 => Some(unsafe {
            c_try(|| {
                crate::agg_pwt_ffi::topn_node_exec::sift_agg_topn_explain_fetches(a.p0, a.u0);
            })
        }),
        _ => None,
    }
}

#[inline]
pub(super) fn try_cb_two(op: u32, a: &mut SiftCoreBArgs) -> Option<Result<(), SiftError>> {
    match op {
        4 => Some((|| unsafe {
            let st = super::state_abi::agg_state_tail(a.p0);
            a.b0 = false;
            if c_try(|| {
                crate::agg_core::plan::star_run_exports::sift_agg_star_open_deferred(
                    st.star.cast(),
                    st.nsources as u32,
                    a.i0 as c_int,
                )
            })? == 2
            {
                st.star_preopened = true;
                let one =
                    c_try(|| crate::agg_pwt_ffi::sift_externs::sift_agg_star_one_pass(st.star))?;
                if one {
                    let f: unsafe extern "C" fn(*const c_void, *const c_void) -> bool =
                        crate::agg_pwt_ffi::pg_leaves::fn_ptr(
                            (*(*(*st.sources).ops).jsonb).two_lookup_distinct_ok,
                        );
                    if c_try(|| f(st.star, a.p1))? {
                        let mut info = [0u64; 9];
                        let _ = crate::agg_pwt_ffi::pg_leaves::fast(
                            18,
                            crate::agg_pwt_ffi::pg_leaves::p_u64(a.p0),
                            crate::agg_pwt_ffi::pg_leaves::p_u64(info.as_mut_ptr()),
                            0,
                        );
                        c_try(|| {
                            crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_route_bind_star(
                                st.spec.cast(),
                                st.sources.cast(),
                                st.nsources,
                                st.star,
                                crate::agg_pwt_ffi::pg_leaves::u64_p(info[6]),
                                crate::agg_pwt_ffi::pg_leaves::u64_p(info[5]),
                            );
                        })?;
                        a.b0 = true;
                    }
                }
            }
            Ok(())
        })()),
        5 => Some(unsafe {
            let st = super::state_abi::agg_state_tail(a.p0);
            if !st.star.is_null() {
                st.star_preopened = false;
                c_try(|| crate::agg_pwt_ffi::sift_externs::sift_agg_star_close(st.star))
            } else {
                Ok(())
            }
        }),
        6 => Some((|| unsafe {
            let (i0, i1, u0) = (a.i0, a.i1, a.u0);
            let res = c_try(|| {
                crate::r3_aex_ffi::two_join_api::sift_two_partition_cohorts(
                    a.p0.cast(),
                    (i0 >> 32) as c_int,
                    (i0 & 0xFFFF_FFFF) as c_int,
                    a.p1.cast(),
                    a.p2.cast(),
                    a.p3.cast(),
                    a.b0,
                    (i1 >> 32) as c_int,
                    (i1 & 0xFFFF_FFFF) as c_int,
                    a.p4.cast(),
                    u0 as usize as *mut c_int,
                )
            })?;
            a.i0 = i64::from(res);
            Ok(())
        })()),
        7 => Some(unsafe {
            let st = super::state_abi::agg_state_tail(a.p0);
            a.b0 = !st.star.is_null();
            let ext = (*st.spec).ext;
            a.p1 = ext.cast();
            a.u0 = if !ext.is_null() {
                (*ext).ndims as u64
            } else {
                0
            };
            let rt = (*st.spec).route;
            a.b1 = !rt.is_null();
            if !rt.is_null() {
                let r = &*rt.cast::<crate::r3_ajsp_ffi::scope_route::CSiftAggScopeRoute>();
                a.u1 = u64::from(!r.keys.is_null());
                a.i0 = i64::from(r.dim);
            } else {
                a.u1 = 0;
                a.i0 = -1;
            }
            Ok(())
        }),
        8 => Some(unsafe {
            let st = super::state_abi::agg_state_tail(a.p0);
            a.b0 = !(*st.spec).route.is_null()
                && !(*(*(*st.sources).ops).jsonb).two_scope_level.is_null();
            Ok(())
        }),
        10 => Some((|| unsafe {
            let st0 = super::state_abi::agg_state_tail(a.p0);
            let st1 = super::state_abi::agg_state_tail(a.p1);
            a.b0 = c_try(|| {
                crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_routers_equal(
                    st0.sources.cast(),
                    st1.sources.cast(),
                )
            })?;
            Ok(())
        })()),
        11 => Some(unsafe {
            let st = super::state_abi::agg_state_tail(a.p0);
            c_try(|| {
                crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_route_clear_star(
                    st.spec.cast(),
                    st.sources.cast(),
                    st.nsources,
                );
                if !st.star_preopened && !st.star.is_null() {
                    st.star_preopened = false;
                    crate::agg_pwt_ffi::sift_externs::sift_agg_star_close(st.star);
                }
            })
        }),
        12 => Some(unsafe {
            let tail = crate::r3_aex_ffi::two_abi::state_tail(a.p0);
            if tail.fallback_reason.is_null() {
                tail.fallback_reason = a.p1.cast();
            }
            Ok(())
        }),
        14 => Some((|| unsafe {
            let ok = list_len(a.p1) == a.i0 as c_int;
            a.b0 = ok;
            if ok {
                let tail = crate::r3_aex_ffi::two_abi::state_tail(a.p0);
                let cov = mcxt_alloc0(tail.gcx, size_of::<super::two_cohorts::CSiftTwoCoverage>())?
                    .cast::<super::two_cohorts::CSiftTwoCoverage>();
                (*cov).cx = tail.gcx.cast();
                (*cov).date_leaf = -1;
                a.p2 = cov.cast();
            }
            Ok(())
        })()),
        16 => Some((|| unsafe {
            let st = super::state_abi::agg_state_tail(a.p1);
            let s0 = &*st.sources;
            let mut nk = s0.nkeys;
            let ks = if !st.star.is_null() && !s0.index.is_null() {
                let in_max = (*(*s0.ops).zone).in_keys_max;
                c_try(|| {
                    crate::agg_pwt_ffi::sift_externs::sift_agg_star_scan_keys(
                        st.star,
                        s0.index,
                        s0.keys,
                        0,
                        in_max,
                        &raw mut nk,
                    )
                })?
            } else {
                s0.keys
            };
            let mut es_info = [0u64; 2];
            let _ = crate::agg_pwt_ffi::pg_leaves::fast(
                24,
                crate::agg_pwt_ffi::pg_leaves::p_u64(a.p2),
                crate::agg_pwt_ffi::pg_leaves::p_u64(es_info.as_mut_ptr()),
                0,
            );
            let f: unsafe extern "C" fn(
                *mut c_void,
                c_int,
                *mut c_void,
                *mut c_void,
                *mut c_void,
                c_int,
                *mut c_void,
                *const c_void,
            ) -> bool =
                crate::agg_pwt_ffi::pg_leaves::fn_ptr((*(*s0.ops).jsonb).unnest_two_level_multi);
            a.b0 = c_try(|| {
                f(
                    a.p0,
                    a.i0 as c_int,
                    s0.heap,
                    s0.index,
                    ks,
                    nk,
                    crate::agg_pwt_ffi::pg_leaves::u64_p(es_info[0]),
                    s0.router,
                )
            })?;
            Ok(())
        })()),
        17 | 21 => Some((|| unsafe {
            let r = &mut *a.p0.cast::<super::two_cohorts::CohortFinReq>();
            a.u0 = 0;
            a.i0 = 0;
            let st_a = super::state_abi::agg_state_tail(r.ist_a);
            let sarm = &*r
                .sarms
                .cast::<super::two_cohorts::CSiftTwoSharedArm>()
                .add(r.idx as usize);
            if r.handled {
                let dg = st_a.stats.grans_preagg.wrapping_sub(r.grans0);
                let sp_used = i32::from(st_a.stats.derived_preagg_used);
                a.u0 = dg;
                a.i0 = i64::from(sp_used);
                if op == 17 && r.needs_stream {
                    let arm = list_nth_ptr(r.cohort_arms, r.idx);
                    let id = crate::agg_pwt_ffi::pg_leaves::list_nth_i32(r.cohort_ids, r.idx);
                    r.stream_arms = c_try(|| lappend(r.stream_arms, arm))?;
                    r.stream_ids =
                        c_try(|| crate::agg_pwt_ffi::pg_sys::lappend_int(r.stream_ids, id))?;
                } else {
                    if r.has_l0 || (op == 21 && r.used_fallback) {
                        c_try(|| {
                            crate::r3_aex_ffi::two_exec_api::sift_two_drain_inner_group(
                                r.st,
                                r.sub_a,
                                r.css_a,
                                sarm.inner_group,
                                r.hash.cast(),
                                r.afold.cast(),
                            );
                        })?;
                    }
                    c_try(|| {
                        crate::plan_pg_ffi::plan_fuse_scope::sift_agg_fuse_detach(
                            &raw mut st_a.arm,
                        );
                    })?;
                    if op == 21 {
                        let tail = crate::r3_aex_ffi::two_abi::state_tail(r.st);
                        tail.preagg_grans += dg;
                        tail.stored_preagg_arms += sp_used;
                        if r.disj {
                            commit_arm_fold(r.st, r.afold)?;
                        }
                    }
                }
            } else if op == 21 && r.disj {
                let fg = crate::r3_aex_ffi::two_fold::sift_two_fold_group(r.afold.cast());
                c_try(|| crate::agg_pwt_ffi::sift_externs::sift_agg_group_free(fg.cast()))?;
            }
            c_try(|| {
                crate::r3_aex_ffi::two_exec_api::sift_two_note_inner_group(r.st, sarm.inner_group);
                crate::agg_pwt_ffi::sift_externs::sift_agg_group_free(sarm.inner_group.cast());
                MemoryContextDelete(r.icx.cast());
            })?;
            Ok(())
        })()),
        20 => Some((|| unsafe {
            let p0 = a.p0;
            a.p0 = c_try(|| crate::r3_aex_ffi::two_exec_api::sift_two_drop_fold(p0))?.cast();
            Ok(())
        })()),
        22 => Some(unsafe {
            let (p0, p1) = (a.p0, a.p1);
            commit_arm_fold(p0, p1).map(|()| {
                crate::r3_aex_ffi::two_abi::state_tail(p0).group = ptr::null_mut();
            })
        }),
        29 => Some(unsafe {
            let tail = crate::r3_aex_ffi::two_abi::state_tail(a.p0);
            tail.preagg_grans += a.u0;
            tail.stored_preagg_arms += a.i0 as c_int;
            Ok(())
        }),
        31 => Some((|| unsafe {
            let tail = crate::r3_aex_ffi::two_abi::state_tail(a.p0);
            let idx = a.i0 as c_int;
            let disj = c_try(|| bms_is_member(idx, tail.disjoint_arms))?;
            let stor = c_try(|| bms_is_member(idx, tail.stored_arms))?;
            a.u0 = u64::from(disj);
            a.b0 = !a.b0 && disj;
            a.b1 = stor;
            Ok(())
        })()),
        _ => None,
    }
}

#[inline]
pub(super) fn try_cb_prune(op: u32, a: &mut SiftCoreBArgs) -> Option<Result<(), SiftError>> {
    match op {
        6 => Some((|| unsafe {
            let quad = c_try(|| list_make4_impl(T_LIST, a.p1, a.p2, a.p3, a.p4))?;
            a.p0 = c_try(|| lappend(a.p0, quad))?;
            Ok(())
        })()),
        16 => Some((|| unsafe {
            a.p0 = c_try(|| bms_int_members(a.p0, a.p1))?;
            Ok(())
        })()),
        18 => Some((|| unsafe {
            a.p0 = c_try(|| list_make4_impl(T_LIST, a.p0, a.p1, a.p2, a.p3))?;
            Ok(())
        })()),
        _ => None,
    }
}

#[inline]
pub(super) fn try_cb_scan(op: u32, a: &mut SiftCoreBArgs) -> Option<Result<(), SiftError>> {
    match op {
        1 => Some((|| unsafe {
            let inp = mcxt_alloc0(mcxt_cur(), size_of::<CSiftAggInput>())?.cast::<CSiftAggInput>();
            c_try(|| {
                if !a.p2.is_null() {
                    sift_agg_input_init_rel(inp, a.p2);
                } else {
                    sift_agg_input_init_table(inp, a.p1);
                }
                sift_agg_input_bind(inp, a.p0);
            })?;
            a.p0 = inp.cast();
            a.p1 = (*inp).col.as_mut_ptr().cast();
            a.u0 = u64::from((*inp).indexoid);
            a.i0 = i64::from((*inp).ncols);
            Ok(())
        })()),
        2 => Some((|| unsafe {
            let sp = &*a.p0.cast::<CSiftAggSpec>();
            let mut probe = *a.p1.cast::<CSiftAggInput>();
            probe.ncols = 0;
            a.p0 = c_try(|| {
                crate::agg_core::plan::qual_exports::sift_agg_bq_open(
                    mcxt_cur().cast(),
                    sp.vqual,
                    (&raw const probe).cast(),
                    a.p2,
                    a.p3,
                    sp.exec,
                    sp.vqual_ordered,
                )
            })?;
            Ok(())
        })()),
        3 => Some((|| unsafe {
            let inp = &mut *a.p2.cast::<CSiftAggInput>();
            inp.ncols = a.i0 as c_int;
            let ops = &*a.p0.cast::<CSiftStoreOps>();
            let open_fn: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                *const c_void,
                bool,
            ) -> *mut c_void = crate::agg_pwt_ffi::pg_leaves::fn_ptr(ops.open);
            let p1 = a.p1;
            let p2 = a.p2;
            a.p0 = c_try(|| open_fn(p1, p2, ptr::null(), false))?;
            Ok(())
        })()),
        4 => Some((|| unsafe {
            let src = &*a.p0.cast::<CSiftAggSource>();
            let mut b: crate::agg1_exec_ffi::win_carry::CSiftAggBatch = core::mem::zeroed();
            let got = c_try(|| {
                if let Some(f) = src.next {
                    f(a.p0.cast(), (&raw mut b).cast())
                } else {
                    false
                }
            })?;
            a.b0 = got;
            if got {
                let dst = a.p1.cast::<CSiftVec>();
                for i in 0..(a.i0 as usize) {
                    *dst.add(i) = *b.col.add(i).cast::<CSiftVec>();
                }
                a.u0 = u64::from(b.n);
                a.p2 = b.mask.cast_mut().cast();
            }
            Ok(())
        })()),
        5 => Some(unsafe {
            c_try(|| crate::agg_core::plan::qual_exports::sift_agg_bq_filter(a.p0, a.p1))
        }),
        6 => Some(unsafe {
            let src = &*a.p0.cast::<CSiftAggSource>();
            let p0 = a.p0;
            c_try(|| {
                if let Some(f) = src.close {
                    f(p0.cast());
                }
            })
        }),
        30 => Some((|| unsafe {
            if !a.b0 {
                let cx = c_try(|| sift_mem_allocset_create(mcxt_cur(), a.p0.cast()))?;
                a.p1 = mcxt_switch(cx).cast();
                a.p0 = cx.cast();
                Ok(())
            } else {
                mcxt_switch(a.p1.cast());
                c_try(|| MemoryContextDelete(a.p0.cast()))
            }
        })()),
        41 => Some((|| unsafe {
            let mut nsrc: c_int = 0;
            a.p0 = c_try(|| {
                crate::ile_ffi::keys_src::sift_agg_rel_sources_alloc(a.p0, a.p1, &raw mut nsrc)
            })?
            .cast();
            a.i0 = i64::from(nsrc);
            Ok(())
        })()),
        43 if a.b0 => Some((|| unsafe {
            let mut vx = MaybeUninit::<CSiftAggVexpr>::uninit();
            a.b0 = c_try(|| {
                sift_agg_vexpr_quals(
                    mcxt_cur().cast(),
                    a.p0,
                    a.u0 as u32,
                    ptr::null_mut(),
                    a.p1.cast(),
                    vx.as_mut_ptr().cast(),
                )
            })?;
            Ok(())
        })()),
        44 if !a.b0 => Some((|| unsafe {
            let (mut ty, mut co, mut tm) = (0u32, 0u32, 0i32);
            c_try(|| {
                get_atttypetypmodcoll(
                    a.u0 as u32,
                    a.i0 as i16,
                    &raw mut ty,
                    &raw mut tm,
                    &raw mut co,
                );
            })?;
            a.u0 = u64::from(ty);
            a.i0 = i64::from(tm);
            a.u1 = u64::from(co);
            Ok(())
        })()),
        45 => Some((|| unsafe {
            let mut attrs = ptr::null_mut();
            c_try(|| pull_varattnos(a.p0, SIFT_AGG_BQ_RELID, &raw mut attrs))?;
            a.p0 = attrs;
            Ok(())
        })()),
        50 if a.u0 == 1 => Some((|| unsafe {
            let src = &*a.p0.cast::<CSiftAggSource>();
            let (p0, p1) = (a.p0, a.p1);
            a.b0 = c_try(|| {
                if let Some(f) = src.next {
                    f(p0.cast(), p1.cast())
                } else {
                    false
                }
            })?;
            Ok(())
        })()),
        50 if a.u0 == 2 => Some(unsafe {
            c_try(|| crate::agg_core::plan::qual_exports::sift_agg_bq_filter(a.p0, a.p1))
        }),
        _ => None,
    }
}

#[inline]
pub(super) fn try_cb_sql_stream(op: u32, a: &mut SiftCoreBArgs) -> Option<Result<(), SiftError>> {
    match op {
        9 => Some(unsafe { c_try(|| InitMaterializedSRF(a.p0, 0)) }),
        14 => Some((|| unsafe {
            #[repr(C)]
            struct CApproxHashHead {
                _kind: c_int,
                collid: u32,
                fn_off: u8,
            }
            let ah = a.p0.cast::<CApproxHashHead>();
            let collid = (*ah).collid;
            let finfo = (&raw mut (*ah).fn_off).cast::<c_void>();
            a.u0 = c_try(|| FunctionCall2Coll(finfo, collid, a.u0, 0))?;
            Ok(())
        })()),
        50 if a.u0 == 3 || a.u0 == 4 => Some((|| unsafe {
            if a.u0 == 4 {
                let mut ns: c_int = 0;
                a.p0 = c_try(|| {
                    crate::ile_ffi::keys_src::sift_agg_rel_sources_alloc(a.p0, a.p1, &raw mut ns)
                })?
                .cast();
                a.i0 = i64::from(ns);
            } else {
                use crate::agg_pwt_ffi::pg_leaves::{fast, p_u64, u64_p};
                use crate::agg_pwt_ffi::sift_externs::{
                    sift_agg_group_methods, sift_agg_spec_unpack, sift_agg_stage_target,
                };
                let pl = u64_p::<c_void>(node_fields(18, a.p1)?[2]);
                let mut ok = true;
                for i in 0..list_len(pl) {
                    let path = list_nth_ptr(pl, i);
                    if fast(10, p_u64(path), 0, 0) == 15 {
                        let pf = node_fields(16, path)?;
                        if u64_p::<c_void>(pf[3]).cast_const() == sift_agg_group_methods()
                            && pf[5] != 0
                        {
                            let cpriv = u64_p::<c_void>(pf[5]);
                            let sp = c_try(|| {
                                sift_agg_spec_unpack(list_nth_ptr(cpriv, 0), ptr::null_mut())
                            })?;
                            ok &= (*sp).derived_preagg == 0;
                            c_try(|| {
                                if !(*sp).ext.is_null() {
                                    crate::agg_pwt_ffi::pg_sys::pfree((*sp).ext.cast());
                                }
                                if !(*sp).route.is_null() {
                                    crate::r3_ajsp_ffi::scope_route::sift_agg_scope_route_free(
                                        (*sp).route.cast(),
                                    );
                                }
                                crate::agg_pwt_ffi::pg_sys::pfree(sp.cast());
                            })?;
                        }
                    }
                }
                a.b0 = ok;
                if ok {
                    c_try(|| sift_agg_stage_target(a.p0, a.i0 as c_int, a.p1))?;
                }
            }
            Ok(())
        })()),
        59 if a.u0 == 3 => Some((|| unsafe {
            use crate::agg_pwt_ffi::pg_leaves::{fast, p_u64, u64_p};
            let mut css_i = [0u64; 9];
            let _ = fast(18, p_u64(a.p0), p_u64(css_i.as_mut_ptr()), 0);
            let es = u64_p::<c_void>(css_i[2]);
            let qcx = u64_p::<sift_abi::HostMemCtx>(css_i[5]);
            let snap = u64_p::<c_void>(css_i[6]);
            let sr = c_try(|| {
                crate::ile_ffi::keys_src::sift_agg_source_open(a.u1 as u32, a.b0, 1, a.p1.cast())
            })?;
            let cx = c_try(|| sift_mem_allocset_create(qcx, c"sift agg run".as_ptr()))?;
            c_try(|| {
                crate::ile_ffi::keys_src::sift_agg_source_enter(sr, a.b0, snap);
                crate::ile_ffi::keys_src::sift_agg_source_close(sr, a.b0, 0);
            })?;
            a.p2 = mcxt_switch(cx).cast();
            a.p0 = cx.cast();
            a.p1 = es;
            Ok(())
        })()),
        60 if a.b0 => Some((|| unsafe {
            a.b0 = c_try(|| crate::r3_aex_ffi::c_api::sift_stream_step(a.p0.cast()))?;
            Ok(())
        })()),
        61 if a.u0 == 1 => Some(unsafe {
            let src = &*a.p0.cast::<CSiftAggSource>();
            let p0 = a.p0;
            c_try(|| {
                if let Some(f) = src.close {
                    f(p0.cast());
                }
            })
        }),
        61 if a.u0 == 2 => Some(unsafe {
            c_try(|| crate::r3_apv_ffi::core_a::misc::sift_agg_fifo_close(a.p1.cast()))
        }),
        62 if a.u0 == 1 => Some((|| unsafe {
            let src = &*a.p0.cast::<CSiftAggSource>();
            let (p0, p1) = (a.p0, a.p1);
            a.b0 = c_try(|| {
                if let Some(f) = src.next {
                    f(p0.cast(), p1.cast())
                } else {
                    false
                }
            })?;
            Ok(())
        })()),
        62 if a.u0 == 2 => Some(unsafe { c_try(|| sift_datebin_raise(a.u1 as u32)) }),
        63 if a.u0 == 1 => {
            a.p0 = mcxt_switch(a.p0.cast()).cast();
            Some(Ok(()))
        }
        63 if a.u0 == 3 => Some((|| unsafe {
            let v = sift_abi::ffi::CSiftI128 { lo: a.u1, hi: a.i0 };
            let sc = a.i1 as c_int;
            a.u0 = c_try(|| crate::r3_apv_ffi::vexpr_ext_exec::sift_agg_numeric_from_i128(v, sc))?
                as u64;
            Ok(())
        })()),
        63 if a.u0 == 4 => Some((|| unsafe {
            let p0 = a.p0;
            a.u0 = c_try(|| crate::agg_pwt_ffi::sift_externs::sift_numavg_datum(p0))?;
            Ok(())
        })()),
        63 if a.u0 == 6 => Some((|| unsafe {
            let v = sift_abi::ffi::CSiftI128 {
                lo: a.i0 as u64,
                hi: if a.i0 < 0 { -1 } else { 0 },
            };
            let sc = a.i1 as c_int;
            a.u0 = c_try(|| crate::r3_apv_ffi::vexpr_ext_exec::sift_agg_numeric_from_i128(v, sc))?
                as u64;
            Ok(())
        })()),
        _ => None,
    }
}
