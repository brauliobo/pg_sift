use crate::hooks::sift_rs_un_exists_types_compat;
use crate::plan::abi::unnest::{
    F_JSONB_TO_RECORDSET, IS_NOT_NULL, JOIN_INNER, PARAM_EXEC, RELKIND_MATVIEW, RELKIND_PARTITIONED_TABLE,
    RELKIND_RELATION,
};
use crate::plan::consts::QTW_EXAMINE_RTES_BEFORE;
pub use crate::plan::unnest::exists::inits::{
    exists_collect_inits_inner, exists_has_subplan_param_inner, exists_inits_cost_inner,
};
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    UNNEST_TAG_PARAM as TAG_PARAM, UNNEST_TAG_PHV as TAG_PHV, UNNEST_TAG_QUERY as TAG_QUERY, UNNEST_TAG_RTE as TAG_RTE,
    UNNEST_TAG_SUBPLAN as TAG_SUBPLAN, UNNEST_TAG_VAR as TAG_VAR,
};
use crate::plan::unnest::host::{
    cb_finish, check_stack_and_interrupts, contain_volatile, get_base_type, get_commutator, get_opcode, lappend,
    list_concat, list_copy, list_len, list_make1, list_nth, make_ands_explicit, make_ands_implicit, make_const,
    mutator_recurse, node_inspect, pg_copy, pull_varnos_of_level, text_bytes_equal,
};
use crate::plan::unnest::host_plan::safety_flag;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, INT4OID, TEXTOID, VARCHAROID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef},
    exprs,
};
use sift_pg_sys::{Node, pg};
pub fn subroot_of(glob: *const sift_abi::PgNode, plan_id: i32) -> Result<*mut sift_abi::HostPlannerInfo, SiftError> {
    if glob.is_null() || plan_id < 1 {
        return Ok(ptr::null_mut());
    }
    let _ = glob;
    Ok(ptr::null_mut())
}
#[repr(C)]
struct TablesampleWalk {
    inits: *mut sift_abi::HostPlannerInfo,
    subroots: *mut c_void,
    found: bool,
}
pub fn initplan_of(
    root: *mut sift_abi::HostPlannerInfo,
    pr: *mut sift_pg_sys::pg::Param,
) -> Result<*mut sift_pg_sys::pg::SubPlan, SiftError> {
    let mut r = requests::PlanInput::default();
    r.i32s[0] = 15;
    r.arg0 = root.cast();
    r.arg1 = pr.cast();
    Ok(r.execute()?.arg0.cast())
}
fn walk_subroot(w: &mut TablesampleWalk, plan_id: i32) -> Result<bool, SiftError> {
    if w.subroots.is_null() || plan_id < 1 || plan_id > list_len(w.subroots.cast())? {
        w.found = true;
        return Ok(true);
    }
    let sub = list_nth(w.subroots.cast(), plan_id - 1)?;
    let prev = w.inits;
    w.inits = sub.cast();
    let parse = crate::plan::unnest::host::planner_info(sub)?.arg0;
    let _ = run_tablesample_walk(parse, w)?;
    w.inits = prev;
    Ok(w.found)
}
fn run_tablesample_walk(n: *mut sift_abi::PgNode, w: &mut TablesampleWalk) -> Result<bool, SiftError> {
    if n.is_null() || w.found {
        return Ok(false);
    }
    let ni = node_inspect(n.cast())?;
    if ni.tag == TAG_RTE {
        if !ni.ptrs[2].is_null() {
            w.found = true;
            return Ok(true);
        }
        return Ok(false);
    }
    let ctx = ptr::from_mut(w);
    let walk = |kind, flags| -> Result<bool, SiftError> {
        let mut wr = requests::Walk {
            arg0: n.cast(),
            arg1: (tablesample_walk_cb as *mut u8).cast(),
            arg2: ctx.cast(),
            ..Default::default()
        };
        wr.i32s[0] = kind;
        wr.i32s[1] = flags;
        Ok(wr.execute()?.u64s[0] != 0)
    };
    if ni.tag == TAG_QUERY {
        check_stack_and_interrupts()?;
        return walk(1, QTW_EXAMINE_RTES_BEFORE);
    }
    if ni.tag == TAG_SUBPLAN {
        return Ok(walk_subroot(w, ni.i32s[2])? || walk(0, 0)?);
    }
    if ni.tag == TAG_PARAM {
        if !w.inits.is_null() && ni.i32s[0] == PARAM_EXEC {
            let isp = initplan_of(w.inits.cast(), n.cast())?;
            if !isp.is_null() {
                return walk_subroot(w, node_inspect(isp.cast())?.i32s[2]);
            }
        }
        return Ok(false);
    }
    walk(0, 0)
}
unsafe extern "C" fn tablesample_walk_cb(
    n: *mut sift_abi::PgNode,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { cb_finish(|| run_tablesample_walk(n.cast(), &mut *ctx.cast::<TablesampleWalk>()), true, st, err) }
}
pub fn query_has_tablesample(
    q: *mut sift_pg_sys::pg::Query,
    inits: *mut sift_abi::HostPlannerInfo,
    subroots: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let mut w = TablesampleWalk { inits: inits.cast(), subroots: subroots.cast(), found: false };
    let _ = run_tablesample_walk(q.cast(), &mut w)?;
    Ok(w.found)
}
pub fn lookup_var_of(n: PgRef<'_, Node>) -> Option<PgRef<'_, pg::Var>> {
    if let Some(cast) = n.cast::<pg::RelabelType>() {
        return cast.arg()?.cast::<pg::Var>().filter(|v| cast.resulttype() == TEXTOID && v.vartype() == VARCHAROID);
    }
    n.cast()
}
pub fn join_op_ok(fn_type: u32, lk_expr: PgRef<'_, Node>, opno: u32) -> Result<bool, SiftError> {
    let lk_type = exprs::type_of(Some(lk_expr))?;
    if !sift_rs_un_exists_types_compat(fn_type, get_base_type(fn_type)?, lk_type, get_base_type(lk_type)?) {
        return Ok(false);
    }
    if get_opcode(opno)? == 0 {
        return Ok(false);
    }
    if crate::plan::host::pg::type_array(lk_type)? == 0 {
        return Ok(false);
    }
    if (crate::plan::host::pg::join_support(u64::from(opno), u64::from(fn_type))?.flags & 2) == 0 {
        return Ok(false);
    }
    let mut sr = requests::PlanInput::default();
    sr.i32s[0] = 5;
    sr.u32s[0] = opno;
    sr.u32s[1] = fn_type;
    Ok(sr.execute()?.u64s[0] as i32 == BTEQUAL_STRATEGY_NUMBER)
}
pub fn entry(query: PgRef<'_, pg::Query>, index: u32) -> Option<PgRef<'_, pg::RangeTblEntry>> {
    query.rtable().get(index.checked_sub(1)? as usize)?.cast()
}
pub fn single_function(rte: PgRef<'_, pg::RangeTblEntry>) -> Option<PgRef<'_, pg::FuncExpr>> {
    if rte.rtekind() != pg::RTEKind::RTE_FUNCTION || rte.funcordinality() || rte.functions().len() != 1 {
        return None;
    }
    rte.functions().get(0)?.cast::<pg::RangeTblFunction>()?.funcexpr()?.cast()
}
pub fn fn_rte_ok(rte: PgRef<'_, pg::RangeTblEntry>) -> Result<bool, SiftError> {
    let Some(f) = single_function(rte).filter(|f| f.funcid() == F_JSONB_TO_RECORDSET && f.args().len() == 1) else {
        return Ok(false);
    };
    let Some(arg) = f.args().get(0) else { return Ok(false) };
    let arg = arg.as_ptr().cast();
    if crate::plan::host::pg::ast_sublink(arg)? != 0 || safety_flag(4, arg, ptr::null(), 1)? {
        return Ok(false);
    }
    Ok(pull_varnos_of_level(ptr::null_mut(), arg.cast(), 0)?.is_null())
}
pub fn lk_rte_ok(sub: PgRef<'_, pg::Query>, rte: PgRef<'_, pg::RangeTblEntry>) -> Result<bool, SiftError> {
    Ok(rte.rtekind() == pg::RTEKind::RTE_RELATION
        && matches!(i32::from(rte.relkind() as u8), RELKIND_RELATION | RELKIND_PARTITIONED_TABLE | RELKIND_MATVIEW)
        && rte.tablesample().is_none()
        && !rte.security_barrier()
        && rte.security_quals().is_empty()
        && !safety_flag(13, sub.as_ptr().cast(), rte.as_ptr().cast(), 0)?)
}
#[repr(C)]
struct StripNullingCtx {
    join_rti: u32,
    depth: i32,
}
fn run_strip_nulling(n: *mut sift_abi::PgNode, c: &mut StripNullingCtx) -> Result<*mut sift_abi::PgNode, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    let ni = node_inspect(n.cast())?;
    if ni.tag == TAG_VAR {
        let v = pg_copy(n.cast())?;
        if c.join_rti > 0 && ni.i32s[2] == c.depth {
            let mut mr = requests::EditNode::default();
            mr.i32s[0] = 1;
            mr.i32s[4] = 2;
            mr.u32s[0] = c.join_rti;
            mr.arg0 = v;
            mr.execute(36)?;
        }
        return Ok(v);
    }
    if ni.tag == TAG_PHV {
        let phv = pg_copy(n.cast())?;
        let inner = run_strip_nulling(ni.ptrs[0].cast(), c)?;
        let mut mr = requests::EditNode::default();
        mr.i32s[0] = 2;
        mr.u32s[0] = if c.join_rti > 0 && ni.i32s[0] == c.depth { c.join_rti } else { 0 };
        mr.arg0 = phv;
        mr.arg1 = inner;
        mr.execute(36)?;
        return Ok(phv);
    }
    if ni.tag == TAG_QUERY {
        let mut nested = StripNullingCtx { join_rti: c.join_rti, depth: c.depth + 1 };
        let mut mr = requests::Mutate::default();
        mr.i32s[0] = 1;
        mr.arg0 = n.cast();
        mr.arg1 = (strip_nulling_cb as *mut u8).cast();
        mr.arg2 = (&raw mut nested).cast();
        return Ok(mr.execute()?.arg0);
    }
    mutator_recurse(n.cast(), (strip_nulling_cb as *mut u8).cast(), ptr::from_mut(c).cast())
}
unsafe extern "C" fn strip_nulling_cb(
    n: *mut sift_abi::PgNode,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        cb_finish(
            || run_strip_nulling(n.cast(), &mut *ctx.cast::<StripNullingCtx>()).map(|p| p.cast()),
            n.cast(),
            st,
            err,
        )
    }
}
pub(super) fn local_column(v: PgRef<'_, pg::Var>, rti: u32) -> bool {
    v.varno() as u32 == rti && v.varlevelsup() == 0 && v.varattno() > 0
}
fn clause_null_on_rel(expr: Option<PgRef<'_, Node>>, lk_rti: u32) -> Result<bool, SiftError> {
    let Some(node) = expr.and_then(exprs::unrelabeled) else { return Ok(false) };
    if let Some(v) = node.cast::<pg::Var>() {
        return Ok(local_column(v, lk_rti));
    }
    if let Some(b) = node.cast::<pg::BoolExpr>() {
        let args = b.args();
        if b.boolop() == pg::BoolExprType::NOT_EXPR {
            return clause_null_on_rel(args.get(0), lk_rti);
        }
        for arg in args.iter() {
            if !clause_null_on_rel(arg, lk_rti)? {
                return Ok(false);
            }
        }
        return Ok(!args.is_empty());
    }
    let args = if let Some(op) = node.cast::<pg::OpExpr>() {
        if !op_strict(op.opno())? {
            return Ok(false);
        }
        op.args()
    } else if let Some(f) = node.cast::<pg::FuncExpr>() {
        if !func_strict(f.funcid())? {
            return Ok(false);
        }
        f.args()
    } else {
        return Ok(false);
    };
    for arg in args.iter() {
        if clause_null_on_rel(arg, lk_rti)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn clause_rejects_null_rel(clause: Option<PgRef<'_, Node>>, lk_rti: u32) -> Result<bool, SiftError> {
    let Some(node) = clause.and_then(exprs::unrelabeled) else { return Ok(false) };
    if let Some(b) = node.cast::<pg::BoolExpr>() {
        let args = b.args();
        if b.boolop() == pg::BoolExprType::NOT_EXPR {
            return clause_null_on_rel(args.get(0), lk_rti);
        }
        let any = b.boolop() == pg::BoolExprType::AND_EXPR;
        for arg in args.iter() {
            if clause_rejects_null_rel(arg, lk_rti)? == any {
                return Ok(any);
            }
        }
        return Ok(!any && !args.is_empty());
    }
    if let Some(t) = node.cast::<pg::NullTest>() {
        return Ok(!t.argisrow()
            && t.nulltesttype() == pg::NullTestType::IS_NOT_NULL
            && clause_null_on_rel(t.arg(), lk_rti)?);
    }
    if let Some(t) = node.cast::<pg::BooleanTest>() {
        return match t.booltesttype() {
            pg::BoolTestType::IS_TRUE => clause_rejects_null_rel(t.arg(), lk_rti),
            pg::BoolTestType::IS_FALSE | pg::BoolTestType::IS_NOT_UNKNOWN => clause_null_on_rel(t.arg(), lk_rti),
            _ => Ok(false),
        };
    }
    if let Some(op) = node.cast::<pg::ScalarArrayOpExpr>() {
        let args = op.args();
        return Ok(op.use_or()
            && args.len() == 2
            && ((op_strict(op.opno())? && clause_null_on_rel(args.get(0), lk_rti)?)
                || clause_null_on_rel(args.get(1), lk_rti)?));
    }
    clause_null_on_rel(Some(node), lk_rti)
}
pub fn make_array_saop(
    e_var: *const sift_pg_sys::pg::Var,
    eq_opno: u32,
    inputcollid: u32,
    arr_q: *mut sift_pg_sys::pg::Query,
    location: i32,
) -> Result<*mut sift_pg_sys::pg::ScalarArrayOpExpr, SiftError> {
    let mut r = requests::EditNode::default();
    r.i32s[0] = 1;
    r.i32s[1] = location;
    r.u32s[0] = eq_opno;
    r.u32s[1] = inputcollid;
    r.arg0 = e_var as *mut sift_abi::PgNode;
    r.arg1 = arr_q.cast();
    Ok(r.execute(35)?.arg0.cast())
}
fn remap_lk_node(
    node: *mut sift_abi::PgNode,
    lk_rti: u32,
    sn: &mut StripNullingCtx,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    crate::plan::host::pg::ast_change_vars(node.cast(), u64::from(lk_rti), 1, 0)?;
    run_strip_nulling(node.cast(), sn)
}
fn build_array_saop(
    e_var: *const sift_pg_sys::pg::Var,
    eq_opno: u32,
    inputcollid: u32,
    lk_expr: *const sift_abi::PgNode,
    lk_rte: PgRef<'_, pg::RangeTblEntry>,
    sub_rteperminfos: *mut sift_pg_sys::pg::Query,
    lk_rti: u32,
    join_rti: u32,
    lk_quals: *mut sift_abi::PgList,
) -> Result<*mut sift_pg_sys::pg::ScalarArrayOpExpr, SiftError> {
    let lk_copy = pg_copy(lk_rte.as_ptr().cast())?;
    let mut sn = StripNullingCtx { join_rti, depth: 0 };
    let mut quals = remap_lk_node(pg_copy(lk_quals.cast())?.cast(), lk_rti, &mut sn)?;
    let target = remap_lk_node(pg_copy(lk_expr.cast())?.cast(), lk_rti, &mut sn)?;
    let mut nr = requests::EditNode::default();
    nr.i32s[0] = 2;
    nr.i32s[1] = IS_NOT_NULL;
    nr.arg0 = pg_copy(target)?;
    let nonnull = nr.execute(35)?.arg0;
    quals = lappend(quals, nonnull)?;
    let perm_idx = lk_rte.perminfoindex();
    let mut sr = requests::EditNode::default();
    sr.i32s[0] = 9;
    sr.i32s[1] = 1 | 2;
    sr.i32s[2] = 1;
    sr.i32s[3] = i32::from(perm_idx != 0);
    sr.arg0 = lk_copy;
    sr.execute(36)?;
    let perms = if perm_idx == 0 {
        ptr::null_mut()
    } else {
        list_make1(pg_copy(crate::plan::host::pg::ast_permissions(sub_rteperminfos.cast(), lk_rte.as_ptr().cast())?)?)?
    };
    let te = crate::plan::host::pg::target_entry(target, 1, c"k".as_ptr() as *mut sift_abi::PgNode, 0, 0)?;
    let arr_q = requests::PlanAction {
        arg0: lk_copy,
        arg1: perms,
        arg2: make_ands_explicit(quals.cast())?.cast(),
        arg3: list_make1(te)?,
        ..Default::default()
    }
    .execute(54)?
    .arg0;
    make_array_saop(e_var, eq_opno, inputcollid, arr_q.cast(), -1)
}
struct JoinEq<'a> {
    element: PgRef<'a, pg::Var>,
    lookup: PgRef<'a, Node>,
    operator: u32,
    collation: u32,
}
fn match_join_eq(c: PgRef<'_, Node>, fn_rti: u32, lk_rti: u32) -> Result<Option<JoinEq<'_>>, SiftError> {
    let Some(op) = c.cast::<pg::OpExpr>() else { return Ok(None) };
    let args = op.args();
    if args.len() != 2
        || crate::plan::host::pg::ast_sublink(c.as_ptr().cast())? != 0
        || safety_flag(4, c.as_ptr().cast(), ptr::null(), 0)?
        || !safety_flag(1, c.as_ptr().cast(), ptr::null(), 0)?
    {
        return Ok(None);
    }
    let (Some(l), Some(r)) = (args.get(0), args.get(1)) else { return Ok(None) };
    let element_var = |v: &PgRef<'_, pg::Var>| local_column(*v, fn_rti);
    let (element, lookup, operator) = if let Some(v) = l.cast::<pg::Var>().filter(element_var) {
        (v, r, op.opno())
    } else if let Some(v) = r.cast::<pg::Var>().filter(element_var) {
        (v, l, get_commutator(op.opno())?)
    } else {
        return Ok(None);
    };
    let collation = op.inputcollid();
    if !lookup_var_of(lookup).is_some_and(|v| local_column(v, lk_rti))
        || operator == 0
        || !join_op_ok(element.vartype(), lookup, operator)?
        || (is_text_type(element.vartype()) && !text_bytes_equal(collation)?)
    {
        return Ok(None);
    }
    Ok(Some(JoinEq { element, lookup, operator, collation }))
}
#[derive(Default)]
struct RelUse {
    element: bool,
    lookup: bool,
    join: bool,
}
impl RelUse {
    fn walk(&mut self, n: PgRef<'_, Node>, fn_rti: u32, lk_rti: u32, join_rti: u32) -> Result<(), SiftError> {
        if let Some(v) = n.cast::<pg::Var>() {
            if v.varlevelsup() == 0 {
                let vn = v.varno() as u32;
                self.element |= vn == fn_rti;
                self.lookup |= vn == lk_rti;
                self.join |= join_rti > 0 && vn == join_rti;
            }
            return Ok(());
        }
        sift_pg_base::pg::tree::any_child(n, |item| {
            self.walk(item, fn_rti, lk_rti, join_rti)?;
            Ok(false)
        })?;
        Ok(())
    }
}
pub fn try_rewrite_join(sub: PgRef<'_, pg::Query>, jt: PgRef<'_, pg::FromExpr>) -> Result<bool, SiftError> {
    let from = jt.fromlist();
    let (left, right, outer, join_rti, on) = match from.len() {
        1 => {
            let Some(j) = from.get(0).and_then(PgRef::cast::<pg::JoinExpr>) else { return Ok(false) };
            if !matches!(j.jointype(), pg::JoinType::JOIN_INNER | pg::JoinType::JOIN_LEFT) {
                return Ok(false);
            }
            (j.larg(), j.rarg(), j.jointype() == pg::JoinType::JOIN_LEFT, j.rtindex() as u32, j.quals())
        }
        2 => (from.get(0), from.get(1), false, 0, None),
        _ => return Ok(false),
    };
    let (Some(l), Some(r)) =
        (left.and_then(PgRef::cast::<pg::RangeTblRef>), right.and_then(PgRef::cast::<pg::RangeTblRef>))
    else {
        return Ok(false);
    };
    let (mut fn_rti, mut lk_rti) = (l.rtindex() as u32, r.rtindex() as u32);
    let (Some(mut fn_rte), Some(mut lk_rte)) = (entry(sub, fn_rti), entry(sub, lk_rti)) else { return Ok(false) };
    if !outer && fn_rte.rtekind() != pg::RTEKind::RTE_FUNCTION {
        core::mem::swap(&mut fn_rti, &mut lk_rti);
        core::mem::swap(&mut fn_rte, &mut lk_rte);
    }
    if !fn_rte_ok(fn_rte)? || !lk_rte_ok(sub, lk_rte)? {
        return Ok(false);
    }
    let implicit = |node: PgRef<'_, Node>| make_ands_implicit(node.as_ptr().cast());
    let on_quals = on.map(implicit).transpose()?.unwrap_or(ptr::null_mut());
    let where_quals = jt.quals().map(implicit).transpose()?.unwrap_or(ptr::null_mut());
    let all_quals = list_concat(list_copy(on_quals.cast())?, where_quals.cast())?;
    let mut lk_quals = ptr::null_mut();
    let mut elem_quals = ptr::null_mut();
    let mut eq_match = None;
    // SAFETY: the planner owns both lists of clauses throughout the rewrite.
    let (clauses, filters) =
        unsafe { (PgListRef::<Node>::from_raw(all_quals.cast()), PgListRef::<Node>::from_raw(where_quals.cast())) };
    for clause in clauses.iter().flatten() {
        let c = clause.as_ptr().cast();
        if crate::plan::host::pg::ast_sublink(c)? != 0 {
            return Ok(false);
        }
        let mut used = RelUse::default();
        used.walk(clause, fn_rti, lk_rti, join_rti)?;
        if used.join || safety_flag(4, c, ptr::null(), 1)? {
            return Ok(false);
        }
        if used.lookup {
            if used.element {
                if eq_match.is_some() {
                    return Ok(false);
                }
                eq_match = match_join_eq(clause, fn_rti, lk_rti)?;
                if eq_match.is_none() {
                    return Ok(false);
                }
            } else {
                if safety_flag(4, c, ptr::null(), 0)?
                    || contain_volatile(c)?
                    || safety_flag(10, sub.as_ptr().cast(), c, 0)?
                {
                    return Ok(false);
                }
                lk_quals = lappend(lk_quals, c)?;
            }
        } else {
            elem_quals = lappend(elem_quals, c)?;
        }
    }
    let Some(eq) = eq_match else {
        return Ok(false);
    };
    if outer {
        let mut strict = false;
        for item in filters.iter() {
            strict |= clause_rejects_null_rel(item, lk_rti)?;
        }
        if !strict {
            return Ok(false);
        }
    }
    let mut rtr_req = requests::EditNode::default();
    rtr_req.i32s[0] = 4;
    rtr_req.u32s[0] = fn_rti;
    let fn_rtr = rtr_req.execute(35)?.arg0;
    let mut sn = StripNullingCtx { join_rti, depth: 0 };
    let saop = build_array_saop(
        eq.element.as_ptr(),
        eq.operator,
        eq.collation,
        eq.lookup.as_ptr().cast(),
        lk_rte,
        sub.rteperminfos().as_ptr().cast(),
        lk_rti,
        join_rti,
        lk_quals.cast(),
    )?;
    elem_quals = run_strip_nulling(elem_quals, &mut sn)?;
    let new_jt = crate::plan::host::pg::from_expr(
        list_make1(fn_rtr)?,
        make_ands_explicit(lappend(elem_quals, saop.cast())?.cast())?.cast(),
    )?;
    let mut lkr = requests::EditNode::default();
    lkr.i32s[0] = 9;
    lkr.i32s[1] = 1;
    lkr.i32s[2] = 0;
    lkr.arg0 = lk_rte.as_ptr().cast();
    lkr.execute(36)?;
    if join_rti > 0 {
        let jrte = list_nth(sub.rtable().as_ptr().cast(), (join_rti - 1) as i32)?;
        let mut jrr = requests::EditNode::default();
        jrr.i32s[0] = 9;
        jrr.i32s[1] = 1 | 4;
        jrr.i32s[2] = 0;
        jrr.i32s[4] = JOIN_INNER;
        jrr.arg0 = jrte;
        jrr.execute(36)?;
    }
    let c1 = make_const(INT4OID, -1, 0, 4, 1, false, true)?;
    let te = crate::plan::host::pg::target_entry(c1, 1, ptr::null_mut(), 0, 0)?;
    let mut qr = requests::EditNode::default();
    qr.i32s[0] = 8;
    qr.i32s[1] = 1 | 2 | 4;
    qr.i32s[2] = 1;
    qr.arg0 = sub.as_ptr().cast();
    qr.arg1 = new_jt;
    qr.arg2 = list_make1(te)?;
    qr.execute(36)?;
    Ok(true)
}
pub fn is_text_type(t: u32) -> bool {
    t == TEXTOID || t == VARCHAROID
}
pub fn op_strict(opno: u32) -> Result<bool, SiftError> {
    Ok(crate::plan::host::pg::operator_info(u64::from(opno))?.strict != 0)
}
fn func_strict(fnid: u32) -> Result<bool, SiftError> {
    Ok(crate::plan::host::pg::function_info(u64::from(fnid))?.strict != 0)
}
