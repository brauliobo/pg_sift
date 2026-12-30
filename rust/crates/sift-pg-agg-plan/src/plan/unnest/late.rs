use crate::hooks::sift_agg_elem_late;
use crate::hooks::{sift_agg_late_col, sift_agg_late_key};
use crate::plan::abi::unnest::{
    INNER_VAR, PVC_INCLUDE_AGGREGATES, PVC_RECURSE_PLACEHOLDERS, SAGG_SRC_ELEM,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::SAGG_E_EACH;
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    TAG_JSONEXPR, TAG_ROWCOMPARE, UNNEST_TAG_AGGREF as TAG_AGGREF,
    UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR, UNNEST_TAG_CASEEXPR as TAG_CASEEXPR,
    UNNEST_TAG_COALESCE as TAG_COALESCE, UNNEST_TAG_MINMAX as TAG_MINMAX,
    UNNEST_TAG_PARAM as TAG_PARAM, UNNEST_TAG_PHV as TAG_PHV, UNNEST_TAG_SUBLINK as TAG_SUBLINK,
    UNNEST_TAG_SUBPLAN as TAG_SUBPLAN, UNNEST_TAG_VAR as TAG_VAR, cb_finish, lappend, list_concat,
    list_concat_copy, list_copy, list_first, list_len, list_make1, list_make2, list_nth,
    make_bool_const, mcxt_alloc, mutator_recurse, node_children, node_inspect, pg_copy,
    pull_var_clause,
};
use crate::plan::unnest::host_plan::{agg_plan_view, rel_info, root_info, throw_errdata};
use crate::plan::unnest::jsonb_seed::unnest_column_inner;
use crate::plan::unnest::late_gates::sift_rs_late_gates;
use crate::plan::unnest::plan::quals_in_order_inner;
use crate::plan::unnest::recordset::{recfn_values_inner, recfn_view};
use crate::plan::unnest::test_eval::elem_eval_inner;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{PgExprContext, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggXElem};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::vector::CSiftVec;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::error;
const GATE_OTHER: u64 = 0;
const GATE_LATERAL_CASE: u64 = 1;
const GATE_CASE: u64 = 2;
const GATE_FIRST_ALWAYS: u64 = 3;
const GATE_OPAQUE: u64 = 4;
const GATE_ROW_COMPARE: u64 = 5;
const GATE_JSON: u64 = 6;
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
enum LateGateOp {
    Node = 0,
    ReadsLate = 1,
    ReadsForeign = 2,
}
#[repr(C)]
struct ToExec {
    fact: u32,
    elem: u32,
    foreign: bool,
    elem_read: bool,
}
unsafe extern "C" fn to_exec_mut_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    sift_pg_base::ffi_catch_or!(core::ptr::null_mut(), {
        unsafe {
            let res = (|| -> Result<*mut sift_abi::PgNode, SiftError> {
                if n.is_null() {
                    return Ok(ptr::null_mut());
                }
                let t = &mut *ctx.cast::<ToExec>();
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
                t.foreign |= matches!(
                    ni.tag,
                    TAG_PARAM | TAG_SUBPLAN | TAG_SUBLINK | TAG_PHV | TAG_AGGREF
                );
                mutator_recurse(
                    n.cast(),
                    to_exec_mut_cb as *mut sift_abi::PgNode,
                    ctx.cast(),
                )
            })();
            cb_finish((res).map(|p| p.cast()), n, st, err)
        }
    })
}
fn to_exec(n: *mut sift_abi::PgNode, t: &mut ToExec) -> Result<*mut sift_abi::PgNode, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let out = unsafe { to_exec_mut_cb(n.cast(), ptr::from_mut(t).cast(), &mut st, &mut eb) };
    error::check_status(st, &eb)?;
    Ok(out.cast())
}
fn reads_late(n: *mut sift_abi::PgNode, p: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let mut col = CSiftAggCol::default();
    let pv = agg_plan_view(p.cast());
    unsafe {
        if unnest_column_inner(p.cast(), n.cast_const().cast(), &mut col)?
            && col.src == SAGG_SRC_ELEM
        {
            return Ok(sift_agg_elem_late(&(*(*pv.xseed)).elem, col.slot));
        }
        let ni = node_inspect(n)?;
        if ni.tag == TAG_VAR {
            let relid = crate::plan::unnest::host::rel_paths((*pv.elem_rel).cast())?.i32s[0];
            return Ok(ni.i32s[0] == relid);
        }
        let kids = node_children(n)?;
        for item in crate::plan::unnest::host::list_ptrs(kids) {
            if reads_late(item, p)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub unsafe fn late_joined_inner(x_ptr: *const CSiftAggExt) -> Result<bool, SiftError> {
    unsafe {
        let x = &*x_ptr;
        let mut conds = list_concat(
            list_copy(x.kexpr.cast_const().cast())?,
            x.resid.cast_const().cast(),
        )?;
        for d in 0..x.ndims as usize {
            conds = list_concat(conds, x.on[d].cast_const().cast())?;
            for k in 0..x.dim[d].nkeys {
                if sift_agg_late_key(x_ptr, &x.dim[d], k) {
                    return Ok(true);
                }
            }
        }
        let vars = pull_var_clause(conds, PVC_RECURSE_PLACEHOLDERS)?;
        for item in crate::plan::unnest::host::list_ptrs(vars) {
            let vn = node_inspect(item)?;
            let rc = &x.rcol[(vn.i32s[1] - 1) as usize];
            if sift_agg_late_col(x_ptr, rc.src, rc.slot) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
unsafe fn gate_node(
    p: *mut sift_abi::PgNode,
    n: *mut sift_abi::PgNode,
) -> Result<(u64, *mut sift_abi::PgNode), SiftError> {
    let pv = agg_plan_view(p.cast());
    let ni = node_inspect(n)?;
    unsafe {
        if ni.tag == TAG_CASEEXPR {
            let lateral = requests::PlanAction {
                arg0: (*pv.root).cast(),
                arg1: n,
                ..Default::default()
            }
            .execute(33)?
            .u64s[0]
                != 0;
            let mut kids = ptr::null_mut();
            if !lateral {
                kids = lappend(kids, ni.ptrs[0].cast())?;
            }
            for i_item in list_iter_ptr::<sift_abi::PgNode>(ni.ptrs[1].cast()) {
                let w = node_inspect(i_item)?;
                if !lateral {
                    kids = lappend(kids, w.ptrs[0].cast())?;
                }
                kids = lappend(kids, w.ptrs[1].cast())?;
            }
            kids = lappend(kids, ni.ptrs[2].cast())?;
            return Ok((
                if lateral {
                    GATE_LATERAL_CASE
                } else {
                    GATE_CASE
                },
                kids,
            ));
        }
        if ni.tag == TAG_COALESCE
            || (ni.tag == TAG_BOOLEXPR
                && (ni.i32s[0] == crate::plan::abi::unnest::AND_EXPR
                    || ni.i32s[0] == crate::plan::abi::unnest::OR_EXPR))
        {
            return Ok((GATE_FIRST_ALWAYS, ni.ptrs[0].cast()));
        }
        if ni.tag == TAG_MINMAX {
            return Ok((GATE_OPAQUE, ptr::null_mut()));
        }
        if ni.tag == TAG_ROWCOMPARE {
            return Ok((
                GATE_ROW_COMPARE,
                list_concat_copy(
                    ni.ptrs[0].cast_const().cast(),
                    ni.ptrs[1].cast_const().cast(),
                )?,
            ));
        }
        if ni.tag == TAG_JSONEXPR {
            let mut kids = ptr::null_mut();
            for j in 0..5 {
                kids = lappend(kids, ni.ptrs[j].cast())?;
            }
            return Ok((GATE_JSON, kids));
        }
        Ok((GATE_OTHER, node_children(n)?))
    }
}
unsafe fn late_gate_cb(
    ctx: *mut sift_abi::PgNode,
    op: u32,
    a: u64,
    _b: u64,
    _i: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let p = ctx;
        let n = crate::pg::node_ptr(a);
        unsafe {
            if op == LateGateOp::Node as u32 {
                let (kind, kids) = gate_node(p, n)?;
                let len = list_len(kids)?;
                let ptrs = mcxt_alloc(
                    ptr::null_mut(),
                    (len.max(1) as usize) * size_of::<*mut sift_abi::PgNode>(),
                    false,
                )?
                .cast::<*mut sift_abi::PgNode>();
                for (i, kid) in crate::plan::unnest::host::list_ptrs(kids).enumerate() {
                    *ptrs.add(i) = kid;
                }
                *out = kind;
                *out.add(1) = (ptrs.cast::<c_void>()) as usize as u64;
                *out.add(2) = len as u64;
            } else if op == LateGateOp::ReadsLate as u32 {
                *out = u64::from(reads_late(n, p)?);
            } else if op == LateGateOp::ReadsForeign as u32 {
                let pv = agg_plan_view(p.cast());
                let fact = crate::plan::unnest::host::rel_paths(*pv.rel)?.i32s[0] as u32;
                let elem =
                    crate::plan::unnest::host::rel_paths((*pv.elem_rel).cast())?.i32s[0] as u32;
                let mut t = ToExec {
                    fact,
                    elem,
                    foreign: false,
                    elem_read: false,
                };
                let _ = to_exec(n, &mut t)?;
                *out = u64::from(t.foreign);
            }
            Ok(())
        }
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
fn resolve_placeholders(
    p: *mut sift_abi::PgNode,
    n: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    let out = requests::PlanAction {
        arg0: p,
        arg1: n,
        ..Default::default()
    }
    .execute(34)?;
    if out.u64s[0] == 0 {
        return Ok(n);
    }
    let mut sr = requests::PlanAction::default();
    sr.arg0 = out.arg2;
    Ok(sr.execute(35)?.arg0)
}
fn item_of(
    p: *mut sift_abi::PgNode,
    fact_id: u32,
    elem_id: u32,
    filter: *mut sift_abi::PgNode,
    args: *mut sift_abi::PgNode,
    ok: &mut bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let rf = resolve_placeholders(p, filter)?;
    let ra = resolve_placeholders(p, args)?;
    let mut tf = ToExec {
        fact: fact_id,
        elem: elem_id,
        foreign: false,
        elem_read: false,
    };
    let mut ta = ToExec {
        fact: fact_id,
        elem: elem_id,
        foreign: false,
        elem_read: false,
    };
    let f = to_exec(rf, &mut tf)?;
    let a = to_exec(ra, &mut ta)?;
    let filter_late = reads_late(rf, p)?;
    let args_late = reads_late(ra, p)?;
    if !tf.elem_read && !ta.elem_read {
        return Ok(ptr::null_mut());
    }
    if !tf.foreign && !ta.foreign {
        let fnode = if !f.is_null() {
            f
        } else {
            make_bool_const(true, false)?
        };
        return list_make2(fnode, a);
    }
    if !filter_late && !args_late {
        return Ok(ptr::null_mut());
    }
    let gates = if ta.foreign && args_late {
        let mut g = false;
        unsafe { sift_rs_late_gates(ra, p, late_gate_cb, &mut g) }?;
        g
    } else {
        false
    };
    if tf.foreign || gates {
        *ok = false;
        return Ok(ptr::null_mut());
    }
    if f.is_null() {
        return list_make1(make_bool_const(true, false)?);
    }
    if args_late {
        list_make1(f)
    } else {
        list_make2(f, ptr::null_mut())
    }
}
fn has_late_column(e: &CSiftAggXElem) -> bool {
    for c in 0..e.ncols {
        if unsafe { sift_agg_elem_late(e, c) } {
            return true;
        }
    }
    false
}
pub unsafe fn late_probe_plan_inner(
    p: *mut sift_abi::PgNode,
    ok: &mut bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    *ok = true;
    let pv = agg_plan_view(p.cast());
    unsafe {
        if !has_late_column(&(*(*pv.xseed)).elem) {
            return Ok(ptr::null_mut());
        }
        if (*pv.elem_rel).is_null() {
            return list_make1(list_make1(make_bool_const(true, false)?)?);
        }
        let fact_id = crate::plan::unnest::host::rel_paths(*pv.rel)?.i32s[0] as u32;
        let elem_id = crate::plan::unnest::host::rel_paths((*pv.elem_rel).cast())?.i32s[0] as u32;
        let mut items = ptr::null_mut();
        let mut gr = requests::PlanAction::default();
        gr.arg0 = (*pv.root).cast();
        let gexprs = gr.execute(23)?.arg0;
        for key in crate::plan::unnest::host::list_ptrs(gexprs) {
            let it = item_of(p, fact_id, elem_id, ptr::null_mut(), list_make1(key)?, ok)?;
            if !it.is_null() {
                items = lappend(items, it)?;
            }
        }
        let reltarget = rel_info((*pv.out).cast())?.arg4;
        let mut tr = requests::PlanAction::default();
        tr.arg0 = reltarget;
        let exprs = tr.execute(38)?.arg0;
        let parse = root_info(*pv.root)?.arg0;
        let having_q = node_inspect(parse)?.ptrs[3];
        let mut hr = requests::PlanAction::default();
        hr.arg0 = having_q.cast();
        let having = hr.execute(39)?.arg0;
        let all_nodes = pull_var_clause(
            list_make2(exprs, having)?,
            PVC_INCLUDE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS,
        )?;
        for n in crate::plan::unnest::host::list_ptrs(all_nodes) {
            let an = node_inspect(n)?;
            if an.tag != TAG_AGGREF {
                continue;
            }
            let mut args = ptr::null_mut();
            for j_item in list_iter_ptr::<sift_abi::PgNode>(an.ptrs[0].cast()) {
                let te = node_inspect(j_item)?;
                args = lappend(args, te.ptrs[0].cast())?;
            }
            let it = item_of(p, fact_id, elem_id, an.ptrs[1].cast(), args, ok)?;
            if !it.is_null() {
                items = lappend(items, it)?;
            }
        }
        Ok(items)
    }
}
pub unsafe fn late_where_plan_inner(
    p: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let pv = agg_plan_view(p.cast());
    unsafe {
        let fact = crate::plan::unnest::host::rel_paths(*pv.rel)?.i32s[0] as u32;
        let elem_info = crate::plan::unnest::host::rel_paths((*pv.elem_rel).cast())?;
        let elem = elem_info.i32s[0] as u32;
        let mut t = ToExec {
            fact,
            elem,
            foreign: false,
            elem_read: false,
        };
        let ordered = quals_in_order_inner(*pv.root, elem_info.arg3.cast())?;
        let mut wh = ptr::null_mut();
        for item in crate::plan::unnest::host::list_ptrs(ordered) {
            let ri = node_inspect(item)?;
            wh = lappend(wh, to_exec(ri.ptrs[0].cast(), &mut t)?)?;
        }
        if t.foreign {
            return Err(SiftError::invariant(
                "the quals of the element the scan decides read the element alone",
            ));
        }
        Ok(wh)
    }
}
#[repr(C)]
struct LateItem {
    filter: *mut c_void,
    raises: bool,
    nargs: c_int,
    args: *mut *mut c_void,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftAggLateProbe {
    nitems: c_int,
    item: *mut LateItem,
    rec: *const c_void,
    member: *mut c_void,
    r#where: *mut c_void,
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
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(qcx.cast());
        let res = (|| -> Result<*mut sift_abi::PgNode, SiftError> {
            let lp = mcxt_alloc(ptr::null_mut(), size_of::<SiftAggLateProbe>(), true)?
                .cast::<SiftAggLateProbe>();
            let rv = recfn_view(rec.cast())?;
            (*lp).rec = rec;
            let mut sr = requests::TupleExec::default();
            sr.i32s[0] = 5;
            sr.arg0 = estate.cast();
            sr.arg1 = rv.desc.cast();
            (*lp).member = sr.execute()?.arg0.cast();
            if !r#where.is_null() {
                let mut wr = requests::TupleExec::default();
                wr.i32s[0] = 6;
                wr.arg0 = r#where as *mut sift_abi::PgNode;
                wr.arg1 = estate.cast();
                (*lp).r#where = wr.execute()?.arg0.cast();
            }
            let items_iter = crate::plan::unnest::host::list_ptrs(items.cast());
            let nitems = items_iter.len() as c_int;
            (*lp).nitems = nitems;
            (*lp).item = mcxt_alloc(
                ptr::null_mut(),
                (nitems.max(1) as usize) * size_of::<LateItem>(),
                true,
            )?
            .cast();
            for (i, it) in items_iter.enumerate() {
                let it_len = list_len(it)?;
                let li = &mut *(*lp).item.add(i);
                let args = if it_len == 2 {
                    list_nth(it, 1)?
                } else {
                    ptr::null_mut()
                };
                let mut qr = requests::TupleExec::default();
                qr.i32s[0] = 6;
                qr.arg0 = list_make1(list_first(it)?)?;
                qr.arg1 = estate.cast();
                li.filter = qr.execute()?.arg0.cast();
                li.raises = it_len == 1;
                let args_iter = crate::plan::unnest::host::list_ptrs(args);
                li.nargs = args_iter.len() as c_int;
                li.args = mcxt_alloc(
                    ptr::null_mut(),
                    (li.nargs.max(1) as usize) * size_of::<*mut sift_abi::PgNode>(),
                    true,
                )?
                .cast();
                for (a, arg) in args_iter.enumerate() {
                    let mut ar = requests::TupleExec::default();
                    ar.i32s[0] = 7;
                    ar.arg0 = arg;
                    ar.arg1 = estate.cast();
                    *li.args.add(a) = ar.execute()?.arg0.cast();
                }
            }
            Ok(lp.cast())
        })();
        drop(_old_mcxt);
        (res).map(|p| p.cast())
    })
}
unsafe fn set_member_slot(
    lp: &SiftAggLateProbe,
    econtext: *mut PgExprContext,
    k: u32,
) -> Result<(), SiftError> {
    unsafe {
        let rv = recfn_view(lp.rec.cast())?;
        let v = i32::from(*rv.r#fn >= SAGG_E_EACH);
        let mut r = requests::TupleExec::default();
        r.i32s[0] = 10;
        r.i32s[1] = v;
        r.i32s[2] = i32::from(*(*rv.val_null).add(k as usize));
        r.arg0 = lp.member.cast();
        r.arg1 = econtext.cast();
        if v == 1 {
            r.u64s[0] = *(*rv.key).add(k as usize);
        }
        r.u64s[1] = *(*rv.val).add(k as usize);
        r.execute()?;
        Ok(())
    }
}
fn exec_qual(
    state: *mut sift_abi::PgNode,
    econtext: *mut PgExprContext,
) -> Result<bool, SiftError> {
    let mut r = requests::TupleExec::default();
    r.i32s[0] = 8;
    r.arg0 = state;
    r.arg1 = econtext.cast();
    Ok(r.execute()?.u64s[0] != 0)
}
pub unsafe fn late_probe_check_inner(
    lp_ptr: *mut sift_abi::PgNode,
    econtext: *mut PgExprContext,
    k: u32,
    err: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    unsafe {
        let lp = &*lp_ptr.cast::<SiftAggLateProbe>();
        set_member_slot(lp, econtext, k)?;
        for li in sift_pg_base::guard::opt_slice(lp.item, lp.nitems.max(0) as usize) {
            if !exec_qual(li.filter.cast(), econtext)? {
                continue;
            }
            if li.raises {
                throw_errdata(err)?;
            }
            for a in 0..li.nargs as usize {
                let mut er = requests::TupleExec::default();
                er.i32s[0] = 9;
                er.arg0 = (*li.args.add(a)).cast();
                er.arg1 = econtext.cast();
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
        let lp = if lp_ptr.is_null() {
            None
        } else {
            Some(&*lp_ptr.cast::<SiftAggLateProbe>())
        };
        let has_where = lp.is_some_and(|l| !l.r#where.is_null());
        let late_arr = if !rec.is_null() {
            mcxt_alloc(
                ptr::null_mut(),
                (nel.max(1) as usize) * size_of::<*mut sift_abi::PgNode>(),
                true,
            )?
            .cast::<*mut sift_abi::PgNode>()
        } else {
            ptr::null_mut()
        };
        *late_out = late_arr.cast();
        if has_where {
            recfn_values_inner(rec.cast(), ptr::null(), cx, ev, nel, late_arr)?;
        }
        let mut keep: *mut u64 = ptr::null_mut();
        if (!ee.is_null() || has_where) && nel > 0 {
            keep = mcxt_alloc(
                ptr::null_mut(),
                (nel.div_ceil(64) as usize + 1) * size_of::<u64>(),
                true,
            )?
            .cast();
            if !ee.is_null() {
                elem_eval_inner(ee.cast(), ev, 0, nel, ptr::null(), keep)?;
            } else if let Some(l) = lp {
                for k in 0..nel {
                    set_member_slot(l, econtext, k)?;
                    if exec_qual(l.r#where.cast(), econtext)? {
                        *keep.add((k >> 6) as usize) |= 1u64 << (k & 63);
                    }
                }
            }
        }
        if !has_where {
            if !rec.is_null() {
                recfn_values_inner(rec.cast(), keep, cx, ev, nel, late_arr)?;
            }
            return Ok(keep);
        }
        if let Some(l) = lp
            && !ee.is_null()
        {
            for k in 0..nel {
                if !(*late_arr.add(k as usize)).is_null() {
                    set_member_slot(l, econtext, k)?;
                    if exec_qual(l.r#where.cast(), econtext)? {
                        *keep.add((k >> 6) as usize) |= 1u64 << (k & 63);
                    } else {
                        *keep.add((k >> 6) as usize) &= !(1u64 << (k & 63));
                        *late_arr.add(k as usize) = ptr::null_mut();
                    }
                }
            }
        }
        Ok(keep)
    })
}
