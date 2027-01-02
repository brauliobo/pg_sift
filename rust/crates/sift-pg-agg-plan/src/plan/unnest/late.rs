use super::elem_is_late;
use crate::hooks::{sift_agg_late_col, sift_agg_late_key};
use crate::pg::{NodeOpt, node_ptr, required_node};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{INNER_VAR, PVC_INCLUDE_AGGREGATES, PVC_RECURSE_PLACEHOLDERS, SAGG_SRC_ELEM};
use crate::plan::common::pg_call_ret;
use crate::plan::expr::compile::{vn_rewrite_aggs_opts_impl, vn_rewrite_target_opts_impl};
use crate::plan::host::pg;
use crate::plan::host::unnest::ops::{clear_var_nulling, set_var_no};
use crate::plan::pb::core::group_exprs_of_rs;
use crate::plan::tail::lateral_arms::sift_agg_is_lateral_arm_case;
use crate::plan::tail::rows_out::{below_join_strip_mut, placeholder_values_impl};
use crate::plan::unnest::PlanResult;
use crate::plan::unnest::host::{
    TAG_AGGREF, TAG_BOOLEXPR, TAG_CASEEXPR, TAG_COALESCE, TAG_JSONEXPR, TAG_MINMAX, TAG_PARAM, TAG_PHV, TAG_ROWCOMPARE,
    TAG_SUBLINK, TAG_SUBPLAN, TAG_VAR, cb_finish, lappend, list_concat, list_concat_copy, list_copy, list_first,
    list_len, list_make1, list_make2, list_nth, list_ptrs, make_bool_const, mcxt_alloc, mutator_recurse, node_children,
    node_inspect, pg_copy, pull_var_clause,
};
use crate::plan::unnest::host_plan::{root_info, throw_errdata};
use crate::plan::unnest::jsonb_seed::unnest_column_inner;
use crate::plan::unnest::plan::quals_in_order_inner;
use crate::plan::unnest::recordset::{Record, recfn_values_inner};
use crate::plan::unnest::test_eval::elem_eval_inner;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{PgExprContext, PgNode, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::late_gates::{GateKind, GateNode, LateGateHost, gates_late};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggXElem};
use sift_pg_agg_abi::vector::CSiftVec;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned};
use sift_pg_sys::pg as sys;
use sift_plan_ir::unnest_late_records::ToExec;

fn to_exec<'un>(n: NodeOpt<'un>, t: &mut ToExec) -> PlanResult<NodeOpt<'un>> {
    if n.is_none() {
        return Ok(None);
    }
    let ni = node_inspect(n)?;
    if ni.tag == TAG_VAR {
        let v = pg_copy(n)?.as_ptr();
        let varno = ni.i32s[0] as u32;
        let lv = ni.i32s[2];
        t.foreign |= lv != 0 || (varno != t.fact && varno != t.elem);
        t.elem_read |= varno == t.elem;
        if varno == t.elem {
            set_var_no(required_node(&v)?, INNER_VAR);
        }
        clear_var_nulling(required_node(&v)?);
        return Ok(unsafe { PgRef::from_raw(v) });
    }
    t.foreign |= matches!(ni.tag, TAG_PARAM | TAG_SUBPLAN | TAG_SUBLINK | TAG_PHV | TAG_AGGREF);
    mutator_recurse(n.as_ptr().cast(), to_exec_mut_cb, ptr::from_mut(t).cast()).map(|p| unsafe { PgRef::from_raw(p) })
}

unsafe extern "C" fn to_exec_mut_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: `to_exec` passes `&mut ToExec` as `ctx` for the duration of `mutator_recurse`.
    unsafe {
        cb_finish(
            || to_exec(PgRef::from_raw(n.cast()), &mut *ctx.cast::<ToExec>()).map(|p| p.as_ptr().cast()),
            n,
            PgRef::from_raw(st),
            PgRef::from_raw(err),
        )
    }
}

