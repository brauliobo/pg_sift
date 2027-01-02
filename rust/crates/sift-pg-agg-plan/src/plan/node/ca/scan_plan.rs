//! Deparse, rewrite, walk, and plan/relation inspection leaves (ported from `postgres/exec/scan/explain.c`).
#![allow(clippy::too_many_arguments)]

use crate::ile::inset::sift_agg_array_ints;
use crate::ile::keys_src::sift_agg_plan_scan_quals;
use crate::ile::periodic_text::sift_agg_periodic_ranges;
use crate::ile::safety::{
    agg_node_has_extern_param, agg_node_may_raise, agg_node_quiet, agg_planned_virtual_expr_may_raise_opt,
};
use crate::ile::util::sift_agg_session_dependent;
use crate::plan::expr::lower::sift_agg_input_add_var;
use crate::plan::host::inlines::sift_int_key;
use crate::plan::join::lookup_found::sift_lookup_reads;
use crate::plan::join::pg::CSiftLookupReads;
use crate::plan::join::shared_dim::sift_dimcache_keyed_identity;
use crate::plan::pb::exports::join::{sift_agg_calendar_step, sift_agg_step_text};
use crate::plan::qual::exports::sift_agg_bq_step;
use crate::plan::qual::granule_bounds::sift_agg_param_value;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::handles::SiftAggInput;
use sift_abi::{PgExplainState, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::host_shims::sift_agg_two_plan_methods_ptr;
use sift_pg_agg_exec::abi::misc::sift_enable_dim_cache;
use sift_pg_agg_exec::two::exec::sift_agg_two_input_states;
use sift_pg_base::guard::write_error;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::guard;
use sift_pg_sys::pg::{
    AccessShareLock, AppendState, BTREE_AM_OID, BitmapAndState, BitmapIndexScan, BitmapOrState, Bitmapset, Const,
    CteScanState, CurrentMemoryContext, CustomScan, CustomScanState, ExplainState, HEAP_TABLE_AM_OID, INDEX_VAR,
    IndexOnlyScanState, IndexScanState, InstrEndLoop, List, MergeAppendState, Node, NodeTag, Param, ParamExternData,
    ParamKind, ParamListInfoData, PlaceHolderVar, PlanState, PlannedStmt, PlannerInfo, RELKIND_RELATION, RangeTblEntry,
    RelFileLocator, RelationData, RelationGetIndexPredicate, RestrictInfo, Scan, ScanDirection, ScanState,
    StringInfoData, SubqueryScanState, TupleDescAttr, TupleDescData, Var, appendStringInfoString, bms_add_member,
    bms_add_range, contain_subplans, copyObjectImpl, datumCopy, deparse_context_for, deparse_context_for_plan_tree,
    deparse_expression, expression_returns_set, expression_tree_mutator_impl, get_rel_name, get_typlenbyval,
    index_close, index_open, initStringInfo, lappend, list_concat_copy, makeConst, nodeToString,
    planstate_tree_walker_impl, pull_var_clause, select_rtable_names_for_explain, set_deparse_context_plan,
};

#[inline]
fn run_err(err: &mut SiftErrBuf, f: impl FnOnce() -> Result<(), SiftError>) -> SiftStatus {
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
fn pg_call<T>(f: impl FnOnce() -> T) -> Result<T, SiftError> {
    guard(f).map_err(SiftError::from)
}

#[inline]
unsafe fn node_tag(n: *const Node) -> NodeTag {
    // SAFETY: caller ensures `n` is non-null and starts with `NodeTag`.
    unsafe { (*n).type_ }
}

#[inline]
unsafe fn list_len(l: *const List) -> c_int {
    // SAFETY: `l` is either null (`NIL`) or a live PG `List`.
    if l.is_null() { 0 } else { unsafe { (*l).length } }
}

#[inline]
unsafe fn list_nth_ptr(l: *const List, idx: usize) -> *mut c_void {
    // SAFETY: caller ensures `l` is non-null and `idx < (*l).length`.
    unsafe { (*(*l).elements.add(idx)).ptr_value }
}

#[repr(C)]
struct ExprRewrite {
    mode: u32,
    relid: u32,
    source: *mut c_void,
}

#[repr(C)]
struct CaPlanWalk {
    mode: u32,
    nodes: *mut c_void,
    loops: u64,
}

unsafe extern "C-unwind" fn ca_mut_m(n: *mut Node, ctx: *mut c_void) -> *mut Node {
    if n.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: PG mutator callback invoked with live `Node` and `ExprRewrite` context.
    unsafe {
        let c = &*(ctx.cast::<ExprRewrite>());
        let tag = node_tag(n);
        if (c.mode == 0 && tag == NodeTag::T_Var)
            || (c.mode == 1 && tag == NodeTag::T_Var && (*n.cast::<Var>()).varno == INDEX_VAR as i32)
        {
            let v = &mut *copyObjectImpl(n.cast()).cast::<Var>();
            if c.mode == 0 && v.varlevelsup == 0 && v.varno == c.relid as i32 {
                v.varno = 1;
                v.varnosyn = 1;
            } else if c.mode == 1 {
                let src = c.source.cast::<RelationData>();
                v.varno = 1;
                v.varnosyn = 1;
                let att = if !src.is_null()
                    && v.varattno > 0
                    && i32::from(v.varattno) <= i32::from((*(*src).rd_index).indnatts)
                {
                    *(*(*src).rd_index).indkey.values.as_ptr().add((v.varattno - 1) as usize)
                } else {
                    v.varattno
                };
                v.varattno = att;
                v.varattnosyn = att;
            }
            return ptr::from_mut(v).cast();
        }
        if (c.mode == 1 && tag == NodeTag::T_Param)
            || (c.mode == 2 && tag == NodeTag::T_Param && (*n.cast::<Param>()).paramkind == ParamKind::PARAM_EXEC)
        {
            let p = &mut *copyObjectImpl(n.cast()).cast::<Param>();
            p.paramkind = ParamKind::PARAM_EXTERN;
            p.paramid += i32::from(c.mode == 2);
            return ptr::from_mut(p).cast();
        }
        if c.mode == 2 && tag == NodeTag::T_PlaceHolderVar {
            return ca_mut_m((*n.cast::<PlaceHolderVar>()).phexpr.cast(), ctx);
        }
        if c.mode == 3 && matches!(tag, NodeTag::T_IntList | NodeTag::T_OidList | NodeTag::T_XidList) {
            return copyObjectImpl(n.cast()).cast();
        }
        if c.mode == 3 && tag == NodeTag::T_Param && (*n.cast::<Param>()).paramkind == ParamKind::PARAM_EXTERN {
            let p = &*n.cast::<Param>();
            let (mut val, mut isnull, mut byval, mut tl) = (0usize, false, false, 0i16);
            if !sift_agg_param_value(c.source.cast(), n.cast(), &raw mut val, &raw mut isnull) {
                return copyObjectImpl(n.cast()).cast();
            }
            get_typlenbyval(p.paramtype, &raw mut tl, &raw mut byval);
            let datum = if isnull { 0 } else { datumCopy(val, byval, i32::from(tl)) };
            return makeConst(p.paramtype, p.paramtypmod, p.paramcollid, i32::from(tl), datum, isnull, byval).cast();
        }
        expression_tree_mutator_impl(n, Some(ca_mut_m), ctx)
    }
}

unsafe extern "C-unwind" fn ca_ps_walk_w(ps: *mut PlanState, ctx: *mut c_void) -> bool {
    // SAFETY: PG planstate walker callback invoked with live `PlanState` and `PlanWalk` context.
    unsafe {
        let c = &mut *(ctx.cast::<CaPlanWalk>());
        let pl = (*ps).plan;
        let tag = node_tag(pl.cast());
        if c.mode == 0 {
            if matches!(
                tag,
                NodeTag::T_SeqScan
                    | NodeTag::T_IndexScan
                    | NodeTag::T_IndexOnlyScan
                    | NodeTag::T_BitmapHeapScan
                    | NodeTag::T_CustomScan
                    | NodeTag::T_FunctionScan
                    | NodeTag::T_SubqueryScan
            ) && (*pl.cast::<Scan>()).scanrelid > 0
            {
                c.nodes = bms_add_member(c.nodes.cast::<Bitmapset>(), (*pl.cast::<Scan>()).scanrelid as c_int).cast();
            }
            return tag != NodeTag::T_SubqueryScan && planstate_tree_walker_impl(ps, Some(ca_ps_walk_w), ctx);
        }
        if c.mode == 1 && tag == NodeTag::T_Limit && !(*ps).instrument.is_null() {
            InstrEndLoop((*ps).instrument);
            c.loops += (*(*ps).instrument).nloops as u64;
            return true;
        }
        if c.mode == 1 {
            planstate_tree_walker_impl(ps, Some(ca_ps_walk_w), ctx)
        } else {
            c.nodes = lappend(c.nodes.cast::<List>(), ps.cast()).cast();
            false
        }
    }
}

pub(super) fn sift_ca_deparse<'a>(
    flag0: bool,
    arg0: PgRef<'a, PlannerInfo>,
    arg1: PgRef<'a, Node>,
    arg2: &mut Option<PgRef<'a, c_char>>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live planner nodes.
        unsafe {
            let r = &*arg0.as_ptr();
            let mut st: PlannedStmt = core::mem::zeroed();
            st.type_ = NodeTag::T_PlannedStmt;
            st.rtable = (*r.parse).rtable;
            if !r.glob.is_null() {
                st.subplans = (*r.glob).subplans;
                st.paramExecTypes = (*r.glob).paramExecTypes;
            }
            let mut m = ExprRewrite { mode: 2, relid: 0, source: ptr::null_mut() };
            let out = pg_call(|| {
                let rewritten = ca_mut_m(arg1.as_ptr(), (&raw mut m).cast());
                let range = bms_add_range(ptr::null_mut(), 1, list_len(st.rtable));
                let names = select_rtable_names_for_explain(st.rtable, range);
                let dpctx = deparse_context_for_plan_tree(&raw mut st, names);
                deparse_expression(rewritten, dpctx, flag0, false)
            })?;
            *arg2 = PgRef::from_raw(out);
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_ca_context<'a>(
    flag0: bool,
    arg0: *mut PgNode,
    arg1: *mut PgNode,
    arg2: &mut PgListRef<'a, Node>,
    oid1: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0`/`arg1` match `ExplainState`/`CustomScanState` (`flag0`) or `Relation` (`!flag0`).
        unsafe {
            let list = pg_call(|| {
                if flag0 {
                    let es = &*arg0.cast::<ExplainState>();
                    let css = &*arg1.cast::<CustomScanState>();
                    set_deparse_context_plan(es.deparse_cxt, css.ss.ps.plan, arg2.as_ptr())
                } else if !arg0.is_null() {
                    let rel = &*arg0.cast::<RelationData>();
                    deparse_context_for((*rel.rd_rel).relname.data.as_ptr(), rel.rd_id)
                } else {
                    deparse_context_for(get_rel_name(oid1), oid1)
                }
            })?;
            *arg2 = PgListRef::from_raw(list);
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_ca_rewrite(
    flag0: bool,
    flag1: bool,
    flag2: bool,
    flag3: bool,
    arg0: PgRef<'_, Node>,
    arg1: PgListRef<'_, Node>,
    arg2: *mut PgNode,
    arg3: &mut *mut PgNode,
    oid1: u32,
    oid2: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live PG nodes.
        unsafe {
            let mut m = ExprRewrite { mode: oid1, relid: oid2, source: arg2.cast() };
            let out: *mut c_void = pg_call(|| {
                let n = if flag1 { ca_mut_m(arg0.as_ptr(), (&raw mut m).cast()) } else { arg0.as_ptr() };
                if flag2 {
                    n.cast()
                } else if flag3 {
                    nodeToString(n.cast()).cast()
                } else {
                    deparse_expression(n, arg1.as_ptr(), flag0, false).cast()
                }
            })?;
            *arg3 = out.cast();
        }
        Ok(())
    })
}

pub(super) fn sift_ca_cut<'a>(
    arg0: PgRef<'a, Node>,
    arg1: PgListRef<'a, Node>,
    arg2: &mut Option<PgRef<'a, c_char>>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` is an `Aggref` node and `arg1` is a deparse context list.
        unsafe {
            let data = pg_call(|| {
                let mut b: StringInfoData = core::mem::zeroed();
                initStringInfo(&raw mut b);
                appendStringInfoString(&raw mut b, deparse_expression(arg0.as_ptr(), arg1.as_ptr(), true, false));
                crate::plan::pb::exports::sift_agg_cut_desc(
                    PgRef::from_raw(&raw mut b),
                    PgRef::from_raw(arg0.as_ptr().cast()),
                );
                b.data
            })?;
            *arg2 = PgRef::from_raw(data);
        }
        Ok(())
    })
}

