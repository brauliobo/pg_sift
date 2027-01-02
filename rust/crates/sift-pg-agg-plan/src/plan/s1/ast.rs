use super::{op_d, u2p};
use crate::hooks::sift_agg_osa_eligible;
use crate::pg::{NodeOpt, node_ptr, opt_abi, planner_ints, planner_node, required_node};
use crate::plan::bridge::ast_helpers;
use crate::plan::cte::cols_api;
use crate::plan::cte::exports::sift_agg_plan_read_column;
use crate::plan::host::client::{
    fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, list_length, list_node, node_tags, read,
};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{copy_string, new_node, pack};
use crate::plan::host::{inspect, pg, snapshot};
use crate::plan::pb::exports::sift_agg_float_factor_sum;
use crate::plan::tail::rows_out::placeholder_strip_strict;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg::{McxtOps, McxtRef};
unsafe extern "C" {
    fn record_plan_function_dependency(root: *mut sift_abi::HostPlannerInfo, funcid: u32);
}
pub fn make_boolean_test(a0: u64, a1: u64) -> Result<u64, SiftError> {
    new_node(9, [(FD_NULLTEST_ARG, a0), (FD_NULLTEST_NULLTESTTYPE, a1), (FD_NULLTEST_LOCATION, (-1i64) as u64)])
        .map(|n| n.as_ptr())
        .map(|n| n as usize as u64)
}
pub fn make_null_test(a0: u64, a1: u64, fl: i64) -> Result<u64, SiftError> {
    let (tag, arg, kind, location, offset) =
        { (10, FD_BOOLEANTEST_ARG, FD_BOOLEANTEST_BOOLTESTTYPE, FD_BOOLEANTEST_LOCATION, fl) };
    new_node(tag, [(arg, a0), (kind, a1), (location, offset as u64)]).map(|node| node.as_ptr() as usize as u64)
}
pub fn make_case<'pg>(
    memory: McxtRef<'pg>,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let n = new_node(
            11,
            [
                (FD_CASEEXPR_CASETYPE, a0),
                (FD_CASEEXPR_CASECOLLID, a1),
                (FD_CASEEXPR_ARGS, a2),
                (FD_CASEEXPR_DEFRESULT, a3),
            ],
        )?
        .as_ptr();
        fd_set(n, FD_CASEEXPR_ARG, a4);
        fd_set(n, FD_CASEEXPR_LOCATION, (-1i64) as u64);
        unsafe { sift_pg_base::pg::planner::live(n) }
    })
}
pub fn make_function(a0: u64, a1: u64, a2: NodeOpt<'_>) -> Result<u64, SiftError> {
    pg::make_func(a0, a1, a2.as_ptr(), 0, 0, 0).map(|n| n as usize as u64)
}
pub fn type_native(a0: u64) -> Result<(u64, u64), SiftError> {
    let nat = u64::from(crate::plan::node::datum::type_native(a0 as u32)?);
    Ok((nat, if nat != 0 { u64::from(crate::plan::node::datum::result_vec_type(a0 as u32)?) } else { 0 }))
}
pub fn type_layout(a0: u64) -> Result<u64, SiftError> {
    let ap = pg::type_layout(a0 as u32)?;
    Ok(((ap.len as u16) as u64) | ((ap.byval & 1) << 16))
}
pub fn aggscoperoute_next_fields<'pg>(a0: NodeOpt<'pg>) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    let nxt = fd_ptr(a0.as_ptr(), FD_SIFTAGGSCOPEROUTE_NEXT);
    let ks = fd_ptr(a0.as_ptr(), FD_SIFTAGGSCOPEROUTE_KEYS);
    Ok(unsafe { (PgRef::from_raw(nxt), PgRef::from_raw(ks)) })
}
pub fn copy<'pg>(memory: McxtRef<'pg>, a0: NodeOpt<'_>, i0: i64) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let v = pg::ast_copy(a0.as_ptr())?;
        let ap = pg::type_base(read::var_type(v) as u32)?;
        fd_set(v, FD_VAR_VARNO, 1);
        fd_set(v, FD_VAR_VARNOSYN, 1);
        fd_set(v, FD_VAR_VARATTNO, i0 as u64);
        fd_set(v, FD_VAR_VARATTNOSYN, i0 as u64);
        fd_set(v, FD_VAR_VARTYPE, ap);
        unsafe { sift_pg_base::pg::planner::live(v) }
    })
}
pub fn ast_u2p(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    if !pg::resolve_column(a0.as_ptr(), a1.as_ptr(), true, a2.as_ptr())? {
        return Ok((0, 0));
    }
    Ok((1, crate::plan::host::inlines::sift_agg_col_input_attno(unsafe { PgRef::from_raw(a2.as_ptr().cast()) }) as u64))
}
pub fn append_int<'pg>(
    memory: McxtRef<'pg>,
    a0: NodeOpt<'_>,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let mut l = a0.as_ptr();
        for x in [a1, a2, a3, a4, a5] {
            l = pg::append_int(l, x as i32 as i64)?;
        }
        unsafe { sift_pg_base::pg::planner::live(l) }
    })
}
pub fn store_settings() -> Result<u64, SiftError> {
    let settings = snapshot::store_settings();
    Ok((settings.block_limits >> 16) & 0xFFFF)
}
pub fn copy_entry<'pg>(
    memory: McxtRef<'pg>,
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let cp = pg::copy_entry(a0)?;
        fd_set_ptr(cp, FD_TARGETENTRY_EXPR, a1.as_ptr());
        unsafe { sift_pg_base::pg::planner::live(cp) }
    })
}
pub fn numeric_key(a0: u64, i0: i64) -> Result<(u64, u64), SiftError> {
    let ap = pg::numeric_key(a0, 0, i0)?;
    Ok((ap.key, ap.lo as u64))
}
pub fn single_item_list(a0: u64) -> Result<u64, SiftError> {
    let value: Result<*mut PgNode, SiftError> = Ok(pg::list1(u2p(a0))?);
    Ok((value?) as usize as u64)
}
pub fn booleantest_arg_fields(a0: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let arg = fd_get(a0.as_ptr(), FD_BOOLEANTEST_ARG);
    let bt = fd_get(a0.as_ptr(), FD_BOOLEANTEST_BOOLTESTTYPE);
    Ok((bt, arg))
}
pub fn ast_append_int(a0: u64, a1: u64) -> Result<u64, SiftError> {
    let value: Result<*mut PgNode, SiftError> = Ok(pg::append_int(u2p(a0), a1 as i32 as i64)?);
    Ok((value?) as usize as u64)
}
#[derive(Copy, Clone, Debug)]
pub struct ArrayInfo {
    pub values: *mut PgNode,
    pub nulls: *mut PgNode,
    pub count: usize,
    pub elem_type: u32,
    pub array: *mut PgNode,
}
pub fn array_info(a0: u64) -> Result<ArrayInfo, SiftError> {
    let ap = pg::array_info(a0)?;
    let (arr, et) = (ap.array, ap.element);
    let da = sift_pg_base::pg::planner::deconstruct(unsafe { sift_pg_base::pg::planner::live(arr)? })?;
    Ok(ArrayInfo {
        values: da.values.cast(),
        nulls: da.nulls.cast(),
        count: da.count as u32 as usize,
        elem_type: et as u32,
        array: arr,
    })
}
pub fn make_var(a0: u64, a1: u64, a2: u64, i0: i64, i1: i64) -> Result<u64, SiftError> {
    let value: Result<*mut PgNode, SiftError> = Ok(pg::make_var(a0, i0, a1, i1, a2, 0)?);
    Ok((value?) as usize as u64)
}
pub fn param_or_const_value(a0: u64, a1: u64, a2: u64, i0: i64) -> Result<(u64, u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p = [a0, a1, a2].map(u2p), i = [i0]);
    let r = op_d(1, ap)?;
    Ok((r.action, r.value, r.flags))
}
pub fn free_list(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let _ = pg::free_list(a0.as_ptr())?;
    Ok(0)
}
pub fn pg_layout() -> Result<u64, SiftError> {
    let encoding = snapshot::planner_constants().encoding;
    Ok(u64::from(encoding & (1 << 16) != 0 || (encoding >> 24) & 0xff == 1))
}
pub fn spec_column(
    spec: &sift_pg_agg_abi::agg::CSiftAggSpec,
    ty: u32,
    typmod: i32,
    attno: i32,
) -> Result<sift_pg_agg_abi::core_expr_str::CSiftAggCol, SiftError> {
    let mut col = sift_pg_agg_abi::core_expr_str::CSiftAggCol::default();
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [ptr::from_ref(spec).cast_mut().cast::<PgNode>(), ptr::from_mut(&mut col).cast::<PgNode>()],
        u[1] = [u64::from(ty), typmod as u32 as u64],
        i = [14, i64::from(attno)]
    );
    op_d(10, ap)?;
    Ok(col)
}
pub fn packed_bytes(a0: u64, a1: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let ap = pg::packed_bytes(a0)?;
    let len = ap.len as u32;
    let dst = pg::context_alloc(a1.as_ptr(), u64::from(len.max(1)))?;
    if len > 0 {
        unsafe { sift_pg_base::guard::copy_opt(ap.data.cast::<u8>(), dst.cast::<u8>(), len as usize) };
    }
    Ok((crate::pg::p2u(dst), u64::from(len)))
}
pub fn op_strategies<'pg>(memory: McxtRef<'pg>, a0: u64) -> Result<NodeOpt<'pg>, SiftError> {
    memory.switch(|| crate::plan::host::inlines::sift_op_strategies(a0).map(crate::plan::fields::list_node))
}
pub fn widen(a0: u64) -> Result<u64, SiftError> {
    let ap = pg::widen(a0)?;
    Ok(ap.to_bits())
}
pub fn free(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: NodeOpt<'_>, a3: u64) -> Result<(), SiftError> {
    let _ = pg::free(a0.as_ptr())?;
    let _ = pg::free(a1.as_ptr())?;
    if a2.as_ptr() != u2p(a3) {
        let _ = pg::free(a2.as_ptr())?;
    }
    Ok(())
}
pub fn make_or(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let value: Result<*mut PgNode, SiftError> = Ok(pg::ast_make_or(a0.as_ptr())?);
    Ok((value?) as usize as u64)
}
pub fn mutate_vars_state<'pg>(
    memory: McxtRef<'pg>,
    a0: NodeOpt<'_>,
    a2: NodeOpt<'_>,
) -> Result<NodeOpt<'pg>, SiftError> {
    memory.switch(|| {
        let mut ap = crate::plan::host::operations::ApStarPlan::default();
        pack!(ap, p = [a0.as_ptr()], u[1] = [139, (a2.as_ptr()) as usize as u64], i = [(-1_i64)]);
        let result: *mut PgNode = op_d(0, ap)?.plan.cast();
        Ok(unsafe { PgRef::from_raw(result) })
    })
}
pub fn bms_free(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let _ = pg::bms_free(a0.as_ptr())?;
    Ok(0)
}
pub(crate) fn subplan_paramids(node: NodeOpt<'_>) -> sift_pg_base::pg::ast::PgListIntIter {
    unsafe { sift_pg_base::pg::ast::list_iter_int(field_pointer(node.as_ptr(), FD_SUBPLAN_PARAMIDS).cast()) }
}
pub fn volatile(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    if pg::ast_volatile(node.as_ptr())? != 0 {
        return Ok(1);
    }
    pg::ast_returns_set(node.as_ptr())
}
pub fn memory_settings() -> Result<(u64, u64, u64, u64), SiftError> {
    let g0 = snapshot::planner_settings();
    let g7 = snapshot::store_settings();
    let hm = pg::hash_limit()?;
    Ok((hm, g7.slot_sizes & 0xFFFF, (g7.slot_sizes >> 16) & 0xFFFF, g0.work_mem as u64))
}
pub fn serial_function_info(a0: u64, a2: u64) -> Result<(u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, u[1] = [a0], p = [u2p(a2)]);
    let r = op_d(2, ap)?;
    Ok((r.action, (r.plan) as usize as u64))
}
pub fn aggregate_checks(a1: u64) -> Result<(u64, u64, u64), SiftError> {
    let da = fd_get(u2p(a1), FD_AGGREF_AGGDIRECTARGS);
    let dd = fd_ptr(u2p(a1), FD_AGGREF_AGGDISTINCT);
    let lvl = fd_get(u2p(a1), FD_AGGREF_AGGLEVELSUP);
    let spl = fd_get(u2p(a1), FD_AGGREF_AGGSPLIT);
    let ffs = unsafe { sift_agg_float_factor_sum(PgRef::from_raw(node_ptr(a1).cast())) }.map(u64::from)? != 0;
    let osa = u64::from(unsafe { pg_try_call(|| sift_agg_osa_eligible(node_ptr(a1).cast())) }?);
    Ok((u64::from(lvl != 0 || spl != 0 || ffs) | (osa << 1), da, list_length(dd.cast())))
}
pub fn strip_placeholders(a0: u64, a1: u64, a2: u64) -> Result<u64, SiftError> {
    let value: Result<*mut PgNode, SiftError> = {
        let jv = node_ptr(cols_api::plan_json_vars_or_test_rs(
            unsafe { crate::pg::borrow_node(node_ptr(a0)) },
            a2,
            true,
            false,
        )?);
        let st = placeholder_strip_strict(unsafe { crate::pg::borrow_node(jv) })?;
        fd_set_ptr(u2p(a1), FD_TARGETENTRY_EXPR, st.as_ptr());
        Ok(st.as_ptr())
    };
    Ok(value? as usize as u64)
}
crate::plan::host::pg::pg_direct!(pub record_function_dependency(a0: u64, a1: u64) -> () => {let root = fd_ptr(u2p(a0), FD_AGGPLAN_ROOT);
    record_plan_function_dependency(root.cast(), a1 as u32)});
