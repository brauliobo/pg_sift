//! Execution leaves for `SiftAggState` (ported from `postgres/exec/scan/explain.c`).
#![allow(clippy::too_many_arguments)]

use crate::ile::host_spec::{sift_agg_spec_of_source, sift_agg_spec_unpack};
use crate::ile::periodic_text::sift_agg_text_chunk;
use crate::plan::fuse::api::sift_agg_fuse_arm_ok;
use crate::plan::fuse::scope::{sift_agg_fuse_arm_add, sift_agg_fuse_keep, sift_agg_fuse_lead};
use crate::plan::join::batch_pipe::sift_batch_register;
use crate::plan::join::pg::CSiftAggFoundFact;
use crate::plan::node::callbacks::sift_ca_agg_batch_next;
use crate::plan::pb::exports::card::sift_agg_star_scan_keys;
use crate::plan::pb::exports::join::{sift_agg_fuse_describe, sift_agg_fuse_prep_pass, sift_agg_marker_begin};
use crate::plan::qual::exports::{sift_agg_qual_scankeys, sift_agg_qual_specialize_optional};
use crate::plan::scope::route_plan::{sift_agg_scope_route_begin, sift_agg_scope_router};
use crate::plan::star::run_exports::{sift_agg_star_begin, sift_agg_star_fact};
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicI32, Ordering};
use sift_abi::handles::{SiftAggFuseCohort, SiftAggStarRun, SiftAggState};
use sift_abi::{HostSlot, PgBitmapset, PgExecutorState, PgExprContext, PgList, SiftErrBuf, SiftStatus};
use sift_host::{SiftError, SiftErrorKind};
use sift_pg_agg_abi::CSiftAggScanArm;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_exec::abi::externs::sift_agg_offset_value_try;
use sift_pg_agg_exec::abi::state::{CSiftAggStateTail, agg_state_tail};
use sift_pg_agg_exec::par::node::sift_agg_par_node_begin;
use sift_pg_agg_exec::scan::exec::{
    exec_agg_enter_sources, exec_agg_path_avgs_ok, exec_agg_use_postgres, exec_text_begin, exec_text_end,
};
use sift_pg_agg_exec::scan::prune::sift_agg_part_prune_exec;
use sift_pg_agg_exec::shared::exec::CSiftAggBudget;
use sift_pg_agg_exec::two::direct::sift_agg_rows_given_k;
use sift_pg_base::guard::{opt_slice, write_error};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{
    self as sys, AccessShareLock, CustomScan, CustomScanState, EState, ExecDropSingleTupleTableSlot,
    ExecIndexEvalRuntimeKeys, ExecInitExpr, ExecInitNode, ExprState, Plan, PlanState, SK_ISNULL, datumCopy, exprType,
    get_typlenbyval, index_close, index_open, palloc0, table_close, table_index_fetch_begin, table_index_fetch_end,
    table_open, table_slot_create,
};

static PROBED_DIM_INIT_DEPTH: AtomicI32 = AtomicI32::new(0);

struct DepthGuard;
impl Drop for DepthGuard {
    fn drop(&mut self) {
        PROBED_DIM_INIT_DEPTH.fetch_sub(1, Ordering::Relaxed);
    }
}

#[repr(C)]
struct CSiftAggFirstRow {
    ps: *mut PlanState,
    heap: sys::Relation,
    qual: *mut ExprState,
}

#[inline]
pub(super) fn run_err(err: &mut SiftErrBuf, f: impl FnOnce() -> Result<(), SiftError>) -> SiftStatus {
    match f() {
        Ok(()) => SiftStatus::Ok,
        Err(e) => {
            // SAFETY: `err` is a live caller-owned error buffer.
            unsafe { write_error(err, &e) };
            e.status()
        }
    }
}

#[inline]
pub(super) fn pg_call<T>(f: impl FnOnce() -> T) -> Result<T, SiftError> {
    guard(f).map_err(SiftError::from)
}

#[inline]
pub(super) unsafe fn state_parts<'a>(st: *mut SiftAggState) -> (&'a mut CustomScanState, &'a mut CSiftAggStateTail) {
    // SAFETY: `SiftAggState` begins with `CustomScanState`, followed by `CSiftAggStateTail`.
    unsafe { (&mut *st.cast::<CustomScanState>(), agg_state_tail(st.cast())) }
}