pub(super) fn sift_ca_step<'a>(
    flag0: bool,
    num0: &mut i64,
    arg0: &mut PgRef<'a, Node>,
    arg1: &mut Option<PgRef<'a, Node>>,
    arg2: &mut Option<PgRef<'a, c_char>>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `*arg0` is a live expression node.
        unsafe {
            let mut col: *const Var = ptr::null();
            let mut loc = false;
            let vs = if flag0 { ptr::null_mut() } else { pg_call(|| pull_var_clause(arg0.as_ptr(), 0))? };
            let first = if !vs.is_null() { list_nth_ptr(vs, 0) } else { ptr::null_mut() };
            let st = if flag0 {
                pg_call(|| sift_agg_bq_step(PgRef::from_raw(arg0.as_ptr().cast())))?
            } else if !first.is_null() {
                let varno = (*first.cast::<Var>()).varno as u32;
                pg_call(|| sift_agg_calendar_step(Some(*arg0), varno, Some(&mut col), Some(&mut loc)))?
            } else {
                0
            };
            *arg1 = PgRef::from_raw(first.cast());
            *arg2 = if st > 0 { PgRef::from_raw(sift_agg_step_text(st)) } else { None };
            *num0 = st;
        }
        Ok(())
    })
}

pub(super) fn sift_ca_walk(
    arg0: &mut PgRef<'_, PlanState>,
    arg1: &mut *mut PgNode,
    arg2: &mut *mut PgNode,
    value0: &mut u64,
    oid1: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `*arg0` is a live `PlanState`.
        unsafe {
            let mut w = CaPlanWalk { mode: oid1, nodes: (*arg1).cast(), loops: 0 };
            pg_call(|| {
                if oid1 == 2 {
                    planstate_tree_walker_impl(arg0.as_ptr(), Some(ca_ps_walk_w), (&raw mut w).cast());
                } else {
                    ca_ps_walk_w(arg0.as_ptr(), (&raw mut w).cast());
                }
            })?;
            *arg1 = ptr::null_mut();
            *arg2 = w.nodes.cast();
            *value0 = w.loops;
        }
        Ok(())
    })
}