unsafe fn reads_late(n: NodeOpt<'_>, p: &mut CAggPlan) -> PlanResult<bool> {
    if n.is_none() {
        return Ok(false);
    }
    // SAFETY: `p` holds a valid `xseed` and `elem_rel` during unnest planning.
    unsafe {
        if let Some(col) = unnest_column_inner(p, n)?
            && col.src == SAGG_SRC_ELEM
        {
            return Ok(elem_is_late(&(*p.xseed).elem, col.slot));
        }
        let ni = node_inspect(n)?;
        if ni.tag == TAG_VAR {
            let relid = crate::plan::unnest::host::rel_paths(PgRef::from_raw(p.elem_rel.cast()))?.i32s[0];
            return Ok(ni.i32s[0] == relid);
        }
        let kids = node_children(n)?.as_ptr();
        for item in list_ptrs(kids) {
            if reads_late(PgRef::from_raw(item), p)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub fn late_joined_inner(x: &CSiftAggExt) -> PlanResult<bool> {
    let mut conds = list_concat(list_copy(unsafe { PgRef::from_raw(x.kexpr.cast_const().cast()) })?, unsafe {
        PgRef::from_raw(x.resid.cast_const().cast())
    })?
    .as_ptr();
    for d in 0..x.ndims as usize {
        conds =
            list_concat(unsafe { PgRef::from_raw(conds) }, unsafe { PgRef::from_raw(x.on[d].cast_const().cast()) })?
                .as_ptr();
        for k in 0..x.dim[d].nkeys {
            if sift_agg_late_key(x, &x.dim[d], k) {
                return Ok(true);
            }
        }
    }
    let vars = pull_var_clause(unsafe { PgRef::from_raw(conds) }, PVC_RECURSE_PLACEHOLDERS)?.as_ptr();
    for item in list_ptrs(vars) {
        let vn = node_inspect(unsafe { PgRef::from_raw(item) })?;
        let rc = &x.rcol[(vn.i32s[1] - 1) as usize];
        if sift_agg_late_col(x, rc.src, rc.slot) {
            return Ok(true);
        }
    }
    Ok(false)
}

unsafe fn gate_node<'un>(p: &CAggPlan, n: NodeOpt<'un>) -> PlanResult<(GateKind, NodeOpt<'un>)> {
    let ni = node_inspect(n)?;
    // SAFETY: `p.root` and `ni.ptrs` are valid PG planner nodes.
    unsafe {
        if ni.tag == TAG_CASEEXPR {
            let lateral = sift_agg_is_lateral_arm_case(crate::pg::opt_abi(p.inputs().planner), crate::pg::opt_abi(n))?;
            let mut kids = ptr::null_mut();
            if !lateral {
                kids = lappend(kids, ni.ptrs[0].cast())?;
            }
            for i_item in list_iter_ptr::<PgNode>(ni.ptrs[1].cast()) {
                let w = node_inspect(PgRef::from_raw(i_item))?;
                if !lateral {
                    kids = lappend(kids, w.ptrs[0].cast())?;
                }
                kids = lappend(kids, w.ptrs[1].cast())?;
            }
            kids = lappend(kids, ni.ptrs[2].cast())?;
            return Ok((if lateral { GateKind::LateralCase } else { GateKind::Case }, PgRef::from_raw(kids)));
        }
        if ni.tag == TAG_COALESCE
            || (ni.tag == TAG_BOOLEXPR
                && (ni.i32s[0] == crate::plan::abi::unnest::AND_EXPR
                    || ni.i32s[0] == crate::plan::abi::unnest::OR_EXPR))
        {
            return Ok((GateKind::FirstAlways, PgRef::from_raw(ni.ptrs[0].cast())));
        }
        if ni.tag == TAG_MINMAX {
            return Ok((GateKind::Opaque, None));
        }
        if ni.tag == TAG_ROWCOMPARE {
            return Ok((
                GateKind::RowCompare,
                list_concat_copy(PgRef::from_raw(ni.ptrs[0].cast()), PgRef::from_raw(ni.ptrs[1].cast()))?,
            ));
        }
        if ni.tag == TAG_JSONEXPR {
            let mut kids = ptr::null_mut();
            for j in 0..5 {
                kids = lappend(kids, ni.ptrs[j].cast())?;
            }
            return Ok((GateKind::Json, PgRef::from_raw(kids)));
        }
        Ok((GateKind::Other, node_children(n)?))
    }
}

struct PlanGates<'a>(&'a mut CAggPlan);
impl LateGateHost for PlanGates<'_> {
    type Err = SiftError;
    fn node(&mut self, n: u64) -> PlanResult<GateNode> {
        // SAFETY: `self.0` is a live `CAggPlan` and `n` is a PG node pointer from this walk.
        let (kind, kids) = unsafe { gate_node(self.0, PgRef::from_raw(node_ptr(n)))? };
        Ok(GateNode { kind, kids: super::host::list_ptrs(kids.as_ptr()).map(|p| crate::pg::p2u(p)).collect() })
    }
    fn reads_late(&mut self, n: u64) -> PlanResult<bool> {
        // SAFETY: `self.0` is a live `CAggPlan` and `n` is a PG node pointer from this walk.
        unsafe { reads_late(PgRef::from_raw(node_ptr(n)), self.0) }
    }
    fn reads_foreign(&mut self, n: u64) -> PlanResult<bool> {
        let mut t = ToExec {
            fact: super::host::rel_paths(unsafe { PgRef::from_raw(self.0.rel.cast()) })?.i32s[0] as u32,
            elem: super::host::rel_paths(unsafe { PgRef::from_raw(self.0.elem_rel.cast()) })?.i32s[0] as u32,
            foreign: false,
            elem_read: false,
        };
        to_exec(unsafe { PgRef::from_raw(node_ptr(n)) }, &mut t)?.as_ptr();
        Ok(t.foreign)
    }
}