#[inline]
pub(super) fn spec_has_out_from(spec: &CSiftAggSpec, from: u32) -> bool {
    // SAFETY: `spec.out` holds `spec.nout` entries.
    unsafe { opt_slice(spec.out, spec.nout.max(0) as usize) }.iter().any(|o| u32::from(o.from) == from)
}

pub(super) unsafe fn sift_ca_state(
    flag0: &mut bool,
    arg0: *mut *mut SiftAggState,
    arg1: *mut *mut Plan,
    arg2: *mut *mut PgExecutorState,
    arg3: *mut *mut HostSlot,
    arg4: *mut *mut PgExprContext,
    arg5: *mut *mut PgList,
    arg6: *mut *mut ExprState,
) -> SiftStatus {
    // SAFETY: `*arg0` is a live `SiftAggState` passed by the execution driver.
    unsafe {
        let css = &*(*arg0).cast::<CustomScanState>();
        *arg0 = ptr::null_mut();
        *arg1 = css.ss.ps.plan;
        *arg2 = css.ss.ps.state.cast();
        *arg3 = css.ss.ss_ScanTupleSlot.cast();
        *arg4 = css.ss.ps.ps_ExprContext.cast();
        *arg5 = css.custom_ps.cast();
        *arg6 = css.ss.ps.qual;
        *flag0 = PROBED_DIM_INIT_DEPTH.load(Ordering::Relaxed) == 0;
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_init<'a>(
    arg0: &'a SiftAggState,
    arg1: &PgExecutorState,
    arg2: &mut Option<PgRef<'a, CSiftAggSpec>>,
    arg3: &mut Option<PgRef<'a, ExprState>>,
    index0: i32,
    value0: u64,
    value1: u64,
    value2: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live executor nodes during `BeginCustomScan`.
        unsafe {
            #[cfg(feature = "testing")]
            {
                unsafe extern "C" {
                    static sift_test_par_gate: bool;
                }
                if sift_test_par_gate && sift_pg_base::pg::externs::sift_pg_is_parallel_worker() {
                    pg_call(|| sift_pg_bm25::pg_am::sift_test_wait(10))?;
                }
            }
            let (css, tail) = state_parts(arg0.as_ptr());
            let estate = &*arg1.as_ptr().cast::<EState>();
            tail.eflags = index0;
            tail.budget = CSiftAggBudget { total: value0, ..FromZeros::new_zeroed() };
            tail.exec_budget = &raw mut tail.budget;
            tail.dict_shared0 = [value1 as i64, value2 as i64];
            let priv_list = (*css.ss.ps.plan.cast::<CustomScan>()).custom_private;
            let spec = pg_call(|| sift_agg_spec_unpack(priv_list.cast(), estate.es_param_list_info.cast()))?;
            tail.spec = spec.cast();
            *arg2 = PgRef::from_raw(spec.cast());
            let skip = pg_call(|| ExecInitExpr((*tail.spec).skip.cast(), &raw mut css.ss.ps))?;
            tail.skip = skip.cast();
            *arg3 = PgRef::from_raw(skip);
            pg_call(|| sift_agg_part_prune_exec(tail.spec.as_mut(), PgRef::from_raw(&raw mut css.ss.ps), index0))?;
        }
        Ok(())
    })
}