pub(super) fn sift_ca_alias<'a>(
    arg0: &mut Option<PgRef<'a, PgNode>>,
    arg1: &mut &'a PgExplainState,
    arg2: &mut Option<PgRef<'a, c_char>>,
    index0: i32,
    oid0: &mut u32,
    oid1: &mut u32,
) -> SiftStatus {
    // SAFETY: `index0` is a 1-based range table index within `es.rtable`.
    unsafe {
        let es = &*(*arg1).as_ptr().cast::<ExplainState>();
        let rte = &*list_nth_ptr(es.rtable, (index0 - 1) as usize).cast::<RangeTblEntry>();
        *arg0 = None;
        *arg2 = PgRef::from_raw((*rte.eref).aliasname);
        *oid0 = 0;
        *oid1 = rte.rtekind.0;
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_reads(
    arg0: PgRef<'_, PlanState>,
    value0: &mut u64,
    value1: &mut u64,
    value2: &mut u64,
    value3: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` is a live `PlanState`.
        unsafe {
            let mut r = CSiftLookupReads::default();
            pg_call(|| sift_lookup_reads(PgRef::from_raw(arg0.as_ptr().cast()), Some(&mut r)))?;
            *value0 = r.read as u64;
            *value1 = r.loaded as u64;
            *value2 = r.index_scans as u64;
            *value3 = r.probes as u64;
        }
        Ok(())
    })
}

pub(super) fn sift_ca_param(
    flag0: &mut bool,
    flag1: &mut bool,
    arg0: PgRef<'_, ParamListInfoData>,
    arg1: PgRef<'_, Param>,
    value0: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live PG parameter descriptors.
        unsafe {
            let pl = &*arg0.as_ptr();
            let p = &*arg1.as_ptr();
            let mut ws: ParamExternData = core::mem::zeroed();
            let prm = if p.paramkind == ParamKind::PARAM_EXTERN && p.paramid >= 1 && p.paramid <= pl.numParams {
                if let Some(fetch) = pl.paramFetch {
                    pg_call(|| fetch(arg0.as_ptr(), p.paramid, false, &raw mut ws))?
                } else {
                    pl.params.as_ptr().add((p.paramid - 1) as usize)
                }
            } else {
                ptr::null()
            };
            let ok = !prm.is_null() && (*prm).ptype == p.paramtype;
            *value0 = if ok { (*prm).value as u64 } else { 0 };
            *flag0 = ok;
            *flag1 = ok && (*prm).isnull;
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_ca_array(
    flag0: &mut bool,
    arg0: &mut *mut PgNode,
    arg1: &mut *mut PgNode,
    arg2: &mut *mut PgNode,
    arg3: &mut *mut PgNode,
    index0: &mut i32,
    oid1: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `err` is provided by `host_result!`.
    run_err(unsafe { &mut *err }, || {
        // SAFETY: `*arg0`..`*arg2` are live PG pointers from `array_ints`.
        unsafe {
            let mut vals: *const i64 = ptr::null();
            let mut n = 0i32;
            let estate = if !(*arg2).is_null() {
                (*(*arg2).cast::<sift_pg_agg_exec::shared::plan::expr_lower::CSiftAggInput>()).estate
            } else {
                ptr::null_mut()
            };
            let ok = pg_call(|| {
                sift_agg_array_ints(
                    &*CurrentMemoryContext.cast(),
                    PgRef::from_raw((*arg0).cast()),
                    oid1,
                    PgRef::from_raw((*arg1).cast()),
                    PgRef::from_raw(estate.cast()),
                    false,
                    Some(&mut vals),
                    Some(&mut n),
                )
            })?;
            *arg0 = ptr::null_mut();
            *arg1 = ptr::null_mut();
            *arg2 = ptr::null_mut();
            *arg3 = vals.cast_mut().cast();
            *index0 = n;
            *flag0 = ok;
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_ca_restriction(
    flag0: &mut bool,
    flag1: &mut bool,
    flag2: &mut bool,
    arg0: *mut *mut PgNode,
    arg1: &mut *mut PgNode,
    arg2: *mut *mut PgNode,
    value0: &mut u64,
    input_b0: bool,
) -> SiftStatus {
    // SAFETY: `*arg0` is either null or a live PG `Node`.
    unsafe {
        let n = (*arg0).cast::<Node>();
        *arg0 = ptr::null_mut();
        let tag = (!n.is_null()).then(|| node_tag(n));
        *arg1 = if tag == Some(NodeTag::T_RestrictInfo) { (*n.cast::<RestrictInfo>()).clause.cast() } else { n.cast() };
        *arg2 = if !n.is_null() && input_b0 { nodeToString(n.cast()).cast() } else { ptr::null_mut() };
        *value0 = if tag == Some(NodeTag::T_Const) { (*n.cast::<Const>()).constvalue as u64 } else { 0 };
        *flag0 = false;
        *flag1 = matches!(tag, Some(NodeTag::T_CaseWhen | NodeTag::T_ArrayExpr));
        *flag2 = tag == Some(NodeTag::T_CaseWhen);
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_integer(num0: &mut i64, value0: u64, oid1: u32, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        *num0 = pg_call(|| sift_int_key(u64::from(oid1), value0))?;
        Ok(())
    })
}

pub(super) fn sift_ca_add_var(
    arg0: &SiftAggInput,
    arg1: PgRef<'_, Var>,
    index0: &mut i32,
    index1: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live.
        unsafe {
            let inp = arg0.as_ptr().cast::<sift_pg_agg_exec::shared::plan::expr_lower::CSiftAggInput>();
            *index0 = pg_call(|| sift_agg_input_add_var(inp, arg1.as_ptr()))?;
            *index1 = if *index0 >= 0 { i32::from((*inp).col[*index0 as usize].scale) } else { 0 };
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_ca_ranges(
    flag0: &mut bool,
    arg0: *mut PgNode,
    arg1: *mut PgNode,
    arg2: *mut PgNode,
    arg3: *mut PgNode,
    arg4: *mut PgNode,
    oid1: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `err` is provided by `host_result!`.
    run_err(unsafe { &mut *err }, || {
        // SAFETY: `arg0`..`arg4` are live PG pointers from `ca::ranges`.
        unsafe {
            *flag0 = pg_call(|| {
                sift_agg_periodic_ranges(
                    &*arg0.cast(),
                    PgRef::from_raw(arg1.cast()),
                    oid1,
                    PgRef::from_raw(arg2.cast()),
                    arg3.cast::<sift_pg_agg_abi::f1_abi_src::SiftAggInputC>().as_mut(),
                    arg4.cast::<sift_pg_agg_abi::core_periodic::CSiftAggRangeSet>().as_mut(),
                )
            })?;
        }
        Ok(())
    })
}

pub(super) fn sift_ca_session(
    flag0: &mut bool,
    flag1: &mut bool,
    flag2: &mut bool,
    flag3: &mut bool,
    flag4: &mut bool,
    flag5: &mut bool,
    input_p0: Option<PgRef<'_, Node>>,
    input_s0: i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `input_p0` is either `None` or a live PG `Node`.
        unsafe {
            *flag0 = if input_s0 == 0 { pg_call(|| sift_agg_session_dependent(input_p0))? } else { false };
            *flag1 = if input_s0 == 1 {
                input_p0.is_some() && pg_call(|| agg_planned_virtual_expr_may_raise_opt(None, input_p0, false))?
            } else {
                false
            };
            *flag2 = if input_s0 == 2 {
                input_p0.is_some_and(|n| {
                    pg_call(|| agg_node_may_raise(Some(n)) || contain_subplans(n.as_ptr())).unwrap_or(true)
                })
            } else {
                false
            };
            *flag3 = false;
            *flag4 = false;
            *flag5 = match input_s0 {
                3 => {
                    let p = input_p0.map_or(ptr::null_mut(), |n| n.as_ptr().cast());
                    pg_call(|| !agg_node_quiet(p) || agg_node_has_extern_param(input_p0))?
                }
                4 => {
                    let p = input_p0.map_or(ptr::null_mut(), |n| n.as_ptr().cast());
                    pg_call(|| !agg_node_quiet(p))?
                }
                _ => false,
            };
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_ca_planstate(
    flag0: &mut bool,
    flag1: &mut bool,
    flag2: &mut bool,
    flag3: &mut bool,
    flag4: &mut bool,
    cost0: &mut f64,
    arg0: *mut *mut PgNode,
    arg1: *mut *mut PgNode,
    arg2: *mut *mut PgNode,
    arg3: *mut *mut PgNode,
    arg4: *mut *mut PgNode,
    arg5: *mut *mut PgNode,
    arg6: *mut *mut PgNode,
    arg7: *mut *mut PgNode,
    index0: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `err` is provided by `host_result!`.
    run_err(unsafe { &mut *err }, || {
        // SAFETY: `*arg0` is a live `PlanState`.
        unsafe {
            let ps = &*(*arg0).cast::<PlanState>();
            let p = &*ps.plan;
            let (mut fl, mut pr) = (ptr::null_mut::<List>(), ptr::null_mut::<List>());
            let qok = *flag3
                && ps.initPlan.is_null()
                && ps.subPlan.is_null()
                && pg_call(|| sift_agg_plan_scan_quals((*arg0).cast(), (&raw mut fl).cast(), (&raw mut pr).cast()))?;
            *arg0 = ptr::null_mut();
            *arg1 = if !ps.state.is_null() { (*ps.state).es_snapshot.cast() } else { ptr::null_mut() };
            *arg2 = ps.lefttree.cast();
            *arg3 = ps.righttree.cast();
            *arg4 = ps.plan.cast();
            *arg5 = if !ps.state.is_null() { (*ps.state).es_plannedstmt.cast() } else { ptr::null_mut() };
            *arg6 = if qok { pg_call(|| list_concat_copy(fl, pr))?.cast() } else { ptr::null_mut() };
            *arg7 =
                if qok { (*ptr::from_ref(ps).cast::<ScanState>()).ss_currentRelation.cast() } else { ptr::null_mut() };
            *index0 = p.type_.0 as i32;
            *cost0 = p.plan_rows;
            *flag0 = sift_enable_dim_cache.load(Ordering::Relaxed);
            *flag1 = !ps.initPlan.is_null() || !ps.subPlan.is_null();
            *flag2 = p.type_ == NodeTag::T_Gather && p.qual.is_null();
            *flag3 = false;
            *flag4 = qok;
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_ca_children(
    flag0: &mut bool,
    flag1: &mut bool,
    flag2: &mut bool,
    flag3: &mut bool,
    arg0: *mut *mut PgNode,
    arg1: *mut *mut PgNode,
    arg2: *mut *mut PgNode,
    arg3: *mut *mut PgNode,
    arg4: *mut *mut PgNode,
    arg5: *mut *mut PgNode,
    index0: &mut i32,
    oid0: &mut u32,
    oid1: &mut u32,
    oid2: &mut u32,
    input_p6: *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `err` is provided by `host_result!`.
    run_err(unsafe { &mut *err }, || {
        // SAFETY: `*arg0` is a live `PlanState`.
        unsafe {
            let ps_p = (*arg0).cast::<PlanState>();
            let ps = &*ps_p;
            let p = &*ps.plan;
            let ps_tag = ps.type_;
            let p_tag = p.type_;
            let mut bis_q: *mut c_void = ptr::null_mut();
            if p_tag == NodeTag::T_BitmapIndexScan {
                let bis = &*ps.plan.cast::<BitmapIndexScan>();
                let ix = pg_call(|| index_open(bis.indexid, AccessShareLock as i32))?;
                let pred = pg_call(|| RelationGetIndexPredicate(ix))?;
                bis_q = pg_call(|| list_concat_copy(bis.indexqualorig, pred))?.cast();
                pg_call(|| index_close(ix, AccessShareLock as i32))?;
            }
            *arg0 = ptr::null_mut();
            *arg1 = match ps_tag {
                NodeTag::T_SubqueryScanState => (*ps_p.cast::<SubqueryScanState>()).subplan.cast(),
                NodeTag::T_CteScanState => (*ps_p.cast::<CteScanState>()).cteplanstate.cast(),
                NodeTag::T_AppendState => (*ps_p.cast::<AppendState>()).appendplans.cast(),
                NodeTag::T_MergeAppendState => (*ps_p.cast::<MergeAppendState>()).mergeplans.cast(),
                NodeTag::T_BitmapAndState => (*ps_p.cast::<BitmapAndState>()).bitmapplans.cast(),
                NodeTag::T_BitmapOrState => (*ps_p.cast::<BitmapOrState>()).bitmapplans.cast(),
                NodeTag::T_IndexScanState => (*ps_p.cast::<IndexScanState>()).iss_RelationDesc.cast(),
                NodeTag::T_IndexOnlyScanState => (*ps_p.cast::<IndexOnlyScanState>()).ioss_RelationDesc.cast(),
                _ => ptr::null_mut(),
            };
            *arg2 = if matches!(
                ps_tag,
                NodeTag::T_ScanState
                    | NodeTag::T_SeqScanState
                    | NodeTag::T_IndexScanState
                    | NodeTag::T_IndexOnlyScanState
                    | NodeTag::T_BitmapHeapScanState
            ) {
                (*ps_p.cast::<ScanState>()).ss_currentRelation.cast()
            } else {
                ptr::null_mut()
            };
            *arg3 = if p_tag == NodeTag::T_CustomScan
                && (*ps.plan.cast::<CustomScan>()).methods.cast::<c_void>() == sift_agg_two_plan_methods_ptr()
            {
                pg_call(|| sift_agg_two_input_states(ps_p.cast::<sift_abi::PgCustomScanState>().as_ref()))?.cast()
            } else {
                ptr::null_mut()
            };
            *arg4 = bis_q.cast();
            *arg5 = if !input_p6.is_null() {
                pg_call(|| sift_dimcache_keyed_identity(PgRef::from_raw(ps_p), PgListRef::from_raw(input_p6.cast())))?
                    .cast()
            } else {
                ptr::null_mut()
            };
            *oid0 = 0;
            *oid1 = if ps_tag == NodeTag::T_SubqueryScanState {
                3
            } else if p_tag == NodeTag::T_BitmapHeapScan {
                4
            } else if ps_tag == NodeTag::T_AppendState {
                5
            } else if ps_tag == NodeTag::T_MergeAppendState {
                6
            } else if matches!(p_tag, NodeTag::T_HashJoin | NodeTag::T_MergeJoin) {
                7
            } else if ps_tag == NodeTag::T_NestLoopState {
                8
            } else if ps_tag == NodeTag::T_LimitState {
                9
            } else if matches!(ps_tag, NodeTag::T_IndexScanState | NodeTag::T_IndexOnlyScanState) {
                10
            } else if ps_tag == NodeTag::T_CteScanState {
                11
            } else if matches!(
                p_tag,
                NodeTag::T_Gather
                    | NodeTag::T_GatherMerge
                    | NodeTag::T_Agg
                    | NodeTag::T_Unique
                    | NodeTag::T_Sort
                    | NodeTag::T_IncrementalSort
                    | NodeTag::T_Material
                    | NodeTag::T_Memoize
                    | NodeTag::T_Result
                    | NodeTag::T_Hash
            ) {
                2
            } else {
                0
            };
            *oid2 = match p_tag {
                NodeTag::T_BitmapAnd => 2,
                NodeTag::T_BitmapOr => 3,
                _ => 0,
            };
            *index0 = match ps_tag {
                NodeTag::T_AppendState => (*ps_p.cast::<AppendState>()).as_nplans,
                NodeTag::T_MergeAppendState => (*ps_p.cast::<MergeAppendState>()).ms_nplans,
                NodeTag::T_BitmapAndState => (*ps_p.cast::<BitmapAndState>()).nplans,
                NodeTag::T_BitmapOrState => (*ps_p.cast::<BitmapOrState>()).nplans,
                _ => 0,
            };
            *flag0 = p.qual.is_null()
                && p.initPlan.is_null()
                && ps.subPlan.is_null()
                && !p.parallel_aware
                && ps.chgParam.is_null();
            *flag1 = ps_tag == NodeTag::T_SubqueryScanState && pg_call(|| expression_returns_set(p.targetlist.cast()))?;
            *flag2 = !ps.state.is_null()
                && (!(*ps.state).es_epq_active.is_null()
                    || (*ps.state).es_direction != ScanDirection::ForwardScanDirection);
            *flag3 = p.parallel_aware;
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_ca_predicate(
    flag0: &mut bool,
    arg0: *mut *mut PgNode,
    arg1: *mut *mut PgNode,
    arg2: *mut *mut PgNode,
    arg3: *mut *mut PgNode,
    arg4: *mut *mut PgNode,
    arg5: *mut *mut PgNode,
    index0: &mut i32,
    index1: &mut i32,
    oid0: &mut u32,
    oid1: &mut u32,
    oid2: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `err` is provided by `host_result!`.
    run_err(unsafe { &mut *err }, || {
        // SAFETY: `*arg0` and `*arg1` are live heap and btree `Relation`s; `*arg4`/`*arg5` are writable `RelFileLocator`s.
        unsafe {
            let h = &*(*arg0).cast::<RelationData>();
            let bt = (*arg1).cast::<RelationData>();
            let d = h.rd_att;
            *(*arg4).cast::<RelFileLocator>() = h.rd_locator;
            *(*arg5).cast::<RelFileLocator>() = (*bt).rd_locator;
            *arg0 = ptr::null_mut();
            *arg1 = ptr::null_mut();
            *arg2 = pg_call(|| RelationGetIndexPredicate(bt))?.cast();
            *arg3 = d.cast();
            *oid0 = 0;
            *oid1 = (*d).tdtypeid;
            *oid2 = if !(*d).constr.is_null() { u32::from((*(*d).constr).num_defval) } else { 0 };
            *index0 = (*d).natts;
            *index1 = (*d).tdtypmod;
            *flag0 = (*h.rd_rel).relkind == RELKIND_RELATION as c_char
                && (*h.rd_rel).relam == HEAP_TABLE_AM_OID
                && (*(*bt).rd_rel).relam == BTREE_AM_OID
                && (*(*bt).rd_index).indisvalid;
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_ca_attr(
    flag0: &mut bool,
    flag1: &mut bool,
    flag2: &mut bool,
    flag3: &mut bool,
    arg0: *mut PgNode,
    index0: &mut i32,
    index1: &mut i32,
    oid0: &mut u32,
    oid1: &mut u32,
    oid2: &mut u32,
    oid3: &mut u32,
    oid4: &mut u32,
) -> SiftStatus {
    // SAFETY: `arg0` is a live `TupleDesc` and `*index0` is a valid 0-based attribute index.
    unsafe {
        let fa = &*TupleDescAttr(arg0.cast::<TupleDescData>(), *index0 as usize);
        *oid0 = 0;
        *oid1 = fa.atttypid;
        *oid2 = fa.attcollation;
        *oid3 = u32::from(fa.attgenerated as u8);
        *oid4 = u32::from(fa.attidentity as u8);
        *index0 = 0;
        *index1 = fa.atttypmod;
        *flag0 = fa.attnotnull;
        *flag1 = fa.attisdropped;
        *flag2 = fa.atthasdef;
        *flag3 = fa.atthasmissing;
    }
    SiftStatus::Ok
}