fn resolve_placeholders<'un>(p: &mut CAggPlan, n: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    if n.is_none() {
        return Ok(None);
    }
    let (unwrapped, values) = placeholder_values_impl(p.as_node_mut(), n.as_ptr() as u64)?;
    if !unwrapped {
        return Ok(n);
    }
    Ok(unsafe {
        PgRef::from_raw(PgRefOpt::as_ptr(below_join_strip_mut({ crate::pg::borrow_node(node_ptr(values)) })?))
    })
}

unsafe fn item_of<'un>(
    p: &mut CAggPlan,
    fact_id: u32,
    elem_id: u32,
    filter: NodeOpt<'un>,
    args: NodeOpt<'un>,
    ok: &mut bool,
) -> PlanResult<NodeOpt<'un>> {
    let rf = resolve_placeholders(p, filter)?;
    let ra = resolve_placeholders(p, args)?.as_ptr();
    let mut tf = ToExec { fact: fact_id, elem: elem_id, foreign: false, elem_read: false };
    let mut ta = ToExec { fact: fact_id, elem: elem_id, foreign: false, elem_read: false };
    let f = to_exec(rf, &mut tf)?.as_ptr();
    let a = to_exec(unsafe { PgRef::from_raw(ra) }, &mut ta)?.as_ptr();
    // SAFETY: `p` holds valid `xseed` and `elem_rel`; `rf` and `ra` are PG expr nodes.
    let (filter_late, args_late) = unsafe { (reads_late(rf, p)?, reads_late(PgRef::from_raw(ra), p)?) };
    if !tf.elem_read && !ta.elem_read {
        return Ok(None);
    }
    if !tf.foreign && !ta.foreign {
        let fnode = if !f.is_null() { f } else { make_bool_const(true, false)?.as_ptr() };
        return list_make2(fnode, a).map(|p| unsafe { PgRef::from_raw(p) });
    }
    if !filter_late && !args_late {
        return Ok(None);
    }
    let gates = if ta.foreign && args_late { gates_late(&mut PlanGates(p), ra as u64)? } else { false };
    if tf.foreign || gates {
        *ok = false;
        return Ok(None);
    }
    if f.is_null() {
        return list_make1(make_bool_const(true, false)?.as_ptr()).map(|p| unsafe { PgRef::from_raw(p) });
    }
    if args_late {
        list_make1(f).map(|p| unsafe { PgRef::from_raw(p) })
    } else {
        list_make2(f, ptr::null_mut()).map(|p| unsafe { PgRef::from_raw(p) })
    }
}

fn has_late_column(e: &CSiftAggXElem) -> bool {
    (0..e.ncols).any(|c| elem_is_late(e, c))
}

