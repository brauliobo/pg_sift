use super::{init_node, op_d, u2p};
pub(crate) fn node_u64<'a, T>(raw: u64) -> Option<PgRef<'a, T>> {
    unsafe { PgRef::from_raw(u2p(raw).cast()) }
}
use crate::hooks::sift_agg_osa_eligible;
use crate::pg::{NodeOpt, node_ptr, opt_abi, planner_ints, planner_node, required_node};
use crate::plan::bridge::ast_helpers;
use crate::plan::cte::cols_api;
use crate::plan::cte::exports::sift_agg_plan_read_column;
use crate::plan::fields::{child, field, required, set_fields};
use crate::plan::host::client::{list_length, node_tags, read};
use crate::plan::host::inlines::{copy_string, pack};
use crate::plan::host::{inspect, pg, snapshot};
use crate::plan::pb::exports::sift_agg_float_factor_sum;
use crate::plan::tail::rows_out::placeholder_strip_strict;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg as pg_type;
unsafe extern "C" {
    fn record_plan_function_dependency(root: *mut sift_abi::HostPlannerInfo, funcid: u32);
}
pub(super) fn new_case_when<'pg>(
    expr: NodeOpt<'_>,
    result: NodeOpt<'_>,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    init_node::<pg_type::CaseWhen>(12, |w| {
        w.expr = expr.as_ptr().cast();
        w.result = result.as_ptr().cast();
        w.location = -1;
    })
}
pub(super) fn new_boolean_test<'pg>(
    arg: NodeOpt<'_>,
    kind: u64,
    location: i64,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    init_node::<pg_type::BooleanTest>(10, |n| {
        n.arg = arg.as_ptr().cast();
        n.booltesttype = pg_type::BoolTestType(kind as _);
        n.location = location as _;
    })
}
pub fn make_boolean_test(a0: u64, a1: u64) -> Result<u64, SiftError> {
    init_node::<pg_type::NullTest>(9, |n| {
        n.arg = u2p(a0).cast();
        n.nulltesttype = pg_type::NullTestType(a1 as _);
        n.location = -1;
    })
    .map(|n| n.as_ptr() as u64)
}
pub fn make_null_test(a0: u64, a1: u64, fl: i64) -> Result<u64, SiftError> {
    new_boolean_test(node_u64(a0), a1, fl).map(|n| n.as_ptr() as u64)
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
        init_node::<pg_type::CaseExpr>(11, |c| {
            c.casetype = a0 as _;
            c.casecollid = a1 as _;
            c.args = u2p(a2).cast();
            c.defresult = u2p(a3).cast();
            c.arg = u2p(a4).cast();
            c.location = -1;
        })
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
    Ok(unsafe {
        let route = &*a0.as_ptr().cast::<sift_pg_agg_exec::shared::plan::scope_route_cache::CSiftAggScopeRoute>();
        (PgRef::from_raw(route.next.cast()), PgRef::from_raw(route.keys.cast()))
    })
}
pub fn copy<'pg>(memory: McxtRef<'pg>, a0: NodeOpt<'_>, i0: i64) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let v = pg::ast_copy(a0.as_ptr())?;
        let ap = pg::type_base(read::var_type(v) as u32)?;
        set_fields!(
            v,
            Var,
            varno = 1,
            varnosyn = 1,
            varattno = (i0) as _,
            varattnosyn = (i0) as _,
            vartype = (ap) as _
        );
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
        set_fields!(cp, TargetEntry, expr = a1.as_ptr().cast());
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
    let arg = child!(a0, BooleanTest, arg).as_ptr() as u64;
    let bt = field!(a0, BooleanTest, booltesttype.0) as u64;
    Ok((bt, arg))
}
pub fn ast_append_int(a0: u64, a1: u64) -> Result<u64, SiftError> {
    let value: Result<*mut PgNode, SiftError> = Ok(pg::append_int(u2p(a0), a1 as i32 as i64)?);
    Ok((value?) as usize as u64)
}
#[derive(Copy, Clone, Debug)]
pub struct ArrayInfo<'pg> {
    pub values: NodeOpt<'pg>,
    pub nulls: NodeOpt<'pg>,
    pub count: usize,
    pub elem_type: u32,
    pub array: NodeOpt<'pg>,
}
impl<'pg> ArrayInfo<'pg> {
    pub fn values(&self) -> &'pg [usize] {
        unsafe { sift_pg_base::guard::opt_slice(self.values.as_ptr().cast(), self.count) }
    }
    pub fn nulls(&self) -> &'pg [bool] {
        unsafe { sift_pg_base::guard::opt_slice(self.nulls.as_ptr().cast(), self.count) }
    }
}
pub fn array_info<'pg>(a0: u64) -> Result<ArrayInfo<'pg>, SiftError> {
    let ap = pg::array_info(a0)?;
    let (arr, et) = (ap.array, ap.element);
    let da = sift_pg_base::pg::planner::deconstruct(unsafe { sift_pg_base::pg::planner::live(arr)? })?;
    let (values, nulls, array) =
        unsafe { (PgRef::from_raw(da.values.cast()), PgRef::from_raw(da.nulls.cast()), PgRef::from_raw(arr)) };
    Ok(ArrayInfo { values, nulls, count: da.count as u32 as usize, elem_type: et as u32, array })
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
fn mutate_op<'pg>(
    memory: McxtRef<'pg>,
    node: NodeOpt<'_>,
    entry: u64,
    arg: NodeOpt<'_>,
    flag: i64,
) -> Result<NodeOpt<'pg>, SiftError> {
    memory.switch(|| {
        let mut args = crate::plan::host::operations::ApStarPlan::default();
        pack!(args, p = [node.as_ptr()], u[1] = [entry, (arg.as_ptr()) as usize as u64], i = [flag]);
        Ok(unsafe { PgRef::from_raw(op_d(0, args)?.plan.cast()) })
    })
}
pub fn mutate_vars_state<'pg>(
    memory: McxtRef<'pg>,
    a0: NodeOpt<'_>,
    a2: NodeOpt<'_>,
) -> Result<NodeOpt<'pg>, SiftError> {
    mutate_op(memory, a0, 139, a2, -1)
}
pub fn bms_free(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let _ = pg::bms_free(a0.as_ptr())?;
    Ok(0)
}
pub(crate) fn subplan_paramids(node: NodeOpt<'_>) -> sift_pg_base::pg::ast::PgListIntIter {
    unsafe { sift_pg_base::pg::ast::list_iter_int(child!(node, SubPlan, param_ids).as_ptr().cast()) }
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
    let agg = required::<pg_type::Aggref>(node_u64(a1))?;
    let ffs = unsafe { sift_agg_float_factor_sum(opt_abi(Some(agg))) }?;
    let osa = unsafe { pg_try_call(|| sift_agg_osa_eligible(agg.as_ptr().cast())) }?;
    let unsupported = agg.agglevelsup() != 0 || agg.aggsplit().0 != 0 || ffs;
    Ok((
        u64::from(unsupported) | (u64::from(osa) << 1),
        agg.aggdirectargs().as_ptr() as u64,
        agg.aggdistinct().len() as u64,
    ))
}
pub fn strip_placeholders(a0: u64, a1: u64, a2: u64) -> Result<u64, SiftError> {
    let value: Result<*mut PgNode, SiftError> = {
        let jv = cols_api::plan_json_vars_or_test_rs(node_u64(a0), a2, true, false)?;
        let st = placeholder_strip_strict(node_u64(jv))?;
        set_fields!(u2p(a1), TargetEntry, expr = st.as_ptr().cast());
        Ok(st.as_ptr())
    };
    Ok(value? as usize as u64)
}
crate::plan::host::pg::pg_direct!(pub record_function_dependency(a0: u64, a1: u64) -> () => {let root = (*u2p(a0).cast::<crate::plan::abi::rewrite::CAggPlan>()).root;
    record_plan_function_dependency(root.cast(), a1 as u32)});
