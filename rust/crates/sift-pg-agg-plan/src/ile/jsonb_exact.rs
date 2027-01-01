use super::native;
use super::safety::{
    aggref_raises_impl, node_may_raise_impl, node_raises_itself_impl, planned_expression_raises,
    query_expr_may_raise_impl, query_qual_may_raise_impl,
};
use crate::abi::consts::{
    ACCESS_SHARE_LOCK, NO_LOCK, RELKIND_PARTITIONED_TABLE, RTE_SUBQUERY, SAGG_E_RECORDSET, TEXTARRAYOID,
};
use crate::guard::opt_slice;
use crate::hooks::{pg_children_iter, pg_fields};
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_COERCE_VIA_IO, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_QUERY, TAG_RANGETBLREF, TAG_SUBLINK,
    TAG_SUBPLAN, TAG_VAR, list_append, node_tag, nodes_equal, u64_ptr,
};
use crate::ile_pg_entry;
use crate::pg::planner_node;
use crate::plan::bridge::ast::{PgAstBridge, impl_pg_ast_host_forward};
use crate::plan::host::client;
use crate::plan::host::pg::bms_free;
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::{mem, ptr};
use sift_abi::PgNode;
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_JSONB, SIFT_COLT_TEXT,
};
use sift_abi::pg::{FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_agg_vexpr::ast::PgPtr;
use sift_agg_vexpr::jsonb_exact::{
    ConstSnap, ExactWalkAction, JsonbExactHost, check_cte_body_query, check_exact_expr_node, srf_group_path_matches,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggXElem};
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_core::sys::crt::host_cb as native_ast;
const JSONB_EXACT_TAG_BOOLEANTEST: i32 = 8;
const TAG_SET_COMBINE_STMT: i32 = 41;
const SET_COMBINE_UNION: u64 = 1;
use super::jsonb::*;
use crate::pg::{NodeOpt, tagged};
use crate::plan::abi::rewrite::CAggPlan;

use sift_abi::HostRel;
use sift_abi::handles::{SiftColSchema, SiftStoreOps};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::Node;
#[derive(Debug)]
struct ExactQuery<'pg> {
    target_relid: u32,
    ir: PgRef<'pg, HostRel>,
    ops: PgRef<'pg, SiftStoreOps>,
    cs: PgRef<'pg, SiftColSchema>,
    stack: PgListRef<'pg, Node>,
    allow_float_arith: bool,
    bad: bool,
}
/* ---- 2. jsonb_exact & jsonb_exact_safe ---- */
fn has_non_zero_cost(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    if n.is_none() {
        return Ok(false);
    }
    if matches!(node_tag(tagged(n)), TAG_SUBLINK | TAG_SUBPLAN | TAG_FUNCEXPR | TAG_COERCE_VIA_IO | TAG_OPEXPR) {
        return Ok(true);
    }
    if crate::plan::host::rewrite::throwing::is_const_list(crate::pg::planner_node(&n.as_ptr().cast())) {
        return Ok(false);
    }
    for ch in crate::plan::cte::tree::walk_children(n, false, 0)? {
        if has_non_zero_cost(ch)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn indpred_checked_before(
    ir: PgRef<'_, HostRel>,
    fact_varno: u32,
    q: NodeOpt<'_>,
    quals: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    if (native::relation_raw(15, ir.as_ptr(), 0)?[0] & 64) != 0 {
        return Ok(true);
    }
    let preds = native::relation_ptr(3, ir.as_ptr(), 0)?;
    let qlist = u64_ptr::<PgNode>(native_ast::implicit(quals.as_ptr().cast())?);
    for c in crate::plan::host::client::list_ptrs(qlist.cast()) {
        if query_expr_may_raise_impl(crate::pg::required_node(&q.as_ptr())?, crate::pg::planner_node(&c))?
            && !has_non_zero_cost(unsafe { PgRef::from_raw(c) })?
        {
            return Ok(false);
        }
    }
    if quals.is_none() {
        return Ok(false);
    }
    for item in crate::plan::host::client::list_ptrs(preds.cast()) {
        let pred = crate::plan::host::pg::ast_copy(item)?;
        leaf::change_vars(pred, 1, u64::from(fact_varno))?;
        let mut matched = false;
        for c in crate::plan::host::client::list_ptrs(qlist.cast()) {
            if matches!(node_tag(crate::pg::planner_node(&c)), TAG_NULLTEST | JSONB_EXACT_TAG_BOOLEANTEST | TAG_VAR)
                && native_ast::volatile(c.cast())? == 0
                && !query_expr_may_raise_impl(crate::pg::required_node(&q.as_ptr())?, crate::pg::planner_node(&c))?
                && nodes_equal(crate::pg::planner_node(&c), crate::pg::planner_node(&pred))?
            {
                matched = true;
                break;
            }
        }
        if !matched {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn exact_schema_covers_path_impl(
    ir: PgRef<'_, HostRel>,
    ops: PgRef<'_, SiftStoreOps>,
    cs: PgRef<'_, SiftColSchema>,
    heap_att: i16,
    path: PgListRef<'_, Node>,
    is_srf: bool,
) -> Result<bool, SiftError> {
    let im = native::relation_raw(15, ir.as_ptr(), 0)?;
    let natts = im[2] as usize;
    let iks = unsafe { opt_slice(u64_ptr::<i16>(im[4]), natts) };
    let mut ind_att = -1i32;
    for (i, &k) in iks.iter().enumerate() {
        if k == heap_att {
            ind_att = (i + 1) as i32;
            break;
        }
    }
    if ind_att <= 0 {
        return Ok(false);
    }
    if !is_srf {
        return native::json_bool(
            3,
            ops.as_ptr(),
            3,
            native::close_raw(4, ir.as_ptr(), 0)?[0],
            ind_att as u64,
            path.as_ptr(),
            0,
        );
    }
    if path.len() > 1 {
        return Ok(false);
    }
    let want = if path.is_empty() {
        None
    } else {
        unsafe { crate::guard::opt_cstr(native::string_value_ptr(path.get(0).as_ptr().cast())?.cast()) }
    };
    let ncols = native::json_raw(8, cs.as_ptr(), 0, 0, 0, 0, 0)?[0] as i32;
    for l in 0..ncols {
        let dw = native::json_raw(8, cs.as_ptr(), l as u64, 0, 0, 0, 0)?;
        if (dw[1] as i64 as i32) == ind_att && (dw[2] & 0xff) as u8 == SIFT_COLK_GROUP {
            if let Some(cp) = unsafe { crate::guard::opt_cstr(u64_ptr(dw[3])) } {
                if srf_group_path_matches(cp, want) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}
fn index_exact_and_bounded(
    ir: PgRef<'_, HostRel>,
    ix: u32,
    fact_varno: u32,
    arm_q: NodeOpt<'_>,
    arm_quals: NodeOpt<'_>,
    relid: u32,
    top: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let ops = crate::hooks::store_ops_for_oid(ix, false)?.cast_mut().cast::<PgNode>();
    if (native::relation_raw(15, ir.as_ptr(), 0)?[0] & 4) == 0
        || ops.is_null()
        || !indpred_checked_before(ir, fact_varno, arm_q, arm_quals)?
    {
        return Ok(false);
    }
    let sw = native::json_raw(3, ops, 4, u64::from(ix), 0, 0, 0)?;
    if sw[0] == 0 {
        return Ok(false);
    }
    let cs = crate::pg::node_ptr(sw[1]);
    let ncols = native::json_raw(8, cs, 0, 0, 0, 0, 0)?[0] as i32;
    let mut exact: *mut PgNode = ptr::null_mut();
    let mut f8: *mut PgNode = ptr::null_mut();
    let mut groups: Vec<i32> = Vec::new();
    for l in 0..ncols {
        let dw = native::json_raw(8, cs, l as u64, 0, 0, 0, 0)?;
        let kind = (dw[2] & 0xff) as u8;
        let ty = ((dw[2] >> 8) & 0xff) as u8;
        let has_par = ((dw[2] >> 16) & 1) != 0;
        let has_dot = unsafe { crate::guard::opt_cstr(u64_ptr(dw[3])) }.is_some_and(|s| s.contains('.'));
        if kind == SIFT_COLK_GROUP {
            groups.push(l);
        } else if kind == SIFT_COLK_SCALAR && (has_par || has_dot) {
            if ty == SIFT_COLT_FLOAT8 || ty == SIFT_COLT_FLOAT4 {
                exact = native::change_ptr(exact, 2, l as u64, 0)?;
                f8 = native::change_ptr(f8, 2, l as u64, 0)?;
            } else if ty != SIFT_COLT_TEXT && ty != SIFT_COLT_JSONB {
                exact = native::change_ptr(exact, 2, l as u64, 0)?;
            }
        }
    }
    let mut ok = (exact.is_null() || native::json_bool(3, ops, 0, ir.as_ptr(), 0, exact, 0)?)
        && (f8.is_null() || native::json_bool(3, ops, 1, ir.as_ptr(), 0, f8, (2.0f64.powi(400)).to_bits())?);
    for g in groups {
        if !ok {
            break;
        }
        let mut ch: *mut PgNode = ptr::null_mut();
        for l in 0..ncols {
            let dw = native::json_raw(8, cs, l as u64, 0, 0, 0, 0)?;
            let par = (dw[2] as i64) >> 24;
            let kind = (dw[2] & 0xff) as u8;
            let ty = ((dw[2] >> 8) & 0xff) as u8;
            if par == i64::from(g) && kind == SIFT_COLK_SCALAR && ty != SIFT_COLT_TEXT && ty != SIFT_COLT_JSONB {
                ch = native::change_ptr(ch, 2, l as u64, 0)?;
            }
        }
        ok = native::json_bool(3, ops, 2, ir.as_ptr(), 0, g as u64, ch)?;
        bms_free(ch)?;
    }
    bms_free(exact)?;
    bms_free(f8)?;
    if !ok {
        return Ok(false);
    }
    let (Some(ops), Some(cs)) = (unsafe { PgRef::from_raw(ops.cast()) }, unsafe { PgRef::from_raw(cs.cast()) }) else {
        return Ok(false);
    };
    let mut cx =
        ExactQuery { target_relid: relid, ir, ops, cs, stack: PgListRef::NIL, allow_float_arith: false, bad: false };
    if let Some(q) = arm_q
        && arm_quals.is_some()
    {
        cx.stack = list_append(PgListRef::NIL, tagged(Some(q)))?;
        exact_expr_walk(arm_quals, &mut cx)?;
        crate::plan::host::pg::free_list(core::mem::take(&mut cx.stack).as_ptr().cast())?;
    }
    if !cx.bad && top.is_some() {
        cx.allow_float_arith = true;
        exact_expr_walk(top, &mut cx)?;
    }
    Ok(!cx.bad)
}
pub fn rel_exact_bounded_impl(
    relid: u32,
    fact_varno: u32,
    arm_q: NodeOpt<'_>,
    arm_quals: NodeOpt<'_>,
    top: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let col_am = native::catalog_raw()?[1] as u32;
    if relid == 0 || col_am == 0 || native::relation_bool(8, u64::from(relid), 0)? {
        return Ok(false);
    }
    let heap = native::close_ptr(0, u64::from(relid), ACCESS_SHARE_LOCK as u64)?;
    let rm = native::relation_raw(14, heap, 0)?;
    let mut ok = false;
    if rm[1] != RELKIND_PARTITIONED_TABLE && rm[2] == 0 {
        let ixs = native::relation_ptr(2, heap, 0)?;
        for i_item in crate::pg::planner_oids(&(ixs as *mut sift_abi::PgNode)).iter() {
            let ix = u64::from(i_item) as u32;
            if leaf::access_method(u64::from(ix))? as u32 != col_am || native::relation_bool(10, u64::from(ix), 0)? {
                continue;
            }
            let ir = native::close_ptr(2, u64::from(ix), ACCESS_SHARE_LOCK as u64)?;
            ok = index_exact_and_bounded(
                unsafe { sift_pg_base::pg::planner::live(ir)? },
                ix,
                fact_varno,
                arm_q,
                arm_quals,
                relid,
                top,
            )?;
            leaf::close_index(ir, NO_LOCK as u64)?;
            if ok {
                break;
            }
        }
    }
    leaf::close_table(heap, NO_LOCK as u64)?;
    Ok(ok)
}

struct BodyWalk<'a> {
    top: PgRef<'a, sift_pg_sys::pg::Node>,
    stack: Vec<u64>,
    seen: Vec<u64>,
    saw_raising: bool,
    ok: bool,
}
fn body_raising_walk(n: u64, w: &mut BodyWalk<'_>) -> Result<(), SiftError> {
    if n == 0 || !w.ok {
        return Ok(());
    }
    if node_tag(crate::pg::planner_node(&u64_ptr(n))) == TAG_QUERY {
        if w.seen.contains(&n) {
            return Ok(());
        }
        w.seen.push(n);
        w.stack.insert(0, n);
        let stk_l = crate::hooks::pg_node_list(&w.stack, false)?;
        let mut h = IleExactBridge(PgAstBridge, None);
        let res = check_cte_body_query(&mut h, n, u64_p(w.top.as_ptr()), stk_l)?;
        crate::plan::host::pg::free_list(stk_l as *mut PgNode)?;
        w.saw_raising |= res.saw_raising;
        if !res.ok {
            w.ok = false;
            w.stack.remove(0);
            return Ok(());
        }
        for (cq, cstk) in res.children {
            if !w.ok {
                break;
            }
            if cstk != 0 {
                let saved = mem::take(&mut w.stack);
                for item in crate::plan::host::client::list_ptrs(u64_ptr::<sift_pg_sys::List>(cstk).cast()) {
                    w.stack.push(u64_p(item));
                }
                crate::plan::host::pg::free_list(cstk as *mut PgNode)?;
                body_raising_walk(cq, w)?;
                w.stack = saved;
            } else {
                body_raising_walk(cq, w)?;
            }
        }
        w.stack.remove(0);
        return Ok(());
    }
    for ch in pg_children_iter(n, 0, 0, true)? {
        if !w.ok {
            break;
        }
        body_raising_walk(ch, w)?;
    }
    Ok(())
}
pub fn sift_agg_cte_body_exact_bounded(
    top: NodeOpt<'_>,
    parents_top_first: PgListRef<'_, sift_pg_sys::pg::Node>,
    cte: NodeOpt<'_>,
) -> bool {
    ile_pg_entry!(false, {
        let (Some(top), Some(cte)) = (tagged(top), cte) else { return Ok(false) };
        let cteq = fields::cte(cte.as_ptr().cast())[2];
        if node_tag(crate::pg::planner_node(&u64_ptr(cteq))) != TAG_QUERY {
            return Ok(false);
        }

        let mut w = BodyWalk { top, stack: Vec::new(), seen: Vec::new(), saw_raising: false, ok: true };
        for item in parents_top_first.iter() {
            w.stack.insert(0, u64_p(item.as_ptr()));
        }
        body_raising_walk(cteq, &mut w)?;
        Ok(w.ok && w.saw_raising)
    })
}
fn open_exact_host(p: &CAggPlan) -> Result<Option<PgRef<'_, HostRel>>, SiftError> {
    let pw = native::json_raw(0, ptr::from_ref(p), 0, 0, 0, 0, 0)?;
    let is_table = (pw[6] & 1) != 0;
    let ix = u64_ptr::<c_void>(pw[4]);
    let host = unsafe {
        sift_pg_base::pg::planner::live::<HostRel, _>(native::relation_ptr(12, pw[3], ACCESS_SHARE_LOCK as u64)?)?
    };
    if !is_table && !ix.is_null() && fields::index((ix).cast())[1] != 0 {
        let rw = native::rel_info_raw((pw[1]) as *mut _)?;
        let parse = crate::pg::node_ptr(fields::planner(crate::pg::u64_const::<PgNode>(pw[0]).cast())[1]);
        let actual = native::clauses_ptr((rw[6]) as *mut _)?;
        let quals = u64_ptr::<PgNode>(native_ast::explicit(actual.cast())?);
        if !indpred_checked_before(host, rw[0] as u32, unsafe { PgRef::from_raw(parse) }, unsafe {
            PgRef::from_raw(quals)
        })? {
            leaf::unlock_relation(host.as_ptr().cast(), NO_LOCK as u64)?;
            return Ok(None);
        }
    }
    Ok(Some(host))
}
fn stream_recordset_exact(p: &CAggPlan, host: PgRef<'_, HostRel>, el: &CSiftAggXElem) -> Result<bool, SiftError> {
    if el.r#fn != SAGG_E_RECORDSET || el.group_leaf < 0 {
        return Ok(false);
    }
    let pw = native::json_raw(0, ptr::from_ref(p), 0, 0, 0, 0, 0)?;
    let mut ch: *mut PgNode = ptr::null_mut();
    for c in 0..(el.ncols.clamp(0, el.col_leaf.len() as i32) as usize) {
        if !el.col_kind[c] && el.col_leaf[c] >= 0 && el.col_type[c] != TEXTOID && el.col_type[c] != JSONBOID {
            ch = native::change_ptr(ch, 2, el.col_leaf[c] as u64, 0)?;
        }
    }
    let ok = native::json_bool(3, pw[5], 2, host.as_ptr(), pw[6] & 1, el.group_leaf as u64, ch)?;
    bms_free(ch)?;
    Ok(ok)
}
fn ext_stream(x: &CSiftAggExt, s: i32) -> &CSiftAggXElem {
    if s == 0 { &x.elem } else { &x.streams[(s - 1) as usize] }
}
pub fn sift_agg_unnest_tests_exact_safe(p: &CAggPlan) -> Result<bool, SiftError> {
    let pw = native::json_raw(0, ptr::from_ref(p), 0, 0, 0, 0, 0)?;
    let p1 = native::json_raw(1, ptr::from_ref(p), 0, 0, 0, 0, 0)?;
    let xp = u64_ptr::<CSiftAggExt>(p1[2]);
    if xp.is_null() || pw[7] == 0 || (pw[6] & 4) == 0 {
        return Ok(false);
    }
    let x = unsafe { &*xp };
    if !x.unnest || x.ntests == 0 {
        return Ok(false);
    }
    for tq in crate::plan::host::client::list_ptrs(x.test_quals.cast()) {
        for part in crate::plan::host::client::list_ptrs(tq.cast()).take(3) {
            if planned_expression_raises(crate::pg::required_node(&u64_ptr(pw[0]))?, crate::pg::planner_node(&part))? {
                return Ok(false);
            }
        }
    }
    let Some(host) = open_exact_host(p)? else { return Ok(false) };
    let mut ok = true;
    for t in 0..(x.ntests.max(0) as usize) {
        let xt = &x.test[t];
        ok = !xt.joined
            && xt.doc_leaf < 0
            && xt.stream >= 0
            && xt.stream <= x.nstreams
            && stream_recordset_exact(p, host, ext_stream(x, xt.stream))?;
        if !ok {
            break;
        }
    }
    leaf::unlock_relation(host.as_ptr().cast(), NO_LOCK as u64)?;
    Ok(ok)
}
pub fn sift_agg_test_dim_keys_exact_safe(p: &CAggPlan) -> Result<bool, SiftError> {
    let pw = native::json_raw(0, ptr::from_ref(p), 0, 0, 0, 0, 0)?;
    let p1 = native::json_raw(1, ptr::from_ref(p), 0, 0, 0, 0, 0)?;
    let xp = u64_ptr::<CSiftAggExt>(p1[2]);
    if xp.is_null() || p1[3] == 0 || pw[7] == 0 || (pw[6] & 4) == 0 {
        return Ok(false);
    }
    let x = unsafe { &*xp };
    if !x.unnest || x.ntests == 0 {
        return Ok(false);
    }
    let Some(host) = open_exact_host(p)? else { return Ok(false) };
    let mut ok = true;
    for t in 0..(x.ntests.max(0) as usize) {
        let xt = &x.test[t];
        if xt.dim >= x.nmain && xt.doc_leaf < 0 && xt.stream >= 0 && xt.stream <= x.nstreams {
            ok = stream_recordset_exact(p, host, ext_stream(x, xt.stream))?;
            if !ok {
                break;
            }
        }
    }
    leaf::unlock_relation(host.as_ptr().cast(), NO_LOCK as u64)?;
    Ok(ok)
}
/* ---- IleExactBridge + sift_exact_expr_walker ---- */
fn first_union_arm(sub: u64) -> Result<u64, SiftError> {
    if sub == 0 {
        return Ok(0);
    }
    let mut n = crate::pg::node_ptr(fields::query(crate::pg::u64_const::<PgNode>(sub).cast())[4]);
    if n.is_null() {
        return Ok(sub);
    }
    while node_tag(crate::pg::planner_node(&n.cast())) == TAG_SET_COMBINE_STMT {
        let w = fields::set_operation((n).cast());
        if w[0] != SET_COMBINE_UNION || w[1] == 0 {
            return Ok(0);
        }
        n = crate::pg::node_ptr(w[2]);
    }
    if node_tag(crate::pg::planner_node(&n.cast())) != TAG_RANGETBLREF {
        return Ok(0);
    }
    let rti = native_ast::rtindex(n.cast_const());
    let rte = pg_fields::rte(sub as *const _, (rti) as u32).cast::<PgNode>();
    if (native_ast::rte_flags(rte.cast_const())? & 0xff) as u32 == RTE_SUBQUERY {
        first_union_arm(native_ast::subquery(rte.cast_const()))
    } else {
        Ok(0)
    }
}
fn shallow_call_raises(n: Option<PgRef<'_, Node>>) -> Result<bool, SiftError> {
    let tag = node_tag(n);
    if tag == TAG_FUNCEXPR || tag == TAG_OPEXPR {
        let copy = crate::plan::host::pg::ast_copy(n.as_ptr().cast())?;
        let args = if tag == TAG_FUNCEXPR {
            pg_fields::func_args(copy.cast())
        } else {
            pg_fields::op_args(copy.cast()).cast()
        };
        for (i, a) in crate::plan::host::client::list_ptrs(args.cast()).enumerate() {
            if node_tag(crate::pg::planner_node(&a)) != TAG_CONST {
                let prm = quiet_param_impl(crate::pg::planner_node(&a))?;
                client::list_replace(
                    crate::pg::planner_list(&(args as *mut sift_abi::PgNode)),
                    i as i64,
                    crate::pg::planner_node(
                        &(sift_pg_base::pg::borrow::PgRefOpt::as_ptr(prm) as *mut sift_abi::PgNode),
                    ),
                )?;
            }
        }
        return node_may_raise_impl(crate::pg::planner_node(&copy));
    }
    node_raises_itself_impl(n)
}
#[derive(Debug)]
struct IleExactBridge<'a>(PgAstBridge, Option<&'a ExactQuery<'a>>);
impl_pg_ast_host_forward!(IleExactBridge<'_>);
impl JsonbExactHost for IleExactBridge<'_> {
    fn const_snap(&mut self, n: PgPtr) -> Result<ConstSnap, SiftError> {
        let kv = pg_fields::const_info(n as *const _);
        let is_null = (kv >> 32) != 0;
        let typid = kv as u32;
        let mut int_val = 0i64;
        let mut f64_val = 0.0f64;
        let mut is_empty_text_array = false;
        if !is_null {
            match typid {
                INT2OID | INT4OID | INT8OID => int_val = pg_fields::const_int(n as *const _) as i64,
                FLOAT4OID => {
                    let raw = leaf::constant_value(crate::pg::node_ptr(n))?;
                    f64_val = native::relation_f64(17, raw, 0)?;
                }
                FLOAT8OID => f64_val = f64::from_bits(leaf::constant_value(crate::pg::node_ptr(n))?),
                TEXTARRAYOID => {
                    let raw = leaf::constant_value(crate::pg::node_ptr(n))?;
                    is_empty_text_array = unsafe { super::inset::array_count(raw)? } == 0;
                }
                _ => {}
            }
        }
        Ok(ConstSnap { is_null, typid, int_val, f64_val, is_empty_text_array })
    }
    fn coerce_io_info(&mut self, n: PgPtr) -> Result<(PgPtr, u32), SiftError> {
        let w = native::coercion_raw(n as *mut _)?;
        Ok((w[0], w[1] as u32))
    }
    fn fieldselect_info(&mut self, n: PgPtr) -> Result<(PgPtr, i16), SiftError> {
        let w = native::state_raw(crate::pg::node_ptr(n), 6, 0, ptr::null_mut(), 0)?;
        Ok((w[0], w[1] as i64 as i16))
    }
    fn make_text_const_path(&mut self, const_node: PgPtr) -> Result<PgPtr, SiftError> {
        let expr = unsafe { PgRef::<sift_pg_sys::Node>::from_raw(u64_ptr(const_node)) };
        let Some(value) = expr.and_then(|expr| expr.cast::<sift_pg_sys::pg::Const>()) else { return Ok(0) };
        let Some(path) = sift_pg_base::pg::exprs::text_node(value)? else { return Ok(0) };
        Ok(u64_p(list_append(PgListRef::NIL, Some(path.node()))?.as_ptr()))
    }
    fn schema_covers_path(&mut self, att: i16, path: PgPtr, is_srf: bool) -> Result<bool, SiftError> {
        let c = self.1.ok_or_else(|| SiftError::invariant("missing exact query index"))?;
        exact_schema_covers_path_impl(c.ir, c.ops, c.cs, att, unsafe { PgListRef::from_raw(u64_ptr(path)) }, is_srf)
    }
    fn first_union_arm(&mut self, sub: PgPtr) -> Result<PgPtr, SiftError> {
        first_union_arm(sub)
    }
    fn aggref_fnoid(&mut self, n: PgPtr) -> Result<u32, SiftError> {
        Ok(pg_fields::agg_info(n as *const _) as u32)
    }
    fn aggref_raises(&mut self, a: PgPtr, q: PgPtr) -> Result<bool, SiftError> {
        Ok(aggref_raises_impl(crate::pg::planner_node(&u64_ptr(a)))? && !native::relation_bool(18, a, q)?)
    }
    fn coalesce_args(&mut self, n: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(native_ast::coalesce_args(n as *const _))
    }
    fn nullif_args(&mut self, n: PgPtr) -> Result<PgPtr, SiftError> {
        leaf::nullif_args(crate::pg::node_ptr(n))
    }
    fn json_build_object_catalog_oid(&mut self) -> Result<u32, SiftError> {
        Ok(native::catalog_raw()?[2] as u32)
    }
    fn node_may_raise(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        node_may_raise_impl(crate::pg::planner_node(&u64_ptr(n)))
    }
    fn node_raises_itself(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        node_raises_itself_impl(planner_node(&u64_ptr(n)))
    }
    fn shallow_call_raises(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        shallow_call_raises(crate::pg::planner_node(&crate::pg::node_ptr(n)))
    }
    fn query_expr_may_raise(&mut self, q: PgPtr, n: PgPtr) -> Result<bool, SiftError> {
        query_expr_may_raise_impl(crate::pg::required_node(&u64_ptr(q))?, crate::pg::planner_node(&u64_ptr(n)))
    }
    fn query_qual_may_raise(&mut self, q: PgPtr, quals: PgPtr) -> Result<bool, SiftError> {
        query_qual_may_raise_impl(crate::pg::required_node(&u64_ptr(q))?, crate::pg::planner_node(&u64_ptr(quals)))
    }
    fn query_jointree_quals(&mut self, q: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(native_ast::quals(q as *const _))
    }
    fn rel_exact_bounded(
        &mut self,
        relid: u32,
        varno: u32,
        arm_q: PgPtr,
        arm_quals: PgPtr,
        top: PgPtr,
    ) -> Result<bool, SiftError> {
        let query = crate::pg::node_ptr(arm_q);
        let quals = crate::pg::node_ptr(arm_quals);
        let root = crate::pg::node_ptr(top);
        rel_exact_bounded_impl(
            relid,
            varno,
            crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Query>(&query)),
            crate::pg::opt_abi(crate::pg::planner_node::<Node>(&quals)),
            crate::pg::opt_abi(crate::pg::planner_node::<Node>(&root)),
        )
    }
}
fn exact_expr_walk(n: NodeOpt<'_>, cx: &mut ExactQuery<'_>) -> Result<(), SiftError> {
    if n.is_none() || cx.bad {
        return Ok(());
    }
    if node_tag(tagged(n)) == TAG_QUERY {
        let saved = cx.stack;
        cx.stack = unsafe { PgListRef::from_raw(native::cons_ptr(n.as_ptr(), saved.as_ptr().cast())?.cast()) };
        let fl = (leaf::examine_rtes()? | leaf::skip_aliases()?) as i32;
        for ch in crate::plan::cte::tree::walk_children(n, true, fl as u64)? {
            if cx.bad {
                break;
            }
            exact_expr_walk(ch, cx)?;
        }
        leaf::delete_first(cx.stack.as_ptr().cast())?;
        cx.stack = saved;
        return Ok(());
    }
    let mut h = IleExactBridge(PgAstBridge, Some(cx));
    match check_exact_expr_node(
        &mut h,
        u64_p(n.as_ptr()),
        u64_p(cx.stack.as_ptr()),
        cx.target_relid,
        cx.allow_float_arith,
    )? {
        ExactWalkAction::Bad => {
            cx.bad = true;
            return Ok(());
        }
        ExactWalkAction::SafeSkipChildren => return Ok(()),
        ExactWalkAction::SafeRecurse => {}
    }
    if crate::plan::host::rewrite::throwing::is_const_list(crate::pg::planner_node(&n.as_ptr().cast())) {
        return Ok(());
    }
    for ch in crate::plan::cte::tree::walk_children(n, false, 0)? {
        if cx.bad {
            break;
        }
        exact_expr_walk(ch, cx)?;
    }
    Ok(())
}