pub unsafe fn late_probe_plan_inner<'un>(p: &mut CAggPlan, ok: &mut bool) -> PlanResult<NodeOpt<'un>> {
    *ok = true;
    // SAFETY: caller provides a live `CAggPlan` with initialized `xseed`, `root`, `rel`, `out`.
    unsafe {
        if !has_late_column(&(*p.xseed).elem) {
            return Ok(None);
        }
        if p.elem_rel.is_null() {
            return list_make1(list_make1(make_bool_const(true, false)?.as_ptr())?).map(|p| PgRef::from_raw(p));
        }
        let fact_id = crate::plan::unnest::host::rel_paths(PgRef::from_raw(p.rel.cast()))?.i32s[0] as u32;
        let elem_id = crate::plan::unnest::host::rel_paths(PgRef::from_raw(p.elem_rel.cast()))?.i32s[0] as u32;
        let mut items = ptr::null_mut();
        let gexprs = group_exprs_of_rs(PgRef::from_raw(p.root.cast()))?;
        for key in gexprs.iter().flatten() {
            let it =
                item_of(p, fact_id, elem_id, None, PgRef::from_raw(list_make1(key.as_ptr().cast())?), ok)?.as_ptr();
            if !it.is_null() {
                items = lappend(items, it)?;
            }
        }
        let reltarget = crate::plan::unnest::host::rel_paths(PgRef::from_raw(p.out.cast()))?.arg4;
        let exprs = vn_rewrite_target_opts_impl(PgRef::from_raw(reltarget.cast()), true)?;
        let parse = root_info(PgRef::from_raw(p.root))?.arg0;
        let having_q = node_inspect(PgRef::from_raw(parse))?.ptrs[3];
        let having = vn_rewrite_aggs_opts_impl(PgRef::from_raw(having_q.cast()), true)?;
        let all_nodes = pull_var_clause(
            PgRef::from_raw(list_make2(exprs.as_ptr(), having.as_ptr())?),
            PVC_INCLUDE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS,
        )?
        .as_ptr();
        for n in list_ptrs(all_nodes) {
            let an = node_inspect(PgRef::from_raw(n))?;
            if an.tag != TAG_AGGREF {
                continue;
            }
            let mut args = ptr::null_mut();
            for j_item in list_iter_ptr::<PgNode>(an.ptrs[0].cast()) {
                let te = node_inspect(PgRef::from_raw(j_item))?;
                args = lappend(args, te.ptrs[0].cast())?;
            }
            let it = item_of(p, fact_id, elem_id, an.child(1), PgRef::from_raw(args), ok)?.as_ptr();
            if !it.is_null() {
                items = lappend(items, it)?;
            }
        }
        Ok(PgRef::from_raw(items))
    }
}

pub fn late_where_plan_inner<'un>(p: &CAggPlan) -> PlanResult<NodeOpt<'un>> {
    let inputs = p.inputs();
    let fact = inputs.base.ok_or_else(|| SiftError::invariant("missing fact relation"))?.relid();
    let elem = inputs.element.ok_or_else(|| SiftError::invariant("missing element relation"))?;
    let mut t = ToExec { fact, elem: elem.relid(), foreign: false, elem_read: false };
    let mut wh = ptr::null_mut();
    for (_, clause) in quals_in_order_inner(inputs.planner, elem.baserestrictinfo())? {
        wh = lappend(wh, to_exec(unsafe { PgRef::from_raw(clause.as_ptr().cast()) }, &mut t)?.as_ptr())?;
    }
    if t.foreign {
        return Err(SiftError::invariant("the quals of the element the scan decides read the element alone"));
    }
    Ok(unsafe { PgRef::from_raw(wh) })
}

#[derive(Debug)]
struct LateItem {
    filter: *mut sys::ExprState,
    raises: bool,
    args: Vec<*mut sys::ExprState>,
}

#[derive(Debug)]
pub struct SiftAggLateProbe {
    items: Vec<LateItem>,
    rec: *const sift_abi::handles::SiftAggRecFn,
    member: *mut sys::TupleTableSlot,
    r#where: *mut sys::ExprState,
}