pub(super) fn sift_ca_source(
    flag0: bool,
    arg0: &SiftAggState,
    index0: i32,
    oid1: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `index0` is within `tail.sources[0..tail.nsources]`.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            let src = &mut *tail.sources.add(index0 as usize);
            let (index, heap, ops) = if flag0 {
                let heap = pg_call(|| table_open(oid1, AccessShareLock as i32))?;
                let ops = pg_call(|| sift_pg_agg_exec::host::sift_store_ops_require(oid1, true))?;
                (ptr::null_mut(), heap, ops)
            } else {
                let idx = pg_call(|| index_open(oid1, AccessShareLock as i32))?;
                let heap = pg_call(|| table_open((*(*idx).rd_index).indrelid, AccessShareLock as i32))?;
                let ops = pg_call(|| sift_pg_agg_exec::host::sift_store_ops_for_oid(oid1, false))?;
                (idx, heap, ops)
            };
            src.index = index.cast();
            src.heap = heap.cast();
            src.ops = ops.cast();
            if src.ops.is_null() {
                let flags = pg_call(|| sift_pg_bm25::bm25::sift_meta_peek_format(src.index))?.flags;
                pg_call(|| sift_pg_bm25::bm25::sift_quarantine_net(src.index, flags))?;
                let name_ptr = (*(*index).rd_rel).relname.data.as_ptr();
                let name = CStr::from_ptr(name_ptr).to_string_lossy();
                return Err(SiftError::new(SiftErrorKind::Serialization {
                    msg: format!(
                        "sift index \"{name}\" left service after the statement was planned; the statement must be planned again"
                    ),
                })
                .with_hint("Run the statement again: it is planned without the index."));
            }
        }
        Ok(())
    })
}