pub fn deparse_planning(a0: u64, a1: u64, a2: u64) -> Result<u64, SiftError> {
    let value: Result<*mut PgNode, SiftError> = {
        let dep = {
            use PgRef;
            let root = unsafe { PgRef::from_raw(node_ptr(a0).cast()) }
                .ok_or_else(|| SiftError::invariant("missing planner root"))?;
            let expr = unsafe { PgRef::from_raw(node_ptr(a1).cast()) }
                .ok_or_else(|| SiftError::invariant("missing expression"))?;
            crate::plan::node::ca::deparse(true, root, expr)?
        };
        let s1 = dep.and_then(|name| name.to_str().ok()).unwrap_or("");
        let s2 = if a2 == 0 { "" } else { unsafe { sift_pg_base::guard::cstr_or_empty(u2p(a2).cast()) } };
        let mut msg = format!("{s1}: {s2}");
        msg.push('\0');
        let p = copy_string(msg.as_ptr().cast())?;
        Ok(p)
    };
    Ok(value? as usize as u64)
}
pub fn ast_volatile(a0: u64) -> Result<u64, SiftError> {
    let v = pg::ast_volatile(u2p(a0))?;
    if v != 0 {
        return Ok(1);
    }
    Ok(pg::ast_returns_set(u2p(a0))?)
}
pub fn make_variable(a1: u64, a2: u64, i0: i64, i1: i64) -> Result<u64, SiftError> {
    let value: Result<*mut PgNode, SiftError> = Ok(pg::make_var(1, i0, a1, i1, a2, 0)?);
    Ok(value? as usize as u64)
}
pub fn ast_type_layout(a0: u64) -> Result<u64, SiftError> {
    let ap = pg::type_layout(a0 as u32)?;
    Ok(((ap.len as u16) as u64) | ((ap.byval & 1) << 16))
}
pub fn aggregate_final_info(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: NodeOpt<'_>) -> Result<u64, SiftError> {
    pg::resolve_column(a0.as_ptr(), a1.as_ptr(), true, a2.as_ptr()).map(u64::from)
}
pub fn mutate_tree<'pg>(
    memory: McxtRef<'pg>,
    node: NodeOpt<'_>,
    entry: u32,
    arg: NodeOpt<'_>,
) -> Result<NodeOpt<'pg>, SiftError> {
    memory.switch(|| {
        let mut args = crate::plan::host::operations::ApStarPlan::default();
        pack!(args, p = [node.as_ptr()], u[1] = [u64::from(entry), (arg.as_ptr()) as usize as u64], i = [0]);
        let result: *mut PgNode = op_d(0, args)?.plan.cast();
        Ok(unsafe { PgRef::from_raw(result) })
    })
}
pub fn special_varnos() -> Result<(u64, u64), SiftError> {
    let layout = sift_pg_sys::pg_layout();
    let iv_ov = u64::from(layout.inner_var as u32) | (u64::from(layout.outer_var as u32) << 32);
    let idxv = u64::from(layout.index_var as u32);
    Ok((iv_ov, idxv))
}
pub fn make_constant(
    a0: u64,
    a1: u64,
    a2: u64,
    byval: bool,
    a4: u64,
    a5: u64,
    i0: i64,
    i1: i64,
) -> Result<u64, SiftError> {
    let value: Result<*mut PgNode, SiftError> = {
        if a2 != 0 {
            pg::null_const(a0, i0, a4)
        } else {
            let val = if a5 != 0 {
                let ca = pg::numeric(a1 as i64)?;
                ca
            } else {
                a1
            };
            Ok(pg::make_const(a0, i0, a4, i1, val, 0, u64::from(byval))?)
        }
    };
    Ok(value? as usize as u64)
}
pub fn make_operator(
    a0: u64,
    a1: u64,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: u64,
    a5: NodeOpt<'_>,
    i0: i64,
    i1: i64,
) -> Result<u64, SiftError> {
    let value: Result<*mut PgNode, SiftError> = {
        let opno = if a0 != 0 {
            a0
        } else {
            let oa = pg::lookup_operator(i0 as u64, i1 as u64, 0, a5.as_ptr())?;
            oa
        };
        pg::make_op(opno, a1, 0, a2.as_ptr(), a3.as_ptr(), 0, a4, 1)
    };
    Ok(value? as usize as u64)
}
pub fn interval_constant(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    if a0.is_none() || node_tags(a0.as_ptr(), false).1 != 7 {
        return Ok(0);
    }
    let nl = fd_get(a0.as_ptr(), FD_CONST_CONSTISNULL);
    let ty = fd_get(a0.as_ptr(), FD_CONST_CONSTTYPE);
    if nl != 0 || ty != 1186 {
        return Ok(0);
    }
    let interval = inspect::interval(crate::plan::fields::required(a0)?);
    Ok(u64::from(interval.month == 0 && interval.day == 0 && interval.time == 0))
}
pub fn subplan_param_count(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let pids = field_pointer(a0.as_ptr(), FD_SUBPLAN_PARAMIDS);
    Ok(list_length(pids.cast()))
}
pub fn subplan_param(a0: NodeOpt<'_>, i1: i64) -> Result<u64, SiftError> {
    let pids = field_pointer(a0.as_ptr(), FD_SUBPLAN_PARAMIDS);
    Ok(if i1 < 0 {
        list_length(pids.cast())
    } else {
        crate::plan::host::client::list_int(planner_ints(&(pids as *mut PgNode)), i1)
    })
}
pub fn init_expression_state(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    if a0.is_none() {
        return Ok(0);
    }
    let es = field_pointer(a0.as_ptr(), FD_PLANSTATE_STATE);
    let ps = if es.is_null() { ptr::null_mut() } else { field_pointer(es, FD_ESTATE_ES_PLANNEDSTMT) };
    if ps.is_null() {
        return Ok(0);
    }
    let slt = fd_get(a1.as_ptr(), FD_SUBPLAN_SUBLINKTYPE);
    let uht = fd_get(a1.as_ptr(), FD_SUBPLAN_USEHASHTABLE);
    let te = fd_get(a1.as_ptr(), FD_SUBPLAN_TESTEXPR);
    let pp = fd_get(a1.as_ptr(), FD_SUBPLAN_PARPARAM);
    let args = fd_get(a1.as_ptr(), FD_SUBPLAN_ARGS);
    let sp = fd_get(a1.as_ptr(), FD_SUBPLAN_SETPARAM);
    let pid = fd_get(a1.as_ptr(), FD_SUBPLAN_PLAN_ID);
    let sps = field_pointer(ps, FD_PLANNEDSTMT_SUBPLANS);
    let pid_i = pid as i64;
    if slt != 2
        || uht == 0
        || te == 0
        || pp != 0
        || args != 0
        || sp != 0
        || pid_i < 1
        || pid_i > list_length(sps.cast()) as i64
    {
        return Ok(0);
    }
    let pl = list_node(sps.cast(), pid_i - 1);
    Ok(u64::from(field_pointer(pl, FD_PLAN_EXTPARAM).is_null()))
}
pub fn constant_text(a0: NodeOpt<'_>, a1: u64) -> Result<u64, SiftError> {
    let cv = read::const_value(planner_node(&a0.as_ptr()));
    if a1 == 0 {
        Ok(cv)
    } else {
        let ap = pg::packed_bytes(cv)?;
        Ok((ap.packed) as usize as u64)
    }
}
pub fn make_case_when(a0: u64, a1: u64) -> Result<u64, SiftError> {
    Ok((new_node(12, [(FD_CASEWHEN_EXPR, a0), (FD_CASEWHEN_RESULT, a1), (FD_CASEWHEN_LOCATION, (-1i64) as u64)])
        .map(|n| n.as_ptr())
        .map(|node| node)?) as usize as u64)
}
pub fn make_coalesce<'pg>(memory: McxtRef<'pg>, a0: u64, a1: u64, a2: u64) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let result: *mut PgNode = new_node(
            13,
            [
                (FD_COALESCEEXPR_COALESCETYPE, a0),
                (FD_COALESCEEXPR_COALESCECOLLID, a2),
                (FD_COALESCEEXPR_ARGS, a1),
                (FD_COALESCEEXPR_LOCATION, (-1i64) as u64),
            ],
        )
        .map(|n| n.as_ptr())
        .map(|node| node)?;
        unsafe { sift_pg_base::pg::planner::live(result) }
    })
}
pub fn int_list<'pg>(memory: McxtRef<'pg>, a0: u64) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let result: *mut PgNode = pg::int_list(a0 as i32 as i64)?;
        unsafe { sift_pg_base::pg::planner::live(result) }
    })
}
pub fn kind_distinct(a0: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::sift_agg_kind_distinct(a0)))
}
pub fn member(a0: u64, i1: i64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::client::bitmap(u2p(a0).cast()).member((i1) as i32)))
}
pub fn planner_settings() -> Result<u64, SiftError> {
    Ok(snapshot::planner_settings().work_mem as u64)
}
pub fn plan_read_column(a0: u64, a1: u64, a2: u64) -> Result<u64, SiftError> {
    // SAFETY: `a0`/`a1` are 0 or live PG nodes, and `a2` is a live writable `CSiftAggCol`.
    unsafe {
        sift_agg_plan_read_column(
            PgRef::from_raw(node_ptr(a0)),
            PgRef::from_raw(node_ptr(a1)),
            true,
            &mut *node_ptr(a2).cast(),
        )
    }
    .map(u64::from)
}
pub fn generated_variables(a0: u64) -> Result<u64, SiftError> {
    Ok(fd_get(u2p(a0), FD_AGGPLAN_GEN_VARS))
}
pub fn make_target<'pg>(memory: McxtRef<'pg>, a0: NodeOpt<'_>, fl: i64) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let result: *mut PgNode = pg::target_entry(a0.as_ptr(), fl, ptr::null_mut(), 0, 0)?;
        unsafe { sift_pg_base::pg::planner::live(result) }
    })
}
pub fn list_int(a0: NodeOpt<'_>, i0: i64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::client::list_int(planner_ints(&(a0.as_ptr() as *mut PgNode)), i0))
}
pub fn parallel_safe(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    pg::parallel_safe(a0.as_ptr(), a1.as_ptr())
}
pub fn aggresolver_elem_relid(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(fd_get(a0.as_ptr(), FD_SIFTAGGRESOLVER_ELEM_RELID))
}
pub fn list2<'pg>(memory: McxtRef<'pg>, a0: u64, a1: NodeOpt<'_>) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let result: *mut PgNode = pg::list2(u2p(a0), a1.as_ptr())?;
        unsafe { sift_pg_base::pg::planner::live(result) }
    })
}
pub(crate) use pg::{
    append, ast_make_not as make_not, ast_negate as negate, ast_var_clause as var_clause, bms_add_member, concat,
    copy_list, parallel_safe as is_parallel_safe,
};
pub fn const_value(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(read::const_value(planner_node(&a0.as_ptr())))
}
pub fn bytes_put(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64) -> Result<(), SiftError> {
    crate::plan::host::inlines::sift_bytes_put(a0, a1, a2 as u32)?;
    Ok(())
}
pub fn col_same(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::sift_agg_col_same(a0, a1)))
}
pub fn next(a0: NodeOpt<'_>, i1: i64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::client::bitmap(a0.as_ptr().cast()).next((i1) as i32) as u64)
}
pub fn plan_init_is_simple(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    crate::ile::safety::initplan_ok_impl(required_node(&a0.as_ptr())?, planner_node(&a1.as_ptr())).map(u64::from)
}
pub fn membership(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(crate::plan::host::client::bitmap(a0.as_ptr().cast()).membership())
}
pub fn count(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(crate::plan::host::client::bitmap(a0.as_ptr().cast()).count())
}
pub fn plain_var(node: NodeOpt<'_>) -> NodeOpt<'_> {
    opt_abi(crate::pg::tagged(node).and_then(ast_helpers::plain_var))
}
pub fn overlaps(a0: NodeOpt<'_>, a1: u64) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::host::client::bitmap(a0.as_ptr().cast())
            .overlaps(crate::plan::host::client::bitmap(u2p(a1).cast())),
    ))
}
pub fn set_target_expression(a0: u64, a1: u64) -> Result<(), SiftError> {
    fd_set_ptr(u2p(a0), FD_TARGETENTRY_EXPR, node_ptr(a1));
    Ok(())
}
pub fn set_generated_variables(a0: u64, a1: u64) -> Result<(), SiftError> {
    fd_set(u2p(a0), FD_AGGPLAN_GEN_VARS, a1);
    Ok(())
}
pub fn numeric_out<'pg>(memory: McxtRef<'pg>, a0: NodeOpt<'_>) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let result: *mut PgNode = pg::numeric_out(read::const_value(planner_node(&a0.as_ptr())))?;
        unsafe { sift_pg_base::pg::planner::live(result) }
    })
}
pub fn relabel_argument(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(fd_get(a0.as_ptr(), FD_RELABELTYPE_ARG))
}
pub fn relabel_type(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(fd_get(a0.as_ptr(), FD_RELABELTYPE_RESULTTYPE))
}
pub fn subplan_init_is_simple(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    crate::ile::safety::subplan_ok_impl(required_node(&a0.as_ptr())?, planner_node(&a1.as_ptr())).map(u64::from)
}
