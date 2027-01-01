use crate::ile::safety::node_quiet_impl;
use crate::pg::NodeOpt;
use crate::plan::abi::unnest::{
    CSiftTwoDeadLookup, CSiftTwoDeadLookupPlan, F_JSONB_BUILD_OBJECT_ANY, INDEX_VAR, INNER_VAR, IS_NOT_NULL, IS_NULL,
    JOIN_INNER, LIMIT_OPTION_COUNT, OUTER_VAR, PARAM_EXEC, PARAM_EXTERN, SIFT_AGG_ELEM_VATT, SIFT_STAR_MAX_PAY,
};
use crate::plan::common::pg_call;
use crate::plan::fuse::exec_safety::lookup_skip_unsafe;
use crate::plan::host::unnest::node_inspect_hint;
use crate::plan::pb::card::const_array_len_rs;
use crate::plan::unnest::cells::two_dead::coll_det;
use crate::plan::unnest::host::{
    SiftUnPgNode, TAG_ALTSUBPLAN, TAG_CASEEXPR, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_SAOP,
    TAG_SUBPLAN, TAG_VAR, cb_finish, get_tle_by_resno, lappend, lappend_int, list_first, list_len, list_member,
    list_nth, list_ptrs, mutator_recurse, node_children, node_inspect, pg_copy, strip_relabel, text_bytes_equal,
};
use crate::plan::unnest::{NodeList, PlanResult};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftAggScanSrc;
use sift_abi::pg::{BPCHAROID, BTEQUAL_STRATEGY_NUMBER, INT8OID, TEXTOID, VARCHAROID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::unnest::dead::{BindDeadLookupAttnumsArgs, bind_dead_lookup_attnums, jexpr_injective_col_ok};
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggXDim, SIFT_AGG_XELEM_COLS, SIFT_STAR_MAX_KEYS};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::PlanState;

fn target_var(tlist: NodeList<'_>, slot: i32) -> PlanResult<Option<SiftUnPgNode>> {
    let te = get_tle_by_resno(unsafe { PgRef::from_raw(tlist.as_ptr().cast()) }, slot)?;
    if te.is_none() {
        return Ok(None);
    }
    let entry = node_inspect(te)?;
    let e = strip_relabel(entry.child(0))?;
    let en = node_inspect(e)?;
    Ok((en.tag == TAG_VAR).then_some(en))
}

