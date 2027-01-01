use super::elem_is_late;
use crate::hooks::{sift_agg_late_col, sift_agg_late_key};
use crate::pg::NodeOpt;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{INNER_VAR, PVC_INCLUDE_AGGREGATES, PVC_RECURSE_PLACEHOLDERS, SAGG_SRC_ELEM};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::SAGG_E_EACH;
use crate::plan::unnest::host::{
    TAG_JSONEXPR, TAG_ROWCOMPARE, UNNEST_TAG_AGGREF as TAG_AGGREF, UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR,
    UNNEST_TAG_CASEEXPR as TAG_CASEEXPR, UNNEST_TAG_COALESCE as TAG_COALESCE, UNNEST_TAG_MINMAX as TAG_MINMAX,
    UNNEST_TAG_PARAM as TAG_PARAM, UNNEST_TAG_PHV as TAG_PHV, UNNEST_TAG_SUBLINK as TAG_SUBLINK,
    UNNEST_TAG_SUBPLAN as TAG_SUBPLAN, UNNEST_TAG_VAR as TAG_VAR, cb_finish, lappend, list_concat, list_concat_copy,
    list_copy, list_first, list_len, list_make1, list_make2, list_nth, make_bool_const, mcxt_alloc, mutator_recurse,
    node_children, node_inspect, pg_copy, pull_var_clause, requests,
};
use crate::plan::unnest::host_plan::{root_info, throw_errdata};
use crate::plan::unnest::jsonb_seed::unnest_column_inner;
use crate::plan::unnest::plan::quals_in_order_inner;
use crate::plan::unnest::recordset::{recfn_values_inner, recfn_view};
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
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned};
use sift_plan_ir::unnest_late_records::ToExec;

fn to_exec(n: *mut PgNode, t: &mut ToExec) -> Result<*mut PgNode, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    let ni = node_inspect(n.cast_const().cast())?;
    if ni.tag == TAG_VAR {
        let v = pg_copy(n.cast_const().cast())?;
        let varno = ni.i32s[0] as u32;
        let lv = ni.i32s[2];
        t.foreign |= lv != 0 || (varno != t.fact && varno != t.elem);
        t.elem_read |= varno == t.elem;
        let mut mr = requests::EditNode::default();
        mr.i32s[0] = 1;
        if varno == t.elem {
            mr.u32s[1] = 1;
            mr.i32s[1] = INNER_VAR;
        }
        mr.i32s[4] = 1;
        mr.arg0 = v;
        mr.execute(36)?;
        return Ok(v);
    }
    t.foreign |= matches!(ni.tag, TAG_PARAM | TAG_SUBPLAN | TAG_SUBLINK | TAG_PHV | TAG_AGGREF);
    mutator_recurse(n.cast(), to_exec_mut_cb as *mut PgNode, ptr::from_mut(t).cast())
}

unsafe extern "C" fn to_exec_mut_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: `to_exec` passes `&mut ToExec` as `ctx` for the duration of `mutator_recurse`.
    unsafe { cb_finish(|| to_exec(n.cast(), &mut *ctx.cast::<ToExec>()).map(|p| p.cast()), n, st, err) }
}

