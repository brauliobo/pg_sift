//! Live C-ABI cutover for FIFO, lateral registration, window tlist rewrite,
//! pg_exec lifecycle, builtin proc syscache, cube/linear/numeric-paths, and
//! OSA mode/ship (replaces `src/host_pg/agg_exec_misc.c`).
use crate::hooks::{agg_preagg_star_ok_inner, agg_spec_cubeable_inner, pg_fields, sift_agg_pgexpr_item};
use crate::plan::node::{
    ca::{self, CustomOp, EvalOp},
    snapshot,
};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, PgList, PgNode};
use sift_pg_agg_abi::core_expr_str;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgOidList, PgRef};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg::{Const, Node, OpExpr, Plan, PlanState, TargetEntry, Var, WindowFunc};

use sift_agg_vexpr::agg_root::{BuiltinProcEntry, classify_builtin_pair, is_volatile_quiet_name, parse_pg_int_op};
use sift_host::SiftError;

use super::{
    INT2OID, INT4OID, INT8OID, NUMERICOID, SAGG_AVG, SAGG_SRC_ATTR, SAGG_SUM, SVD_PG_EXPR, pg_alloc_cx, pg_bms_add,
    pg_lappend, pg_lappend_oid, pg_list_len, pg_list_nth, rs_out, rs_void,
};
use crate::plan::group::root::{builtin_cache_lookup, builtin_cache_store};
use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::core_cube_approx::CSiftAggLinear;
use sift_pg_agg_abi::externs::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;

/* ---- 1. Tuplestore FIFO (agg/ffi.h) ---- */

pub use sift_pg_agg_abi::stream_exec::CSiftAggFifo;

use sift_pg_agg_abi::externs::{tuplestore_begin_heap, tuplestore_end, work_mem};
use sift_pg_agg_abi::pwt_pg_leaves::c_try;
use sift_pg_sys::pg::{tuplestore_clear, tuplestore_putvalues};

pub unsafe extern "C" fn sift_agg_fifo_open(f: *mut CSiftAggFifo, query_cx: *mut HostMemCtx) {
    rs_void(|| unsafe {
        let _query = sift_pg_base::pg::PgMcxtGuard::switch(query_cx);
        let row_cx = c_try(|| {
            sift_pg_sys::pg::AllocSetContextCreateInternal(query_cx.cast(), c"sift agg tuple".as_ptr(), 0, 1024, 8192)
        })?;
        let store = c_try(|| tuplestore_begin_heap(false, false, work_mem.max(1024)))?;
        f.write(CSiftAggFifo { row_cx: row_cx.cast(), store: store.cast() });
        Ok(())
    });
}

pub unsafe extern "C" fn sift_agg_fifo_put(
    f: *mut CSiftAggFifo,
    desc: *mut c_void,
    values: *const usize,
    isnull: *const bool,
) {
    rs_void(|| unsafe {
        c_try(|| tuplestore_putvalues((*f).store.cast(), desc.cast(), values.cast(), isnull))?;
        sift_r3_mcxt_reset((*f).row_cx);
        Ok(())
    });
}

pub unsafe extern "C" fn sift_agg_fifo_get(f: *mut CSiftAggFifo, slot: *mut c_void) -> *mut c_void {
    rs_out(|| unsafe {
        let store = (*f).store;
        let found = {
            let cx = sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx(store.cast());
            let _context = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            c_try(|| super::direct::tuplestore_gettupleslot(store, true, false, slot.cast()))?
        };
        if found {
            return Ok(slot);
        }
        c_try(|| tuplestore_clear(store.cast()))?;
        Ok(ptr::null_mut())
    })
}

pub unsafe extern "C" fn sift_agg_fifo_clear(f: *mut CSiftAggFifo) {
    rs_void(|| unsafe { c_try(|| tuplestore_clear((*f).store.cast())) });
}

pub unsafe fn sift_agg_fifo_close(f: *mut CSiftAggFifo) {
    rs_void(|| unsafe {
        let fifo = &mut *f;
        if !fifo.store.is_null() {
            c_try(|| tuplestore_end(fifo.store.cast()))?;
            fifo.store = ptr::null_mut();
        }
        if !fifo.row_cx.is_null() {
            sift_r3_mcxt_delete(fifo.row_cx);
            fifo.row_cx = ptr::null_mut();
        }
        Ok(())
    });
}

/* ---- 3. Window EXPLAIN tlist rewrite (agg/win/ffi.h) ---- */