pub(super) fn sift_ca_child<'a>(
    flag0: bool,
    arg1: &PgExecutorState,
    arg2: PgRef<'a, Plan>,
    arg3: &mut Option<PgRef<'a, PlanState>>,
    index0: i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg2` is a live child `Plan` and `arg1` is the query `EState`.
        unsafe {
            let pl = arg2.as_ptr();
            let _depth = if flag0 && !(*pl).parallel_aware {
                PROBED_DIM_INIT_DEPTH.fetch_add(1, Ordering::Relaxed);
                Some(DepthGuard)
            } else {
                None
            };
            let ps = pg_call(|| ExecInitNode(pl, arg1.as_ptr().cast(), index0))?;
            *arg3 = PgRef::from_raw(ps);
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_ca_runtime(
    flag0: bool,
    flag1: bool,
    flag2: &mut bool,
    flag3: bool,
    arg0: *mut SiftAggState,
    arg1: *mut PgExecutorState,
    index0: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `err` is provided by `host_result!`.
    run_err(unsafe { &mut *err }, || {
        // SAFETY: `arg0` is a live `SiftAggState` and `index0` indexes `sources`.
        unsafe {
            let (css, tail) = state_parts(arg0);
            let ecx = css.ss.ps.ps_ExprContext;
            let src = &mut *tail.sources.add(index0 as usize);
            if flag1 {
                pg_call(|| ExecIndexEvalRuntimeKeys(ecx, src.rtkeys, src.nrt))?;
                for i in 0..src.nrt.max(0) as usize {
                    let rt = &*src.rtkeys.add(i);
                    let sk = &mut *rt.scan_key;
                    if (sk.sk_flags & SK_ISNULL as i32) == 0 {
                        let (mut tl, mut bv) = (0i16, false);
                        let ty = pg_call(|| exprType((*rt.key_expr).expr.cast()))?;
                        pg_call(|| get_typlenbyval(ty, &raw mut tl, &raw mut bv))?;
                        if !bv {
                            sk.sk_argument = pg_call(|| datumCopy(sk.sk_argument, false, i32::from(tl)))?;
                        }
                    }
                }
            } else if flag0 {
                let sp = pg_call(|| sift_agg_spec_of_source(tail.spec.cast::<CSiftAggSpec>().as_ref(), index0))?;
                src.spec = sp.cast();
                *flag2 = pg_call(|| {
                    sift_agg_qual_specialize_optional(
                        src.spec.cast_mut().as_mut(),
                        PgRef::from_raw(src.index.cast()),
                        src.spec == tail.spec.cast_const(),
                    )
                })?;
                if !src.index.is_null() {
                    let sp_r = &*src.spec;
                    pg_call(|| {
                        sift_agg_qual_scankeys(
                            (&raw mut css.ss.ps).cast(),
                            sp_r.jsonqual.cast(),
                            src.index.cast(),
                            sp_r.indexqual.cast(),
                            0,
                            (&raw mut src.keys).cast(),
                            &raw mut src.nkeys,
                            (&raw mut src.rtkeys).cast(),
                            &raw mut src.nrt,
                        );
                    })?;
                    src.router = pg_call(|| sift_agg_scope_router(src.spec.cast()))?.cast();
                } else if let Some(zone) = (*src.ops).zone.as_ref()
                    && let Some(compile) = zone.compile_quals
                {
                    let sp_r = &*src.spec;
                    let qcx = (*arg1.cast::<EState>()).es_query_cxt;
                    src.quals =
                        pg_call(|| compile(src.heap.cast(), sp_r.indexqual.cast(), sp_r.jsonqual.cast(), qcx.cast()))?
                            .cast();
                }
            } else if flag3 {
                src.router = pg_call(|| sift_agg_scope_router(src.spec.cast()))?.cast();
            } else if src.index.is_null()
                && let Some(zone) = (*src.ops).zone.as_ref()
                && let Some(bind) = zone.bind_quals
            {
                pg_call(|| bind(src.heap.cast(), src.quals.cast(), ecx.cast()))?;
            }
        }
        Ok(())
    })
}

pub(super) fn sift_ca_scan_rows(
    arg0: &SiftAggState,
    arg1: &PgExecutorState,
    arg2: Option<&SiftAggStarRun>,
    index0: i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live during scan execution.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            let src = &mut *tail.sources.add(index0 as usize);
            let tx = pg_call(|| exec_text_begin(PgRef::from_raw(arg0.as_ptr().cast())))?;
            let sp = &*src.spec;
            let mut nk = if sp.ext.as_ref().is_some_and(|x| x.unnest) { 0 } else { src.nkeys };
            let ks = if let Some(star) = arg2
                && !src.index.is_null()
            {
                let in_max = (*(*src.ops).zone).in_keys_max;
                pg_call(|| {
                    sift_agg_star_scan_keys(
                        star.as_ptr().cast(),
                        src.index.cast(),
                        src.keys.cast(),
                        nk,
                        in_max,
                        &raw mut nk,
                    )
                })?
                .cast()
            } else {
                src.keys
            };
            let snap = (*arg1.as_ptr().cast::<EState>()).es_snapshot;
            let scan_rows = (*(*src.ops).order)
                .scan_rows
                .ok_or_else(|| SiftError::invariant("missing order scan_rows callback"))?;
            let chunk_cb = if tx.is_null() { ptr::null() } else { sift_agg_text_chunk as *const c_void };
            pg_call(|| {
                scan_rows(
                    src.spec,
                    tail.rows,
                    tail.group,
                    arg2.map_or(ptr::null_mut(), |s| s.as_ptr().cast()),
                    src.heap.cast(),
                    src.index.cast(),
                    ks.cast(),
                    nk,
                    src.quals.cast(),
                    snap.cast(),
                    src.router.cast(),
                    &raw mut tail.stats,
                    chunk_cb,
                    tx,
                    (&raw mut src.keep_cx).cast(),
                );
            })?;
            pg_call(|| exec_text_end(PgRef::from_raw(tx)))?;
        }
        Ok(())
    })
}

pub(super) fn sift_ca_scan_arms(
    arg0: &SiftAggState,
    arg1: &PgExecutorState,
    arg2: &SiftAggFuseCohort,
    arg3: &mut [CSiftAggScanArm],
    index0: i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let arg3 = arg3.as_mut_ptr();
    run_err(err, || {
        // SAFETY: `arg0`..`arg3` are live during fused cohort execution.
        unsafe {
            let (css, tail) = state_parts(arg0.as_ptr());
            let src = &mut *tail.sources.add(index0 as usize);
            let estate = &*arg1.as_ptr().cast::<EState>();
            let partitioned = (&*tail.spec).parts.count() > 0;
            let cx = if partitioned { estate.es_query_cxt.cast() } else { tail.rcx };
            let mut nk = 0i32;
            let ks = pg_call(|| {
                sift_agg_fuse_prep_pass(
                    PgRef::from_raw(arg2.as_ptr()),
                    PgRef::from_raw(arg3.cast()),
                    PgRef::from_raw(&raw mut css.ss.ps),
                    PgRef::from_raw(cx),
                    PgRef::from_raw(ptr::from_mut(src).cast()),
                    partitioned,
                    Some(&mut nk),
                )
            })?;
            let f: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
                *mut c_void,
                *mut c_void,
                c_int,
                *mut c_void,
            ) = sift_pg_agg_exec::abi::pg_leaves::fn_ptr((*(*src.ops).zone).scan_arms.cast());
            let ks_p = ks.map_or(ptr::null_mut(), |p| p.as_ptr().cast());
            pg_call(|| {
                f(
                    arg2.as_ptr().cast(),
                    arg3.cast(),
                    src.heap.cast(),
                    src.index.cast(),
                    ks_p,
                    nk,
                    estate.es_snapshot.cast(),
                );
            })?;
        }
        Ok(())
    })
}

pub(super) fn sift_ca_fetch(flag0: bool, arg0: &SiftAggState, index0: i32, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `index0` indexes `tail.sources`.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            let src = &mut *tail.sources.add(index0 as usize);
            if flag0 {
                if !src.fetch.is_null() {
                    pg_call(|| table_index_fetch_end(src.fetch))?;
                }
                if !src.fetch_slot.is_null() {
                    pg_call(|| ExecDropSingleTupleTableSlot(src.fetch_slot.cast()))?;
                }
                src.fetch = ptr::null_mut();
                src.fetch_slot = ptr::null_mut();
            } else {
                src.fetch = pg_call(|| table_index_fetch_begin(src.heap.cast()))?;
                src.fetch_slot = pg_call(|| table_slot_create(src.heap.cast(), ptr::null_mut()))?.cast();
            }
        }
        Ok(())
    })
}

pub(super) fn sift_ca_close(arg0: &SiftAggState, index0: i32, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `index0` indexes `tail.sources`.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            let src = &mut *tail.sources.add(index0 as usize);
            if !src.keep_state.is_null()
                && let Some(rows_end) = (*(*src.ops).order).rows_end
            {
                pg_call(|| rows_end((&raw mut src.keep_cx).cast()))?;
            }
            if !src.heap.is_null() {
                pg_call(|| table_close(src.heap.cast(), AccessShareLock as i32))?;
            }
            if !src.index.is_null() {
                pg_call(|| index_close(src.index.cast(), AccessShareLock as i32))?;
            }
        }
        Ok(())
    })
}

pub(super) fn sift_ca_unnest(
    arg0: &SiftAggState,
    arg1: &PgExecutorState,
    arg2: &SiftAggFuseCohort,
    arg3: &mut [CSiftAggScanArm],
    arg4: &mut [bool],
    index0: i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (arg3, arg4) = (arg3.as_mut_ptr(), arg4.as_mut_ptr());
    run_err(err, || {
        // SAFETY: `src.ops.jsonb.unnest_arms` is valid for unnest-capable sources.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            let src = &*tail.sources.add(index0 as usize);
            let snap = (*arg1.as_ptr().cast::<EState>()).es_snapshot;
            let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void, *mut c_void, *mut bool) =
                sift_pg_agg_exec::abi::pg_leaves::fn_ptr((*(*src.ops).jsonb).unnest_arms.cast());
            pg_call(|| f(arg2.as_ptr().cast(), arg3.cast(), src.heap.cast(), src.index.cast(), snap.cast(), arg4))?;
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_ca_exact(
    flag0: &mut bool,
    arg0: *mut SiftAggState,
    arg1: *mut PgBitmapset,
    index0: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `err` is provided by `host_result!`.
    run_err(unsafe { &mut *err }, || {
        // SAFETY: `src.ops.jsonb.paths_exact` is valid when invoked by `exact_paths`.
        unsafe {
            let (_, tail) = state_parts(arg0);
            let src = &*tail.sources.add(index0 as usize);
            let rel = if !src.index.is_null() { src.index } else { src.heap };
            let f: unsafe extern "C" fn(*mut c_void, bool, *const PgBitmapset) -> bool =
                sift_pg_agg_exec::abi::pg_leaves::fn_ptr((*(*src.ops).jsonb).paths_exact.cast());
            *flag0 = pg_call(|| f(rel.cast(), src.index.is_null(), arg1))?;
        }
        Ok(())
    })
}

pub(super) fn sift_ca_enter(
    flag0: bool,
    arg0: &SiftAggState,
    arg1: Option<&PgExecutorState>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live executor nodes.
        unsafe {
            if flag0 {
                pg_call(|| exec_agg_use_postgres(PgRef::from_raw(arg0.as_ptr())))?;
            } else {
                let estate = arg1.map_or(ptr::null_mut(), |e| e.as_ptr());
                pg_call(|| exec_agg_enter_sources(PgRef::from_raw(arg0.as_ptr().cast()), PgRef::from_raw(estate)))?;
            }
        }
        Ok(())
    })
}

pub(super) fn sift_ca_route(
    flag0: bool,
    arg0: &SiftAggState,
    arg1: Option<&PgExecutorState>,
    index1: i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live executor nodes.
        unsafe {
            let (css, tail) = state_parts(arg0.as_ptr());
            if flag0 {
                pg_call(|| {
                    sift_agg_scope_route_begin(
                        PgRef::from_raw(tail.spec.cast()),
                        PgRef::from_raw((&raw mut css.ss.ps).cast()),
                        index1,
                    );
                })?;
            } else {
                let estate = arg1.map_or(ptr::null_mut(), |e| e.as_ptr());
                pg_call(|| sift_agg_marker_begin(PgRef::from_raw(tail.spec.cast()), PgRef::from_raw(estate), index1))?;
            }
        }
        Ok(())
    })
}

pub(super) fn sift_ca_star(
    flag0: bool,
    arg0: &SiftAggState,
    arg1: &PgExecutorState,
    arg2: &mut [Option<PgRef<'_, PlanState>>],
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let arg2 = arg2.as_mut_ptr();
    run_err(err, || {
        // SAFETY: `arg0`..`arg2` are live during star-join initialization.
        unsafe {
            let (css, tail) = state_parts(arg0.as_ptr());
            let estate = &*arg1.as_ptr().cast::<EState>();
            let first = if flag0 {
                let p = pg_call(|| palloc0(size_of::<CSiftAggFirstRow>()))?.cast::<CSiftAggFirstRow>();
                *p = CSiftAggFirstRow {
                    ps: &raw mut css.ss.ps,
                    heap: (*tail.sources).heap.cast(),
                    qual: ptr::null_mut(),
                };
                p.cast()
            } else {
                ptr::null_mut()
            };
            let star = pg_call(|| {
                sift_agg_star_begin(
                    (*tail.spec).ext.as_ref(),
                    arg2.cast(),
                    PgRef::from_raw(ptr::from_mut(css).cast()),
                    PgRef::from_raw(first),
                    PgRef::from_raw(estate.es_query_cxt.cast()),
                )
            })?;
            tail.star = star.cast();
            if tail.nsources == 1 {
                let src0 = &mut *tail.sources;
                let fact = CSiftAggFoundFact {
                    ops: src0.ops.cast(),
                    heap: src0.heap.cast(),
                    index: src0.index.cast(),
                    snap: estate.es_snapshot.cast(),
                };
                pg_call(|| {
                    sift_agg_star_fact(
                        tail.star.cast::<crate::plan::star::run::CSiftAggStarRun>().as_mut(),
                        tail.spec.cast::<CSiftAggSpec>().as_ref(),
                        Some(&fact),
                        PgRef::from_raw(ptr::from_mut(src0).cast()),
                    );
                })?;
            }
        }
        Ok(())
    })
}

pub(super) fn sift_ca_batch(
    flag0: bool,
    arg0: &SiftAggState,
    arg1: &PgExecutorState,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live during `BeginCustomScan`.
        unsafe {
            let (css, tail) = state_parts(arg0.as_ptr());
            let estate = &*arg1.as_ptr().cast::<EState>();
            let ecx = &*css.ss.ps.ps_ExprContext;
            if flag0 {
                tail.par = pg_call(|| {
                    sift_agg_par_node_begin(
                        tail.spec,
                        (*css.ss.ss_ScanTupleSlot).tts_tupleDescriptor.cast(),
                        tail.sources,
                        tail.nsources,
                        tail.star.cast(),
                        estate.es_snapshot.cast(),
                        estate.es_query_cxt.cast(),
                        ecx.ecxt_per_tuple_memory.cast(),
                    )
                })?
                .cast();
            }
            pg_call(|| {
                sift_batch_register(
                    PgRef::from_raw(arg1.as_ptr()),
                    PgRef::from_raw((&raw mut css.ss.ps).cast()),
                    c"SiftAgg".as_ptr(),
                    sift_pg_agg_exec::abi::pg_leaves::fn_ptr(sift_ca_agg_batch_next as *const () as *const u8),
                    None,
                    PgRef::from_raw(arg0.as_ptr().cast()),
                );
            })?;
        }
        Ok(())
    })
}

pub(super) fn sift_ca_allowed(
    flag0: &mut bool,
    arg0: &SiftAggState,
    oid1: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` is a live `SiftAggState`.
        unsafe {
            let (css, tail) = state_parts(arg0.as_ptr());
            let mut mask = *oid1 as u8;
            *flag0 = pg_call(|| {
                sift_agg_fuse_arm_ok(
                    tail.spec.as_ref(),
                    tail.sources.cast::<sift_abi::handles::SiftAggScanSrc>().as_ref(),
                    tail.nsources,
                    PgRef::from_raw(&raw mut css.ss.ps),
                    tail.eflags,
                    Some(&mut mask),
                )
            })?;
            *oid1 = u32::from(mask);
        }
        Ok(())
    })
}