unsafe fn reads_late(n: NodeOpt<'_>, p: &mut CAggPlan) -> Result<bool, SiftError> {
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
        let ni = node_inspect(n.as_ptr())?;
        if ni.tag == TAG_VAR {
            let relid = crate::plan::unnest::host::rel_paths(p.elem_rel.cast())?.i32s[0];
            return Ok(ni.i32s[0] == relid);
        }
        let kids = node_children(n.as_ptr())?;
        for item in crate::plan::unnest::host::list_ptrs(kids) {
            if reads_late(PgRef::from_raw(item), p)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub unsafe fn late_joined_inner(x: &CSiftAggExt) -> Result<bool, SiftError> {
    // SAFETY: caller provides a live `CSiftAggExt` pointer.
    unsafe {
        let mut conds = list_concat(list_copy(x.kexpr.cast_const().cast())?, x.resid.cast_const().cast())?;
        for d in 0..x.ndims as usize {
            conds = list_concat(conds, x.on[d].cast_const().cast())?;
            for k in 0..x.dim[d].nkeys {
                if sift_agg_late_key(x, &x.dim[d], k) {
                    return Ok(true);
                }
            }
        }
        let vars = pull_var_clause(conds, PVC_RECURSE_PLACEHOLDERS)?;
        for item in crate::plan::unnest::host::list_ptrs(vars) {
            let vn = node_inspect(item)?;
            let rc = &x.rcol[(vn.i32s[1] - 1) as usize];
            if sift_agg_late_col(x, rc.src, rc.slot) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

unsafe fn gate_node(p: &CAggPlan, n: NodeOpt<'_>) -> Result<(GateKind, *mut PgNode), SiftError> {
    let ni = node_inspect(n.as_ptr())?;
    // SAFETY: `p.root` and `ni.ptrs` are valid PG planner nodes.
    unsafe {
        if ni.tag == TAG_CASEEXPR {
            let lateral = requests::PlanAction { arg0: p.root.cast(), arg1: n.as_ptr(), ..Default::default() }
                .execute(33)?
                .u64s[0]
                != 0;
            let mut kids = ptr::null_mut();
            if !lateral {
                kids = lappend(kids, ni.ptrs[0].cast())?;
            }
            for i_item in list_iter_ptr::<PgNode>(ni.ptrs[1].cast()) {
                let w = node_inspect(i_item)?;
                if !lateral {
                    kids = lappend(kids, w.ptrs[0].cast())?;
                }
                kids = lappend(kids, w.ptrs[1].cast())?;
            }
            kids = lappend(kids, ni.ptrs[2].cast())?;
            return Ok((if lateral { GateKind::LateralCase } else { GateKind::Case }, kids));
        }
        if ni.tag == TAG_COALESCE
            || (ni.tag == TAG_BOOLEXPR
                && (ni.i32s[0] == crate::plan::abi::unnest::AND_EXPR
                    || ni.i32s[0] == crate::plan::abi::unnest::OR_EXPR))
        {
            return Ok((GateKind::FirstAlways, ni.ptrs[0].cast()));
        }
        if ni.tag == TAG_MINMAX {
            return Ok((GateKind::Opaque, ptr::null_mut()));
        }
        if ni.tag == TAG_ROWCOMPARE {
            return Ok((
                GateKind::RowCompare,
                list_concat_copy(PgRef::from_raw(ni.ptrs[0].cast_const().cast()), ni.ptrs[1].cast_const().cast())?,
            ));
        }
        if ni.tag == TAG_JSONEXPR {
            let mut kids = ptr::null_mut();
            for j in 0..5 {
                kids = lappend(kids, ni.ptrs[j].cast())?;
            }
            return Ok((GateKind::Json, kids));
        }
        Ok((GateKind::Other, node_children(n.as_ptr())?))
    }
}

struct PlanGates<'a>(&'a mut CAggPlan);
impl LateGateHost for PlanGates<'_> {
    type Err = SiftError;
    fn node(&mut self, n: u64) -> Result<GateNode, SiftError> {
        // SAFETY: `self.0` is a live `CAggPlan` and `n` is a PG node pointer from this walk.
        let (kind, kids) = unsafe { gate_node(self.0, PgRef::from_raw(crate::pg::node_ptr(n)))? };
        Ok(GateNode { kind, kids: super::host::list_ptrs(kids).map(|p| crate::pg::p2u(p)).collect() })
    }
    fn reads_late(&mut self, n: u64) -> Result<bool, SiftError> {
        // SAFETY: `self.0` is a live `CAggPlan` and `n` is a PG node pointer from this walk.
        unsafe { reads_late(PgRef::from_raw(crate::pg::node_ptr(n)), self.0) }
    }
    fn reads_foreign(&mut self, n: u64) -> Result<bool, SiftError> {
        let mut t = ToExec {
            fact: super::host::rel_paths(self.0.rel.cast())?.i32s[0] as u32,
            elem: super::host::rel_paths(self.0.elem_rel.cast())?.i32s[0] as u32,
            foreign: false,
            elem_read: false,
        };
        to_exec(crate::pg::node_ptr(n), &mut t)?;
        Ok(t.foreign)
    }
}

fn resolve_placeholders(p: &mut CAggPlan, n: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    if n.is_none() {
        return Ok(ptr::null_mut());
    }
    let out =
        requests::PlanAction { arg0: ptr::from_mut(p).cast(), arg1: n.as_ptr(), ..Default::default() }.execute(34)?;
    if out.u64s[0] == 0 {
        return Ok(n.as_ptr());
    }
    let mut sr = requests::PlanAction::default();
    sr.arg0 = out.arg2;
    Ok(sr.execute(35)?.arg0)
}

unsafe fn item_of(
    p: &mut CAggPlan,
    fact_id: u32,
    elem_id: u32,
    filter: NodeOpt<'_>,
    args: NodeOpt<'_>,
    ok: &mut bool,
) -> Result<*mut PgNode, SiftError> {
    let rf = resolve_placeholders(p, filter)?;
    let ra = resolve_placeholders(p, args)?;
    let mut tf = ToExec { fact: fact_id, elem: elem_id, foreign: false, elem_read: false };
    let mut ta = ToExec { fact: fact_id, elem: elem_id, foreign: false, elem_read: false };
    let f = to_exec(rf, &mut tf)?;
    let a = to_exec(ra, &mut ta)?;
    // SAFETY: `p` holds valid `xseed` and `elem_rel`; `rf` and `ra` are PG expr nodes.
    let (filter_late, args_late) =
        unsafe { (reads_late(PgRef::from_raw(rf), p)?, reads_late(PgRef::from_raw(ra), p)?) };
    if !tf.elem_read && !ta.elem_read {
        return Ok(ptr::null_mut());
    }
    if !tf.foreign && !ta.foreign {
        let fnode = if !f.is_null() { f } else { make_bool_const(true, false)? };
        return list_make2(fnode, a);
    }
    if !filter_late && !args_late {
        return Ok(ptr::null_mut());
    }
    let gates = if ta.foreign && args_late { gates_late(&mut PlanGates(p), ra as u64)? } else { false };
    if tf.foreign || gates {
        *ok = false;
        return Ok(ptr::null_mut());
    }
    if f.is_null() {
        return list_make1(make_bool_const(true, false)?);
    }
    if args_late { list_make1(f) } else { list_make2(f, ptr::null_mut()) }
}

fn has_late_column(e: &CSiftAggXElem) -> bool {
    (0..e.ncols).any(|c| elem_is_late(e, c))
}

pub unsafe fn late_probe_plan_inner(p: &mut CAggPlan, ok: &mut bool) -> Result<*mut PgNode, SiftError> {
    *ok = true;
    // SAFETY: caller provides a live `CAggPlan` with initialized `xseed`, `root`, `rel`, `out`.
    unsafe {
        if !has_late_column(&(*p.xseed).elem) {
            return Ok(ptr::null_mut());
        }
        if p.elem_rel.is_null() {
            return list_make1(list_make1(make_bool_const(true, false)?)?);
        }
        let fact_id = crate::plan::unnest::host::rel_paths(p.rel.cast())?.i32s[0] as u32;
        let elem_id = crate::plan::unnest::host::rel_paths(p.elem_rel.cast())?.i32s[0] as u32;
        let mut items = ptr::null_mut();
        let mut gr = requests::PlanAction::default();
        gr.arg0 = p.root.cast();
        let gexprs = gr.execute(23)?.arg0;
        for key in crate::plan::unnest::host::list_ptrs(gexprs) {
            let it = item_of(p, fact_id, elem_id, None, PgRef::from_raw(list_make1(key)?), ok)?;
            if !it.is_null() {
                items = lappend(items, it)?;
            }
        }
        let reltarget = crate::plan::unnest::host::rel_paths(p.out.cast())?.arg4;
        let mut tr = requests::PlanAction::default();
        tr.arg0 = reltarget;
        let exprs = tr.execute(38)?.arg0;
        let parse = root_info(PgRef::from_raw(p.root))?.arg0;
        let having_q = node_inspect(parse)?.ptrs[3];
        let mut hr = requests::PlanAction::default();
        hr.arg0 = having_q.cast();
        let having = hr.execute(39)?.arg0;
        let all_nodes = pull_var_clause(list_make2(exprs, having)?, PVC_INCLUDE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS)?;
        for n in crate::plan::unnest::host::list_ptrs(all_nodes) {
            let an = node_inspect(n)?;
            if an.tag != TAG_AGGREF {
                continue;
            }
            let mut args = ptr::null_mut();
            for j_item in list_iter_ptr::<PgNode>(an.ptrs[0].cast()) {
                let te = node_inspect(j_item)?;
                args = lappend(args, te.ptrs[0].cast())?;
            }
            let it = item_of(p, fact_id, elem_id, PgRef::from_raw(an.ptrs[1].cast()), PgRef::from_raw(args), ok)?;
            if !it.is_null() {
                items = lappend(items, it)?;
            }
        }
        Ok(items)
    }
}

pub fn late_where_plan_inner(p: &CAggPlan) -> Result<*mut PgNode, SiftError> {
    let fact = crate::plan::unnest::host::rel_paths(p.rel.cast())?.i32s[0] as u32;
    let elem_info = crate::plan::unnest::host::rel_paths(p.elem_rel.cast())?;
    let elem = elem_info.i32s[0] as u32;
    let mut t = ToExec { fact, elem, foreign: false, elem_read: false };
    let ordered = quals_in_order_inner(p.root, elem_info.arg3.cast())?;
    let mut wh = ptr::null_mut();
    for item in crate::plan::unnest::host::list_ptrs(ordered) {
        let ri = node_inspect(item)?;
        wh = lappend(wh, to_exec(ri.ptrs[0].cast(), &mut t)?)?;
    }
    if t.foreign {
        return Err(SiftError::invariant("the quals of the element the scan decides read the element alone"));
    }
    Ok(wh)
}

#[derive(Debug)]
struct LateItem {
    filter: *mut PgNode,
    raises: bool,
    args: Vec<*mut PgNode>,
}

#[derive(Debug)]
pub struct SiftAggLateProbe {
    items: Vec<LateItem>,
    rec: *const PgNode,
    member: *mut PgNode,
    r#where: *mut PgNode,
}

pub unsafe extern "C" fn sift_agg_late_probe_open(
    items: *const c_void,
    r#where: *const c_void,
    estate: *mut sift_abi::PgExecutorState,
    rec: *const c_void,
) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || unsafe {
        let mut er = requests::TupleExec::default();
        er.i32s[0] = 3;
        er.arg0 = estate.cast();
        let qcx = er.execute()?.arg0;
        let qcx_ref = McxtRef::from_raw(qcx.cast());
        qcx_ref.switch(|| -> Result<*mut c_void, SiftError> {
            let rv = recfn_view(PgRef::from_raw(rec.cast()))?;
            let mut sr = requests::TupleExec::default();
            sr.i32s[0] = 5;
            sr.arg0 = estate.cast();
            sr.arg1 = rv.desc.cast();
            let member = sr.execute()?.arg0.cast();
            let where_state = if !r#where.is_null() {
                let mut wr = requests::TupleExec::default();
                wr.i32s[0] = 6;
                wr.arg0 = r#where as *mut PgNode;
                wr.arg1 = estate.cast();
                wr.execute()?.arg0.cast()
            } else {
                ptr::null_mut()
            };
            let items_iter = crate::plan::unnest::host::list_ptrs(items.cast());
            let mut built = Vec::with_capacity(items_iter.len());
            for it in items_iter {
                let it_len = list_len(it)?;
                let args_node = if it_len == 2 { list_nth(it, 1)? } else { ptr::null_mut() };
                let mut qr = requests::TupleExec::default();
                qr.i32s[0] = 6;
                qr.arg0 = list_make1(list_first(it)?)?;
                qr.arg1 = estate.cast();
                let filter = qr.execute()?.arg0.cast();
                let args_iter = crate::plan::unnest::host::list_ptrs(args_node);
                let mut args = Vec::with_capacity(args_iter.len());
                for arg in args_iter {
                    let mut ar = requests::TupleExec::default();
                    ar.i32s[0] = 7;
                    ar.arg0 = arg;
                    ar.arg1 = estate.cast();
                    args.push(ar.execute()?.arg0.cast());
                }
                built.push(LateItem { filter, raises: it_len == 1, args });
            }
            let lp = SiftAggLateProbe { items: built, rec: rec.cast(), member, r#where: where_state };
            Ok(qcx_ref.own(lp)?.as_opaque())
        })
    })
}

unsafe fn set_member_slot(
    lp: &SiftAggLateProbe,
    econtext: Option<PgRef<'_, PgExprContext>>,
    k: u32,
) -> Result<(), SiftError> {
    // SAFETY: `lp.rec` and `lp.member` are valid PG handles; `k` is within the recfn batch.
    unsafe {
        let rv = recfn_view(PgRef::from_raw(lp.rec.cast()))?;
        let v = i32::from(*rv.r#fn >= SAGG_E_EACH);
        let i = k as usize;
        let mut r = requests::TupleExec::default();
        r.i32s[0] = 10;
        r.i32s[1] = v;
        r.i32s[2] = i32::from(crate::guard::opt_slice(*rv.val_null, i + 1)[i]);
        r.arg0 = lp.member.cast();
        r.arg1 = econtext.map_or(ptr::null_mut(), |e| e.as_ptr().cast());
        if v == 1 {
            r.u64s[0] = crate::guard::opt_slice(*rv.key, i + 1)[i];
        }
        r.u64s[1] = crate::guard::opt_slice(*rv.val, i + 1)[i];
        r.execute()?;
        Ok(())
    }
}

fn exec_qual(state: NodeOpt<'_>, econtext: Option<PgRef<'_, PgExprContext>>) -> Result<bool, SiftError> {
    let mut r = requests::TupleExec::default();
    r.i32s[0] = 8;
    r.arg0 = state.as_ptr();
    r.arg1 = econtext.map_or(ptr::null_mut(), |e| e.as_ptr().cast());
    Ok(r.execute()?.u64s[0] != 0)
}

pub unsafe fn late_probe_check_inner(
    lp_ptr: NodeOpt<'_>,
    econtext: Option<PgRef<'_, PgExprContext>>,
    k: u32,
    err: NodeOpt<'_>,
) -> Result<(), SiftError> {
    // SAFETY: `lp_ptr` was returned by `sift_agg_late_probe_open` and lives for this call.
    unsafe {
        let mut owned = PgOwned::<SiftAggLateProbe>::from_opaque(lp_ptr.as_ptr().cast())?;
        let lp = owned.get().ok_or_else(|| SiftError::invariant("late probe already dropped"))?;
        set_member_slot(lp, econtext, k)?;
        for li in &lp.items {
            if !exec_qual(PgRef::from_raw(li.filter.cast()), econtext)? {
                continue;
            }
            if li.raises {
                throw_errdata(err)?;
            }
            for &arg in &li.args {
                let mut er = requests::TupleExec::default();
                er.i32s[0] = 9;
                er.arg0 = arg;
                er.arg1 = econtext.map_or(ptr::null_mut(), |e| e.as_ptr().cast());
                er.execute()?;
            }
        }
        Ok(())
    }
}

pub unsafe extern "C" fn sift_agg_late_keep(
    lp_ptr: *mut c_void,
    ee: *mut c_void,
    rec: *mut c_void,
    econtext: *mut PgExprContext,
    cx: *mut sift_abi::HostMemCtx,
    ev: *mut CSiftVec,
    nel: u32,
    late_out: *mut *mut *mut c_void,
) -> *mut u64 {
    pg_call_ret(ptr::null_mut(), || unsafe {
        let econtext = PgRef::from_raw(econtext);
        let mut owned_lp =
            if lp_ptr.is_null() { None } else { Some(PgOwned::<SiftAggLateProbe>::from_opaque(lp_ptr)?) };
        let lp = owned_lp.as_mut().and_then(PgOwned::get);
        let has_where = lp.as_ref().is_some_and(|l| !l.r#where.is_null());
        let late_arr = if !rec.is_null() {
            mcxt_alloc(None, (nel.max(1) as usize) * size_of::<*mut PgNode>(), true)?.cast::<*mut PgNode>()
        } else {
            ptr::null_mut()
        };
        *late_out = late_arr.cast();
        if has_where {
            recfn_values_inner(
                PgRef::from_raw(rec.cast()),
                None,
                sift_pg_base::pg::McxtRef::from_raw(cx),
                ev,
                crate::guard::opt_slice_mut(late_arr, nel as usize),
            )?;
        }
        let mut keep: *mut u64 = ptr::null_mut();
        if (!ee.is_null() || has_where) && nel > 0 {
            keep = mcxt_alloc(None, (nel.div_ceil(64) as usize + 1) * size_of::<u64>(), true)?.cast();
            if !ee.is_null() {
                elem_eval_inner(ee.cast(), ev, 0, nel, ptr::null(), keep)?;
            } else if let Some(l) = lp.as_deref() {
                let words = crate::guard::opt_slice_mut(keep, nel.div_ceil(64) as usize);
                for k in 0..nel {
                    set_member_slot(l, econtext, k)?;
                    if exec_qual(PgRef::from_raw(l.r#where.cast()), econtext)? {
                        words[(k >> 6) as usize] |= 1u64 << (k & 63);
                    }
                }
            }
        }
        if !has_where {
            if !rec.is_null() {
                recfn_values_inner(
                    PgRef::from_raw(rec.cast()),
                    (!keep.is_null()).then(|| crate::guard::opt_slice(keep, nel.div_ceil(64) as usize)),
                    sift_pg_base::pg::McxtRef::from_raw(cx),
                    ev,
                    crate::guard::opt_slice_mut(late_arr, nel as usize),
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
                    if exec_qual(PgRef::from_raw(l.r#where.cast()), econtext)? {
                        words[(k >> 6) as usize] |= 1u64 << (k & 63);
                    } else {
                        words[(k >> 6) as usize] &= !(1u64 << (k & 63));
                        *slot = ptr::null_mut();
                    }
                }
            }
        }
        Ok(keep)
    })
}