pub fn deparse_planning(a0: u64, a1: u64, a2: u64) -> Result<u64, SiftError> {
    let value: Result<*mut PgNode, SiftError> = {
        let dep = {
            let root = node_u64(a0).ok_or_else(|| SiftError::invariant("missing planner root"))?;
            let expr = node_u64(a1).ok_or_else(|| SiftError::invariant("missing expression"))?;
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
    volatile(node_u64(a0))
}
pub fn make_variable(a1: u64, a2: u64, i0: i64, i1: i64) -> Result<u64, SiftError> {
    make_var(1, a1, a2, i0, i1)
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
    mutate_op(memory, node, u64::from(entry), arg, 0)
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
    let nl = u64::from(field!(a0, Const, constisnull));
    let ty = field!(a0, Const, consttype) as u64;
    if nl != 0 || ty != 1186 {
        return Ok(0);
    }
    let interval = inspect::interval(crate::plan::fields::required(a0)?);
    Ok(u64::from(interval.month == 0 && interval.day == 0 && interval.time == 0))
}
pub fn subplan_param_count(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let pids = child!(a0, SubPlan, param_ids).as_ptr();
    Ok(list_length(pids.cast()))
}
pub fn subplan_param(a0: NodeOpt<'_>, i1: i64) -> Result<u64, SiftError> {
    let pids = child!(a0, SubPlan, param_ids).as_ptr();
    Ok(if i1 < 0 {
        list_length(pids.cast())
    } else {
        crate::plan::host::client::list_int(planner_ints(&(pids as *mut PgNode)), i1)
    })
}
pub fn init_expression_state(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    let planned = child!(child!(a0, PlanState, state), EState, es_plannedstmt);
    let Some(stmt) = crate::plan::fields::typed::<pg_type::PlannedStmt>(planned) else { return Ok(0) };
    let Some(sub) = crate::plan::fields::typed::<pg_type::SubPlan>(a1) else { return Ok(0) };
    if sub.sub_link_type().0 != 2
        || !sub.use_hash_table()
        || sub.testexpr().is_none()
        || !sub.par_param().is_empty()
        || !sub.args().is_empty()
        || !sub.set_param().is_empty()
        || sub.plan_id() < 1
    {
        return Ok(0);
    }
    let plan = stmt.subplans().get((sub.plan_id() - 1) as usize).and_then(PgRef::cast::<pg_type::Plan>);
    Ok(u64::from(plan.is_some_and(|p| p.ext_param().is_empty())))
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
    new_case_when(node_u64(a0), node_u64(a1)).map(|n| n.as_ptr() as u64)
}
pub fn make_coalesce<'pg>(memory: McxtRef<'pg>, a0: u64, a1: u64, a2: u64) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        init_node::<pg_type::CoalesceExpr>(13, |c| {
            c.coalescetype = a0 as _;
            c.coalescecollid = a2 as _;
            c.args = u2p(a1).cast();
            c.location = -1;
        })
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
fn agg_plan<'a>(raw: u64) -> &'a mut crate::plan::abi::rewrite::CAggPlan {
    unsafe { &mut *u2p(raw).cast() }
}
pub fn generated_variables(a0: u64) -> Result<u64, SiftError> {
    Ok(agg_plan(a0).gen_vars as u64)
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
    Ok(unsafe { (*a0.as_ptr().cast::<crate::plan::abi::rewrite::CSiftAggResolver>()).elem_relid as u64 })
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
    set_fields!(u2p(a0), TargetEntry, expr = node_ptr(a1).cast());
    Ok(())
}
pub fn set_generated_variables(a0: u64, a1: u64) -> Result<(), SiftError> {
    agg_plan(a0).gen_vars = u2p(a1).cast();
    Ok(())
}
pub fn numeric_out<'pg>(memory: McxtRef<'pg>, a0: NodeOpt<'_>) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let result: *mut PgNode = pg::numeric_out(read::const_value(planner_node(&a0.as_ptr())))?;
        unsafe { sift_pg_base::pg::planner::live(result) }
    })
}
pub fn relabel_argument(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(child!(a0, RelabelType, arg).as_ptr() as u64)
}
pub fn relabel_type(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(field!(a0, RelabelType, resulttype) as u64)
}
pub fn subplan_init_is_simple(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    crate::ile::safety::subplan_ok_impl(required_node(&a0.as_ptr())?, planner_node(&a1.as_ptr())).map(u64::from)
}