pub extern "C" fn sift_agg_late_probe_open(
    items: NodeOpt<'_>,
    r#where: NodeOpt<'_>,
    estate: Option<PgRef<'_, sift_abi::PgExecutorState>>,
    rec: NodeOpt<'_>,
) -> NodeOpt<'static> {
    let estate = estate?.as_ptr().cast::<sys::EState>();
    pg_call_ret(None, || unsafe {
        let qcx_ref = McxtRef::from_raw((*estate).es_query_cxt.cast());
        qcx_ref.switch(|| -> PlanResult<NodeOpt<'static>> {
            let rv = Record::new(PgRef::from_raw(rec.as_ptr().cast()))?;
            let member = pg::extra_slot(estate.cast(), rv.desc().as_ptr())?.cast();
            let where_state = r#where
                .map(|w| pg_try_call(|| sys::ExecPrepareQual(w.as_ptr().cast(), estate)))
                .transpose()?
                .unwrap_or(ptr::null_mut());
            let items_iter = list_ptrs(items.as_ptr().cast());
            let mut built = Vec::with_capacity(items_iter.len());
            for it in items_iter {
                let it_len = list_len(PgRef::from_raw(it))?;
                let args_node = if it_len == 2 { list_nth(PgRef::from_raw(it), 1)?.as_ptr() } else { ptr::null_mut() };
                let quals = list_make1(list_first(PgRef::from_raw(it))?.as_ptr())?;
                let filter = pg_try_call(|| sys::ExecPrepareQual(quals.cast(), estate))?;
                let args = list_ptrs(args_node)
                    .map(|arg| pg_try_call(|| sys::ExecPrepareExpr(arg.cast(), estate)))
                    .collect::<PlanResult<Vec<_>>>()?;
                built.push(LateItem { filter, raises: it_len == 1, args });
            }
            let lp = SiftAggLateProbe { items: built, rec: rec.as_ptr().cast(), member, r#where: where_state };
            Ok(PgRef::from_raw(qcx_ref.own(lp)?.as_opaque().cast()))
        })
    })
}

unsafe fn set_member_slot(lp: &SiftAggLateProbe, econtext: Option<PgRef<'_, PgExprContext>>, k: u32) -> PlanResult<()> {
    // SAFETY: `lp.rec` and `lp.member` are valid PG handles; `k` is within the recfn batch.
    unsafe {
        let econtext = econtext.ok_or_else(|| SiftError::invariant("missing late probe expression context"))?;
        let (key, value, is_null) = Record::new(PgRef::from_raw(lp.rec))?.row(k as usize);
        let slot = lp.member;
        pg::clear_tuple(slot.cast())?;
        let i = usize::from(key.is_some());
        if let Some(key) = key {
            *(*slot).tts_values = key as _;
            *(*slot).tts_isnull = false;
        }
        *(*slot).tts_values.add(i) = value as _;
        *(*slot).tts_isnull.add(i) = is_null;
        let slot = pg_try_call(|| sys::ExecStoreVirtualTuple(slot))?;
        (*econtext.as_ptr().cast::<sys::ExprContext>()).ecxt_innertuple = slot;
        Ok(())
    }
}

fn exec_qual(state: Option<PgRef<'_, sys::ExprState>>, econtext: Option<PgRef<'_, PgExprContext>>) -> PlanResult<bool> {
    Ok(pg::exec_qual(state.as_ptr().cast(), econtext.as_ptr().cast(), ptr::null_mut())? != 0)
}

pub unsafe fn late_probe_check_inner(
    lp_ptr: NodeOpt<'_>,
    econtext: Option<PgRef<'_, PgExprContext>>,
    k: u32,
    err: NodeOpt<'_>,
) -> PlanResult<()> {
    // SAFETY: `lp_ptr` was returned by `sift_agg_late_probe_open` and lives for this call.
    unsafe {
        let mut owned = PgOwned::<SiftAggLateProbe>::from_opaque(lp_ptr.as_ptr().cast())?;
        let lp = owned.get().ok_or_else(|| SiftError::invariant("late probe already dropped"))?;
        set_member_slot(lp, econtext, k)?;
        for li in &lp.items {
            if !exec_qual(PgRef::from_raw(li.filter), econtext)? {
                continue;
            }
            if li.raises {
                throw_errdata(err)?;
            }
            for &arg in &li.args {
                pg::eval_switch(arg.cast(), econtext.as_ptr().cast())?;
            }
        }
        Ok(())
    }
}