pub unsafe fn sift_agg_window_finish_tlist(plan: *mut sift_abi::handles::SiftPlanSnapshot) {
    unsafe {
        rs_void(|| {
            let Some(plan_r) = PgRef::<Plan>::from_raw(plan.cast()) else {
                return Ok(());
            };
            if !ca::custom_op(CustomOp::IsWindowPlan(plan_r))?.0 {
                return Ok(());
            }
            let p1 = snapshot::plan_details(plan.cast())?;
            let orig_tlist = PgListRef::<Node>::from_raw(p1.keys.cast());
            let mut out_tlist = ptr::null_mut();
            for te in orig_tlist.of::<TargetEntry>() {
                let expr_r = PgRef::<Node>::from_raw(pg_fields::target_expr(te.as_ptr().cast()).cast());
                let new_expr = if let Some(wf) = expr_r.and_then(PgRef::cast::<WindowFunc>) {
                    let mut a_args = ptr::null_mut();
                    let mut a_types = ptr::null_mut();
                    for (j, arg) in wf.args().iter().enumerate() {
                        let Some(arg) = arg else { continue };
                        let te_arg = ca::entry_op(false, false, true, None, Some(arg), (j + 1) as i32, 0, 0, 0, 0, 0)?;
                        a_args = pg_lappend(a_args, te_arg.cast())?.cast();
                        a_types = pg_lappend_oid(a_types, native_ast::expr_type(arg.as_ptr().cast())? as u32)?.cast();
                    }
                    PgRef::from_raw(ca::aggref(
                        wf.winstar(),
                        wf.aggfilter(),
                        PgListRef::from_raw(a_args.cast()),
                        PgOidList::from_raw(a_types.cast()),
                        PgListRef::NIL,
                        wf.location(),
                        wf.winfnoid(),
                        wf.wintype(),
                        wf.wincollid(),
                        wf.inputcollid(),
                    )?)
                } else {
                    None
                };
                let (_, _, targets, _) = ca::custom_op(CustomOp::CopyTargetEntry(te, new_expr))?;
                out_tlist = pg_lappend(out_tlist, targets.cast())?.cast();
            }
            ca::custom_op(CustomOp::SetScanTlist(plan_r, PgListRef::from_raw(out_tlist.cast())))?;
            Ok(())
        });
    }
}

/* ---- 4. Spec PG ExprState lifecycle (agg/ffi.h) ---- */

pub use sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec;