fn lookup_var(path: &[SiftUnPgNode], mut slot: i32) -> PlanResult<Option<SiftUnPgNode>> {
    let Some((target, ancestors)) = path.split_last() else { return Ok(None) };
    for plan in ancestors {
        let Some(v) = target_var(unsafe { PgListRef::from_raw(plan.ptrs[0].cast()) }, slot)? else { return Ok(None) };
        let expected = match plan.i32s[0] {
            8 => plan.i32s[1],
            10 => INDEX_VAR,
            _ => OUTER_VAR,
        };
        if v.i32s[0] != expected {
            return Ok(None);
        }
        slot = v.i32s[1];
    }
    let var = target_var(unsafe { PgListRef::from_raw(target.ptrs[0].cast()) }, slot)?;
    if target.i32s[0] == 3
        && let Some(v) = &var
        && v.i32s[0] == INDEX_VAR
    {
        return target_var(unsafe { PgListRef::from_raw(target.ptrs[3].cast()) }, v.i32s[1]);
    }
    Ok(var)
}
fn resolve_ios_vars_node<'un>(node: NodeOpt<'un>, ctx: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    if node.is_none() {
        return Ok(None);
    }
    let ni = node_inspect(node)?;
    if ni.tag == TAG_VAR {
        if ni.i32s[0] == INDEX_VAR && ni.i32s[2] == 0 {
            let te = get_tle_by_resno(ctx, ni.i32s[1])?;
            if te.is_some() {
                return pg_copy(unsafe { PgRef::from_raw(node_inspect(te)?.ptrs[0].cast()) });
            }
        }
        return pg_copy(node);
    }
    mutator_recurse(node.as_ptr().cast(), resolve_ios_vars_cb, ctx.as_ptr().cast())
        .map(|p| unsafe { PgRef::from_raw(p) })
}
unsafe extern "C" fn resolve_ios_vars_cb(
    node: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        cb_finish(
            || {
                resolve_ios_vars_node(PgRef::from_raw(node.cast()), PgRef::from_raw(ctx.cast()))
                    .map(|p| p.as_ptr().cast())
            },
            node.cast(),
            PgRef::from_raw(st),
            PgRef::from_raw(err),
        )
    }
}
fn resolve_ios_vars<'un>(qual: NodeList<'un>, indextlist: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    resolve_ios_vars_node(unsafe { PgRef::from_raw(qual.as_ptr().cast()) }, indextlist)
}
fn foreign_qual(expr: NodeOpt<'_>, rel: u32) -> PlanResult<bool> {
    if expr.is_none() {
        return Ok(false);
    }
    let ni = node_inspect(expr)?;
    if ni.tag == TAG_VAR {
        return Ok(ni.i32s[0] as u32 != rel || ni.i32s[2] != 0);
    }
    if matches!(ni.tag, TAG_PARAM | TAG_SUBPLAN | TAG_ALTSUBPLAN) {
        return Ok(true);
    }
    let kids = node_children(expr)?.as_ptr();
    for item in list_ptrs(kids.cast()) {
        if foreign_qual(unsafe { PgRef::from_raw(item.cast()) }, rel)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn collect_static_qual(out: &mut CSiftTwoDeadLookupPlan, qual: NodeList<'_>, rti: u32) -> PlanResult<bool> {
    if foreign_qual(unsafe { PgRef::from_raw(qual.as_ptr().cast()) }, rti)?
        || !node_quiet_impl(crate::pg::planner_node(&qual.as_ptr().cast()))?
    {
        return Ok(false);
    }
    let copy = pg_copy(unsafe { PgRef::from_raw(qual.as_ptr().cast()) })?.as_ptr();
    crate::plan::host::pg::ast_change_vars(copy, u64::from(rti), 1, 0)?;
    crate::plan::host::pg::ast_fix_ops(copy)?;
    if !list_member(unsafe { PgRef::from_raw(out.static_quals.cast()) }, unsafe { PgRef::from_raw(copy) })? {
        out.static_quals = lappend(out.static_quals.cast(), copy)?.cast();
    }
    Ok(true)
}
fn key_param(
    nest_params: NodeOpt<'_>,
    expr: NodeOpt<'_>,
) -> PlanResult<Option<crate::plan::unnest::host::SiftUnPgNode>> {
    if nest_params.is_none() {
        return Ok(None);
    }
    let p = node_inspect(strip_relabel(expr)?)?;
    if p.tag != TAG_PARAM || p.i32s[0] != PARAM_EXEC {
        return Ok(None);
    }
    for item in list_ptrs(nest_params.as_ptr().cast()) {
        let nlp = node_inspect(unsafe { PgRef::from_raw(item) })?;
        if nlp.i32s[0] == p.i32s[1] {
            return Ok(Some(nlp));
        }
    }
    Ok(None)
}
fn collect_key_qual(
    out: &mut CSiftTwoDeadLookupPlan,
    path: &[SiftUnPgNode],
    qual: NodeOpt<'_>,
    rti: u32,
) -> PlanResult<bool> {
    let op = node_inspect(qual)?;
    if op.tag != TAG_OPEXPR || list_len(op.child(0))? != 2 || !coll_det(op.u32s[3])? {
        return Ok(false);
    }
    let Some(join) = path.last() else { return Ok(false) };
    let nest_params = join.ptrs[2];
    let root_tlist = path[0].ptrs[0];
    let (left, right) = crate::plan::unnest::host::list_pair(op.child(0))?;
    for (a, b) in [(left, right), (right, left)] {
        let v = node_inspect(strip_relabel(unsafe { PgRef::from_raw(a.as_ptr().cast()) })?)?;
        let Some(nlp) = key_param(unsafe { PgRef::from_raw(nest_params.cast_const().cast()) }, unsafe {
            PgRef::from_raw(b.as_ptr().cast())
        })?
        else {
            continue;
        };
        let pval = node_inspect(nlp.child(0))?;
        let eq_opr = crate::plan::host::pg::type_cache(u64::from(v.u32s[0]), 1)?.eq as u32;
        if v.tag != TAG_VAR
            || v.i32s[0] as u32 != rti
            || v.i32s[1] <= 0
            || op.u32s[3] != v.u32s[1]
            || pval.u32s[0] != v.u32s[0]
            || op.u32s[0] != eq_opr
        {
            continue;
        }
        for item in list_ptrs(root_tlist.cast()) {
            let te = node_inspect(unsafe { PgRef::from_raw(item) })?;
            let Some(key) = lookup_var(path, te.i32s[0])? else {
                continue;
            };
            if key.i32s[0] != OUTER_VAR || key.i32s[1] != pval.i32s[1] {
                continue;
            }
            for k in 0..SIFT_STAR_MAX_KEYS {
                if i32::from(out.key_slot[k]) == te.i32s[0] || out.key_slot[k] == 0 {
                    if out.key_attnum[k] != 0 && i32::from(out.key_attnum[k]) != v.i32s[1] {
                        return Ok(false);
                    }
                    out.key_slot[k] = te.i32s[0] as i16;
                    out.key_attnum[k] = v.i32s[1] as i16;
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}
fn inspect_dead_dim_plan(
    dim_ps: PgRef<'_, PlanState>,
    fact: Option<PgRef<'_, SiftAggScanSrc>>,
    out: &mut CSiftTwoDeadLookupPlan,
) -> PlanResult<bool> {
    *out = CSiftTwoDeadLookupPlan {
        lookup_relid: 0,
        out_attnum: [0; SIFT_STAR_MAX_PAY],
        key_attnum: [0; SIFT_STAR_MAX_KEYS],
        out_slot: [0; SIFT_STAR_MAX_PAY],
        key_slot: [0; SIFT_STAR_MAX_KEYS],
        static_quals: ptr::null_mut(),
        unique_keys: ptr::null_mut(),
        has_limit_one: false,
        parameterized: false,
    };
    let mut path = Vec::new();
    let mut join = None;
    let mut distinct = None;
    let mut inner = dim_ps.as_ptr();
    let (ips, pl) = loop {
        let ips = node_inspect_hint(inner.cast(), 2)?;
        let pl = node_inspect_hint(ips.ptrs[0].cast_const().cast(), 1)?;
        path.push(pl);
        if matches!(pl.i32s[0], 1..=4) {
            break (ips, pl);
        }
        if !pl.ptrs[1].is_null() {
            return Ok(false);
        }
        if pl.i32s[0] == 5 {
            if join.is_some() || pl.i32s[1] != JOIN_INNER || !pl.ptrs[3].is_null() {
                return Ok(false);
            }
            join = Some(path.len());
            inner = ips.ptrs[2].cast();
            if inner.is_null() {
                return Ok(false);
            }
            continue;
        }
        if pl.i32s[0] == 6 {
            let cnt = node_inspect(pl.child(2))?;
            if join.is_none()
                || out.has_limit_one
                || !pl.ptrs[3].is_null()
                || pl.i32s[1] != LIMIT_OPTION_COUNT
                || cnt.tag != TAG_CONST
                || cnt.u32s[0] != INT8OID
                || cnt.i32s[2] != 0
                || cnt.u64s[0] != 1
            {
                return Ok(false);
            }
            out.has_limit_one = true;
        } else if pl.i32s[0] == 7 {
            if !pl.ptrs[2].is_null() {
                return Ok(false);
            }
        } else if let Some(info) = crate::plan::order::first_path::distinct_on_res({ ips.child(0) })? {
            if distinct.is_some() {
                return Ok(false);
            }
            distinct = Some((path.len(), info));
        } else if pl.i32s[0] != 8 && !(pl.i32s[0] == 9 && !out.has_limit_one) {
            return Ok(false);
        }
        inner = ips.ptrs[if matches!(ips.i32s[0], 1 | 2) { 3 } else { 1 }].cast();
        if inner.is_null() {
            return Ok(false);
        }
    };
    out.parameterized = join.is_some();
    if lookup_skip_unsafe(crate::pg::opt_abi(Some(dim_ps)), out.parameterized, crate::pg::opt_abi(fact))? {
        return Ok(false);
    }
    let (index_quals, index_pred) = match pl.i32s[0] {
        2 | 3 => (pl.ptrs[2], crate::plan::host::pg::index_predicate(ips.ptrs[5].cast())?),
        4 => {
            let outer_ps = ips.ptrs[1];
            if outer_ps.is_null() {
                return Ok(false);
            }
            let ops = node_inspect_hint(outer_ps.cast_const().cast(), 2)?;
            if ops.i32s[0] != 5 {
                return Ok(false);
            }
            (pl.ptrs[2], crate::plan::host::pg::index_predicate(ops.ptrs[5].cast())?)
        }
        1 => (ptr::null_mut(), ptr::null_mut()),
        _ => return Ok(false),
    };
    let scanrelid = pl.i32s[1] as u32;
    if let Some((start, info)) = distinct {
        if join.is_some() {
            return Ok(false);
        }
        let (atts, ops, colls) = info.keys();
        for ((&att, &eqop), &coll) in atts.iter().zip(ops).zip(colls) {
            let Some(v) = lookup_var(&path[start..], i32::from(att))? else { return Ok(false) };
            if v.i32s[0] as u32 != scanrelid
                || v.i32s[1] <= 0
                || eqop != crate::plan::host::pg::type_cache(u64::from(v.u32s[0]), 1)?.eq as u32
                || coll != v.u32s[1]
                || !coll_det(coll)?
            {
                return Ok(false);
            }
            out.unique_keys =
                lappend_int(unsafe { PgRef::from_raw(out.unique_keys.cast()) }, v.i32s[1])?.as_ptr().cast();
        }
    }
    let is_ios = pl.i32s[0] == 3;
    for qlist in [pl.ptrs[1], index_quals] {
        for qual in list_ptrs(qlist.cast()) {
            let q = if is_ios {
                resolve_ios_vars(unsafe { PgListRef::from_raw(qual.cast()) }, pl.child(3))?.as_ptr()
            } else {
                qual
            };
            if !collect_key_qual(out, &path[..join.unwrap_or(0)], unsafe { PgRef::from_raw(q.cast()) }, scanrelid)?
                && !collect_static_qual(out, unsafe { PgListRef::from_raw(q.cast()) }, scanrelid)?
            {
                return Ok(false);
            }
        }
    }
    for item in list_ptrs(index_pred.cast()) {
        if !collect_static_qual(out, unsafe { PgListRef::from_raw(item.cast()) }, 1)? {
            return Ok(false);
        }
    }
    let dim_tlist = path[0].ptrs[0];
    let mut npay = 0usize;
    for item in list_ptrs(dim_tlist.cast()) {
        let te = node_inspect(unsafe { PgRef::from_raw(item) })?;
        let mut v = lookup_var(&path[..join.unwrap_or(path.len())], te.i32s[0])?;
        if let Some(start) = join {
            if let Some(ref vn) = v
                && vn.i32s[0] == INNER_VAR
            {
                v = lookup_var(&path[start..], vn.i32s[1])?;
            } else {
                continue;
            }
        }
        let Some(vn) = v else {
            continue;
        };
        if vn.i32s[0] as u32 != scanrelid || vn.i32s[1] <= 0 {
            continue;
        }
        if npay == SIFT_STAR_MAX_PAY {
            return Ok(false);
        }
        out.out_slot[npay] = te.i32s[0] as i16;
        out.out_attnum[npay] = vn.i32s[1] as i16;
        npay += 1;
    }
    out.lookup_relid = crate::plan::host::inspect::relation_info(ips.ptrs[4].cast()).oid as u32;
    Ok(true)
}
pub unsafe extern "C" fn sift_two_bind_dead_lookup_plan(
    dim_ptr: *const CSiftAggXDim,
    ps: *mut PlanState,
    fact: *const SiftAggScanSrc,
    lookup_ptr: *mut CSiftTwoDeadLookup,
    cx: *mut sift_abi::HostMemCtx,
) {
    pg_call(|| unsafe {
        let dim = &*dim_ptr;
        let lookup = &mut *lookup_ptr;
        if lookup.key_mask != (1u32 << (dim.nkeys as u32)) - 1 {
            return Ok(());
        }
        let mut scan: CSiftTwoDeadLookupPlan = sift_pg_base::zero::FromZeros::new_zeroed();
        let ok = {
            use sift_pg_base::pg::{McxtOps, McxtRef};
            let Some(root) = PgRef::from_raw(ps) else { return Ok(()) };
            McxtRef::from_raw(cx).switch(|| inspect_dead_dim_plan(root, PgRef::from_raw(fact), &mut scan))?
        };
        if !ok {
            return Ok(());
        }
        let uks: Vec<i32> = crate::plan::unnest::host::list_ints(scan.unique_keys.cast()).collect();
        let mut bound = CSiftTwoDeadLookupPlan {
            lookup_relid: 0,
            out_attnum: [0; SIFT_STAR_MAX_PAY],
            key_attnum: [0; SIFT_STAR_MAX_KEYS],
            out_slot: [0; SIFT_STAR_MAX_PAY],
            key_slot: [0; SIFT_STAR_MAX_KEYS],
            static_quals: ptr::null_mut(),
            unique_keys: ptr::null_mut(),
            has_limit_one: false,
            parameterized: false,
        };
        if !bind_dead_lookup_attnums(BindDeadLookupAttnumsArgs {
            key_mask: lookup.key_mask,
            nkeys: dim.nkeys as usize,
            npay: dim.npay as usize,
            dim_probed: dim.probed,
            scan_parameterized: scan.parameterized,
            scan_has_limit_one: scan.has_limit_one,
            dim_kcol: &dim.kcol,
            dim_pcol: &dim.pcol,
            scan_key_slot: &scan.key_slot,
            scan_key_attnum: &scan.key_attnum,
            scan_out_slot: &scan.out_slot,
            scan_out_attnum: &scan.out_attnum,
            unique_keys: &uks,
            bound_key_attnum: &mut bound.key_attnum,
            bound_out_attnum: &mut bound.out_attnum,
        }) {
            return Ok(());
        }
        bound.lookup_relid = scan.lookup_relid;
        bound.static_quals = scan.static_quals;
        bound.has_limit_one = scan.has_limit_one;
        bound.parameterized = scan.parameterized;
        lookup.plan = bound;
        Ok(())
    });
}
fn jexpr_build_obj_rcol(x: &CSiftAggExt, n: NodeOpt<'_>) -> PlanResult<c_int> {
    let f = node_inspect(strip_relabel(n)?)?;
    if f.tag != TAG_FUNCEXPR || f.u32s[0] != F_JSONB_BUILD_OBJECT_ANY || f.i32s[1] != 0 || list_len(f.child(0))? != 2 {
        return Ok(-1);
    }
    let k = node_inspect(strip_relabel(list_first(f.child(0))?)?)?;
    if k.tag != TAG_CONST || k.i32s[2] != 0 {
        return Ok(-1);
    }
    let v = node_inspect(strip_relabel(list_nth(f.child(0), 1)?)?)?;
    if v.tag != TAG_VAR || v.i32s[2] != 0 || v.i32s[1] < 1 || v.i32s[1] > x.nrcol {
        return Ok(-1);
    }
    Ok(v.i32s[1] - 1)
}
fn is_null_const(n: NodeOpt<'_>) -> PlanResult<bool> {
    let ni = node_inspect(strip_relabel(n)?)?;
    Ok(ni.tag == TAG_CONST && ni.i32s[2] != 0)
}
pub unsafe fn jexpr_injective_dim_pay_inner(
    x: Option<&CSiftAggExt>,
    jslot: c_int,
    lookup_dims: u32,
) -> PlanResult<Option<(c_int, c_int)>> {
    let Some(x) = x else { return Ok(None) };
    if jslot < 0 || jslot >= list_len(unsafe { PgRef::from_raw(x.jexpr.cast()) })? {
        return Ok(None);
    }
    let expr = strip_relabel(list_nth(unsafe { PgRef::from_raw(x.jexpr.cast()) }, jslot)?)?;
    let en = node_inspect(expr)?;
    if en.tag == 0 {
        return Ok(None);
    }
    let rcol = if en.tag == TAG_CASEEXPR {
        if !en.ptrs[0].is_null() || list_len(en.child(1))? != 1 {
            return Ok(None);
        }
        let w = node_inspect(list_first(en.child(1))?)?;
        let cond = node_inspect(strip_relabel(w.child(0))?)?;
        if cond.tag != TAG_NULLTEST || cond.i32s[1] != 0 {
            return Ok(None);
        }
        let var = node_inspect(strip_relabel(cond.child(0))?)?;
        if var.tag != TAG_VAR || var.i32s[2] != 0 || var.i32s[1] < 1 || var.i32s[1] > x.nrcol {
            return Ok(None);
        }
        let cond_rcol = var.i32s[1] - 1;
        if cond.i32s[0] == IS_NULL {
            if !is_null_const(w.child(1))? || jexpr_build_obj_rcol(x, en.child(2))? != cond_rcol {
                return Ok(None);
            }
        } else if cond.i32s[0] == IS_NOT_NULL {
            if (!en.ptrs[2].is_null() && !is_null_const(en.child(2))?)
                || jexpr_build_obj_rcol(x, w.child(1))? != cond_rcol
            {
                return Ok(None);
            }
        } else {
            return Ok(None);
        }
        cond_rcol
    } else {
        jexpr_build_obj_rcol(x, expr)?
    };
    if rcol < 0 || rcol >= x.nrcol {
        return Ok(None);
    }
    let rc = &x.rcol[rcol as usize];
    if !jexpr_injective_col_ok(rc.derive, rc.src, rc.dim, rc.slot, rc.typid, lookup_dims, SIFT_STAR_MAX_PAY as c_int) {
        return Ok(None);
    }
    Ok(Some((rc.dim, rc.slot)))
}
fn elem_var_slot(n: NodeOpt<'_>, vt: &mut u32) -> PlanResult<c_int> {
    let vn = node_inspect(strip_relabel(n)?)?;
    if vn.tag != TAG_VAR
        || vn.i32s[0] != INDEX_VAR
        || vn.i32s[1] < SIFT_AGG_ELEM_VATT
        || vn.i32s[1] >= SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS as i32
    {
        return Ok(-1);
    }
    *vt = vn.u32s[0];
    Ok(vn.i32s[1] - SIFT_AGG_ELEM_VATT)
}
pub fn elem_single_eq_slot_inner(s: NodeOpt<'_>) -> PlanResult<c_int> {
    let sn = node_inspect(s)?;
    let mut vt = 0u32;
    let mut opno = 0u32;
    let mut coll = 0u32;
    let mut slot = -1;
    if sn.tag == TAG_OPEXPR && list_len(sn.child(0))? == 2 {
        let l = strip_relabel(list_first(sn.child(0))?)?.as_ptr();
        let r = strip_relabel(list_nth(sn.child(0), 1)?)?.as_ptr();
        let ln = node_inspect(unsafe { PgRef::from_raw(l.cast()) })?;
        let rn = node_inspect(unsafe { PgRef::from_raw(r.cast()) })?;
        let lc = ln.tag == TAG_CONST || (ln.tag == TAG_PARAM && ln.i32s[0] == PARAM_EXTERN);
        let rc = rn.tag == TAG_CONST || (rn.tag == TAG_PARAM && rn.i32s[0] == PARAM_EXTERN);
        if rc {
            slot = elem_var_slot(unsafe { PgRef::from_raw(l.cast()) }, &mut vt)?;
        }
        if slot < 0 && lc {
            slot = elem_var_slot(unsafe { PgRef::from_raw(r.cast()) }, &mut vt)?;
        }
        if slot >= 0 {
            opno = sn.u32s[0];
            coll = sn.u32s[3];
        }
    } else if sn.tag == TAG_SAOP && sn.i32s[0] != 0 && list_len(sn.child(0))? == 2 {
        if const_array_len_rs(crate::pg::tagged(list_nth(sn.child(0), 1)?))? as i32 == 1 {
            slot = elem_var_slot(list_first(sn.child(0))?, &mut vt)?;
            if slot >= 0 {
                opno = sn.u32s[0];
                coll = sn.u32s[2];
            }
        }
    }
    if slot < 0 {
        return Ok(-1);
    }
    let opf = crate::plan::host::pg::btree_family(vt)? as u32;
    if opf == 0 {
        return Ok(-1);
    }
    if crate::plan::host::pg::operator_strategy(u64::from(opno), u64::from(opf))? as i32 != BTEQUAL_STRATEGY_NUMBER {
        return Ok(-1);
    }
    if matches!(vt, TEXTOID | VARCHAROID | BPCHAROID) && !text_bytes_equal(coll)? {
        return Ok(-1);
    }
    Ok(slot)
}