pub(super) fn sift_ca_describe(arg0: &SiftAggState, arg1: &PgExecutorState, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `tail.sources` has at least one source.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            let src0 = &*tail.sources;
            let rel = if !src0.index.is_null() { src0.index } else { src0.heap };
            pg_call(|| {
                sift_agg_fuse_describe(
                    PgRef::from_raw((&raw mut tail.arm).cast()),
                    PgRef::from_raw(rel),
                    src0.index.is_null(),
                    PgRef::from_raw(src0.spec.cast_mut().cast()),
                );
                sift_agg_fuse_arm_add(arg1, &mut tail.arm);
            })?;
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_ca_retain(
    flag0: &mut bool,
    flag1: bool,
    arg0: &SiftAggState,
    arg1: *mut SiftAggFuseCohort,
    arg2: *mut PgBitmapset,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg1` is either `SiftAggFuseCohort` (`flag1`) or `EState` (`!flag1`).
        unsafe {
            *flag0 = if flag1 {
                pg_call(|| {
                    sift_agg_fuse_keep(
                        &mut *arg1.cast::<sift_pg_agg_exec::shared::plan::fuse_scope::CSiftAggFuseCohort>(),
                        PgRef::from_raw(arg2.cast()),
                    )
                })?
            } else {
                let snap = (*arg1.cast::<EState>()).es_snapshot;
                pg_call(|| {
                    exec_agg_path_avgs_ok(
                        PgRef::from_raw(arg0.as_ptr().cast()),
                        snap.cast::<sift_abi::HostSnap>().as_ref(),
                    )
                })?
            };
        }
        Ok(())
    })
}

pub(super) fn sift_ca_lead<'a>(
    arg0: &'a SiftAggState,
    arg1: &PgExecutorState,
    arg2: &mut Option<&'a SiftAggFuseCohort>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            let cohort = pg_call(|| sift_agg_fuse_lead(arg1, &mut tail.arm, false, tail.explain_only))?;
            *arg2 = cohort.cast::<SiftAggFuseCohort>().as_ref();
        }
        Ok(())
    })
}

pub(super) fn sift_ca_bounds(num0: &mut i64, arg0: &SiftAggState, oid1: &mut u32, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` is a live `SiftAggState`.
        unsafe {
            let (css, tail) = state_parts(arg0.as_ptr());
            let ecx = css.ss.ps.ps_ExprContext;
            let sp = &*tail.spec;
            *oid1 = if !sp.topk_count.is_null() {
                pg_call(|| {
                    sift_agg_rows_given_k(sp.topk_count.cast::<PgList>().as_ref(), ecx.cast::<PgExprContext>().as_ref())
                })?
            } else {
                0
            };
            *num0 = if sp.rows {
                let mut out = 0i64;
                crate::guard::call_host(|eb| {
                    sift_agg_offset_value_try(tail.skip.cast(), ecx.cast(), &raw mut out, eb)
                })?;
                out
            } else {
                0
            };
        }
        Ok(())
    })
}