pub fn exec_begin_res(spec: &mut CSiftAggSpec, ps: PgRef<'_, PlanState>) -> Result<(), SiftError> {
    unsafe {
        let (qual, qual_uncast, heap_qual, cx_raw) = ca::quals(true, spec, ps, None)?;
        let cx = McxtRef::from_raw(cx_raw);
        let x =
            pg_alloc_cx(cx_raw, size_of::<CSiftAggExec>(), align_of::<CSiftAggExec>(), true)?.cast::<CSiftAggExec>();
        let pgexpr = spec.pgexpr;
        let nitems = pg_list_len(crate::pg::planner_node(&pgexpr.cast()))?;
        let items = pg_alloc_cx(cx_raw, nitems.max(1) * size_of::<*mut PgNode>(), 8, true)?.cast::<*mut PgNode>();
        let x_ref = &mut *x;
        x_ref.ps = ps.as_ptr().cast();
        x_ref.qual = qual.cast();
        x_ref.qual_uncast = qual_uncast.cast();
        x_ref.heap_qual = heap_qual.cast();
        x_ref.item = items.cast();
        for (i, item) in sift_pg_base::pg::ast::list_iter_ptr::<PgList>(pgexpr.cast()).take(nitems).enumerate() {
            let e0 = pg_list_nth(crate::pg::planner_list(&item.cast()), 0)?.as_ptr().cast::<sift_abi::PgNode>();
            if super::direct::pgexpr_exec(PgRef::from_raw(e0))? {
                let oa = ca::expression(spec, cx, ps, i as i32)?;
                sift_pg_base::guard::opt_slice_mut(items, nitems)[i] = oa.cast();
            }
        }
        if let Some(extension) = spec.ext.as_ref() {
            let jexpr = PgListRef::<Node>::from_raw(extension.jexpr.cast());
            let nj = jexpr.len();
            let mut joined: *mut *mut PgNode = ptr::null_mut();
            for (i, e) in jexpr.iter().enumerate() {
                if let Some(e_ref) = e
                    && super::direct::pgexpr_exec(PgRef::from_raw(e_ref.as_ptr().cast()))?
                {
                    if joined.is_null() {
                        joined = pg_alloc_cx(cx_raw, nj * size_of::<*mut PgNode>(), 8, true)?.cast::<*mut PgNode>();
                        x_ref.joined = joined.cast();
                    }
                    let (_, ka) = ca::eval(EvalOp::NewKeyExpr(cx, ps, extension, e_ref))?;
                    sift_pg_base::guard::opt_slice_mut(joined, nj)[i] = ka.cast();
                }
            }
        }
        spec.exec = x.cast();
        Ok(())
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exec_begin(spec: *mut CSiftAggSpec, ps: *mut c_void) {
    rs_void(|| unsafe {
        let ps = PgRef::from_raw(ps.cast()).ok_or_else(|| SiftError::invariant("missing plan state"))?;
        exec_begin_res(&mut *spec, ps)
    });
}

pub fn exec_reset_res(spec: Option<&CSiftAggSpec>) -> Result<(), SiftError> {
    let Some(spec) = spec else {
        return Ok(());
    };
    if spec.exec.is_null() {
        return Ok(());
    }
    unsafe {
        let reset_arr = |arr: *mut *mut PgNode, list: *const PgList| -> Result<(), SiftError> {
            if !arr.is_null() {
                for &expr in
                    crate::guard::opt_slice(arr, pg_list_len(crate::pg::planner_node(&list.cast_mut().cast()))?)
                {
                    snapshot::reset_expr_cache(PgRef::from_raw(expr))?;
                }
            }
            Ok(())
        };
        let x = &*spec.exec.cast::<CSiftAggExec>();
        for p in [x.qual, x.qual_uncast] {
            snapshot::reset_expr_cache(PgRef::from_raw(p.cast()))?;
        }
        reset_arr(x.item.cast(), spec.pgexpr.cast())?;
        if let Some(ext) = spec.ext.as_ref() {
            if !x.joined.is_null() {
                for &key in crate::guard::opt_slice(x.joined, pg_list_len(crate::pg::planner_node(&ext.jexpr.cast()))?)
                {
                    snapshot::reset_key(PgRef::from_raw(key.cast()))?;
                }
            }
            reset_arr(x.map_joined.cast(), ext.jexpr.cast())?;
            reset_arr(x.map_resid.cast(), ext.resid.cast())?;
        }
        Ok(())
    }
}

pub unsafe extern "C" fn sift_agg_exec_context(spec: *const CSiftAggSpec) -> *mut c_void {
    rs_out(|| unsafe { Ok(ca::eval(EvalOp::CreateExprCtx(&*spec))?.1) }).cast()
}

pub fn exec_rebind_vqual_res(spec: &mut CSiftAggSpec, cx: McxtRef<'_>) -> Result<(), SiftError> {
    if spec.exec.is_null() {
        return Ok(());
    }
    unsafe {
        let old_x = *spec.exec.cast::<CSiftAggExec>();
        let ps =
            PgRef::<PlanState>::from_raw(old_x.ps.cast()).ok_or_else(|| SiftError::invariant("missing plan state"))?;
        let x = pg_alloc_cx(cx.as_ptr(), size_of::<CSiftAggExec>(), align_of::<CSiftAggExec>(), false)?
            .cast::<CSiftAggExec>();
        let (qual, qual_uncast, _, _) = ca::quals(false, spec, ps, Some(cx))?;
        x.write(CSiftAggExec { qual: qual.cast(), qual_uncast: qual_uncast.cast(), ..old_x });
        spec.exec = x.cast();
        Ok(())
    }
}

/* ---- 5. Builtin proc syscache leaf (agg/ffi.h) ---- */

pub(crate) fn lookup_builtin_proc(fid: u32) -> Result<BuiltinProcEntry, SiftError> {
    unsafe extern "C" {
        fn sift_ca_generation(value0: *mut u64) -> sift_abi::SiftStatus;
    }
    let mut epoch = 0u64;
    // SAFETY: `sift_ca_generation` only reads the current proc-memo generation counter.
    let _ = unsafe { sift_ca_generation(&raw mut epoch) };
    let slot = match builtin_cache_lookup(fid, epoch) {
        Ok(hit) => return Ok(hit),
        Err(s) => s,
    };
    let known = ca::procedure(fid)?;
    let entry = BuiltinProcEntry {
        fid,
        epoch,
        prorettype: known.result,
        cls: classify_builtin_pair(&known.name, &known.source),
        provolatile: known.volatility,
        proretset: known.gives_set,
        vol_quiet_noargs: known.volatility == b'v' && is_volatile_quiet_name(&known.source),
    };
    builtin_cache_store(slot, entry);
    Ok(entry)
}

/* ---- 6. Cube / Linear / Numeric Paths (agg/ffi.h) ---- */

pub unsafe extern "C" fn sift_agg_preagg_star_ok(spec: *const CSiftAggSpec) -> bool {
    unsafe { agg_preagg_star_ok_inner(spec.as_ref()) }
}

pub unsafe fn sift_agg_spec_cubeable(spec: *const CSiftAggSpec, sketches: bool, paths: bool, sets: bool) -> bool {
    unsafe { agg_spec_cubeable_inner(spec.as_ref(), sketches, paths, sets) }
}

#[inline]
const fn oid_is_int(oid: u32) -> bool {
    matches!(oid, INT2OID | INT4OID | INT8OID)
}

pub unsafe fn sift_agg_agg_linear(
    spec_ptr: *const CSiftAggSpec,
    a_ptr: *const CSiftAggCall,
    lin_ptr: *mut CSiftAggLinear,
) -> bool {
    unsafe {
        rs_out(|| {
            // SAFETY: caller guarantees `spec_ptr`, `a_ptr`, `lin_ptr` are valid.
            let (spec, a) = (&*spec_ptr, &*a_ptr);
            if a.arg.derive <= 0 || (a.kind != SAGG_SUM && a.kind != SAGG_AVG) {
                return Ok(false);
            }
            let d = &spec.derive[(a.arg.derive - 1) as usize];
            if d.kind != SVD_PG_EXPR {
                return Ok(false);
            }
            let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
            {
                sift_agg_pgexpr_item(spec_ptr, d as *const core_expr_str::CSiftAggDerive, &mut it);
            }
            if it.nin != 1 || it.col[0].src != SAGG_SRC_ATTR || it.col[0].jleaf != 0 || !oid_is_int(it.col[0].typid) {
                return Ok(false);
            }
            let Some(op) = PgRef::<Node>::from_raw(it.expr.cast()).and_then(PgRef::cast::<OpExpr>) else {
                return Ok(false);
            };
            let args = op.args();
            let res_type = native_ast::expr_type(it.expr.cast())? as u32;
            if args.len() != 2 || !oid_is_int(res_type) {
                return Ok(false);
            }
            let fa = ca::column_op(1, 0, 0, 0, op.opfuncid(), 0)?;
            if fa.arg1.is_null() {
                return Ok(false);
            }
            let o = parse_pg_int_op(CStr::from_ptr(fa.arg1.cast::<c_char>()).to_str().unwrap_or(""));
            if o == 0 {
                return Ok(false);
            }
            let (Some(l), Some(r)) = (args.get(0), args.get(1)) else {
                return Ok(false);
            };
            let (var, k_node, var_left) = match (l.cast::<Var>(), r.cast::<Const>(), l.cast::<Const>(), r.cast::<Var>())
            {
                (Some(v), Some(c), _, _) => (v, c, true),
                (_, _, Some(c), Some(v)) => (v, c, false),
                _ => return Ok(false),
            };
            if k_node.constisnull() || !oid_is_int(k_node.consttype()) || !oid_is_int(var.vartype()) {
                return Ok(false);
            }
            let kv = match k_node.consttype() {
                INT2OID => i64::from(k_node.constvalue() as i16),
                INT4OID => i64::from(k_node.constvalue() as i32),
                _ => k_node.constvalue() as i64,
            };
            if o == b'-' && var_left && kv == i64::MIN {
                return Ok(false);
            }
            *lin_ptr = CSiftAggLinear {
                mul: if o == b'*' {
                    kv
                } else if o == b'-' && !var_left {
                    -1
                } else {
                    1
                },
                add: if o == b'*' {
                    0
                } else if o == b'+' || !var_left {
                    kv
                } else {
                    -kv
                },
                r#type: res_type,
            };
            Ok(true)
        })
    }
}

pub(crate) fn numeric_paths(
    spec: &CSiftAggSpec,
    exact: PgIntList<'_>,
) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    let mut paths = ptr::null_mut();
    for leaf in exact {
        paths = pg_bms_add(paths, leaf)?.cast();
    }
    for a in &*spec.calls {
        if a.arg.typid == NUMERICOID && a.arg.jleaf > 0 {
            paths = pg_bms_add(paths, i32::from(a.arg.jleaf - 1))?.cast();
        }
    }
    Ok(paths)
}