pub extern "C" fn sift_agg_late_keep(
    lp_ptr: NodeOpt<'_>,
    ee: NodeOpt<'_>,
    rec: NodeOpt<'_>,
    econtext: Option<PgRef<'_, PgExprContext>>,
    cx: Option<McxtRef<'_>>,
    ev: Option<PgRef<'_, CSiftVec>>,
    nel: u32,
    late_out: Option<PgRef<'_, NodeOpt<'_>>>,
) -> Option<PgRef<'static, u64>> {
    let (lp_ptr, ee, rec) =
        (lp_ptr.as_ptr().cast::<c_void>(), ee.as_ptr().cast::<c_void>(), rec.as_ptr().cast::<c_void>());
    let cx = cx.map_or(ptr::null_mut(), |c| ptr::from_ref(c).cast_mut());
    let (ev, late_out) = (ev.as_ptr(), late_out.as_ptr().cast::<*mut *mut c_void>());
    let raw = pg_call_ret(ptr::null_mut(), || unsafe {
        let mut owned_lp =
            if lp_ptr.is_null() { None } else { Some(PgOwned::<SiftAggLateProbe>::from_opaque(lp_ptr)?) };
        let lp = owned_lp.as_mut().and_then(PgOwned::get);
        let has_where = lp.as_ref().is_some_and(|l| !l.r#where.is_null());
        let late_arr = if !rec.is_null() {
            mcxt_alloc(None, (nel.max(1) as usize) * size_of::<*mut PgNode>(), true)?.as_ptr().cast::<*mut PgNode>()
        } else {
            ptr::null_mut()
        };
        *late_out = late_arr.cast();
        if has_where {
            let rv = Record::new(PgRef::from_raw(rec.cast()))?;
            recfn_values_inner(
                rv,
                None,
                sift_pg_base::pg::McxtRef::from_raw(cx),
                crate::guard::opt_slice_mut(ev, rv.ncols()),
                crate::guard::opt_slice_mut(late_arr.cast(), nel as usize),
            )?;
        }
        let mut keep: *mut u64 = ptr::null_mut();
        if (!ee.is_null() || has_where) && nel > 0 {
            keep = mcxt_alloc(None, (nel.div_ceil(64) as usize + 1) * size_of::<u64>(), true)?.as_ptr().cast();
            if !ee.is_null() {
                elem_eval_inner(
                    PgRef::from_raw(ee.cast()),
                    PgRef::from_raw(ev),
                    0,
                    nel,
                    None,
                    Some(crate::guard::opt_slice_mut(keep, nel.div_ceil(64) as usize)),
                )?;
            } else if let Some(l) = lp.as_deref() {
                let words = crate::guard::opt_slice_mut(keep, nel.div_ceil(64) as usize);
                for k in 0..nel {
                    set_member_slot(l, econtext, k)?;
                    if exec_qual(PgRef::from_raw(l.r#where), econtext)? {
                        words[(k >> 6) as usize] |= 1u64 << (k & 63);
                    }
                }
            }
        }
        if !has_where {
            if !rec.is_null() {
                let rv = Record::new(PgRef::from_raw(rec.cast()))?;
                recfn_values_inner(
                    rv,
                    (!keep.is_null()).then(|| crate::guard::opt_slice(keep, nel.div_ceil(64) as usize)),
                    sift_pg_base::pg::McxtRef::from_raw(cx),
                    crate::guard::opt_slice_mut(ev, rv.ncols()),
                    crate::guard::opt_slice_mut(late_arr.cast(), nel as usize),
                )?;
            }
            return Ok(keep);
        }
        if let Some(l) = lp.as_deref()
            && !ee.is_null()
        {
            let words = crate::guard::opt_slice_mut(keep, nel.div_ceil(64) as usize);
            let late = crate::guard::opt_slice_mut(late_arr, nel as usize);
            for (idx, slot) in late.iter_mut().enumerate() {
                let k = idx as u32;
                if !slot.is_null() {
                    set_member_slot(l, econtext, k)?;
                    if exec_qual(PgRef::from_raw(l.r#where), econtext)? {
                        words[(k >> 6) as usize] |= 1u64 << (k & 63);
                    } else {
                        words[(k >> 6) as usize] &= !(1u64 << (k & 63));
                        *slot = ptr::null_mut();
                    }
                }
            }
        }
        Ok(keep)
    });
    unsafe { PgRef::from_raw(raw) }
}
