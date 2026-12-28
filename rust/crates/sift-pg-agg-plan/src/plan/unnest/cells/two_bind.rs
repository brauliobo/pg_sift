use crate::plan::abi::unnest::{
    CSiftTwoDeadLookup, CSiftTwoDeadLookupPlan, F_JSONB_BUILD_OBJECT_ANY, INDEX_VAR, INNER_VAR,
    IS_NOT_NULL, IS_NULL, JOIN_INNER, LIMIT_OPTION_COUNT, OUTER_VAR, PARAM_EXEC, PARAM_EXTERN,
    SIFT_AGG_ELEM_VATT, SIFT_STAR_MAX_PAY,
};
use crate::plan::common::pg_call;
use crate::plan::host::unnest::node_inspect_hint;
use crate::plan::unnest::cells::two_dead::coll_det;
use crate::plan::unnest::host::UNNEST_TAG_CASEEXPR as TAG_CASEEXPR;
use crate::plan::unnest::host::UNNEST_TAG_CONST as TAG_CONST;
use crate::plan::unnest::host::UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR;
use crate::plan::unnest::host::UNNEST_TAG_NULLTEST as TAG_NULLTEST;
use crate::plan::unnest::host::UNNEST_TAG_OPEXPR as TAG_OPEXPR;
use crate::plan::unnest::host::UNNEST_TAG_PARAM as TAG_PARAM;
use crate::plan::unnest::host::UNNEST_TAG_SAOP as TAG_SAOP;
use crate::plan::unnest::host::UNNEST_TAG_SUBPLAN as TAG_SUBPLAN;
use crate::plan::unnest::host::UNNEST_TAG_VAR as TAG_VAR;
use crate::plan::unnest::host::{
    TAG_ALTSUBPLAN, cb_finish, get_tle_by_resno, lappend, lappend_int, list_len, list_member,
    list_nth, list_nth_int, mcxt_switch, mutator_recurse, node_children, node_inspect, pg_copy,
    requests, strip_relabel_const, text_bytes_equal,
};
use crate::plan::unnest::host_plan::safety_flag;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{PlanState, SiftAggScanSrc};
use sift_abi::pg::{BPCHAROID, BTEQUAL_STRATEGY_NUMBER, INT8OID, TEXTOID, VARCHAROID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::unnest::dead::{
    BindDeadLookupAttnumsArgs, bind_dead_lookup_attnums, jexpr_injective_col_ok,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggXDim, SIFT_AGG_XELEM_COLS, SIFT_STAR_MAX_KEYS};
fn target_var(
    plan: *const sift_abi::handles::Plan,
    slot: i32,
) -> Result<Option<crate::plan::unnest::host::SiftUnPgNode>, SiftError> {
    let pn = node_inspect_hint(plan.cast(), 1)?;
    let te = get_tle_by_resno(pn.ptrs[0].cast(), slot)?;
    if te.is_null() {
        return Ok(None);
    }
    let e = strip_relabel_const(node_inspect(te.cast())?.ptrs[0].cast())?;
    let en = node_inspect(e.cast())?;
    if en.tag == TAG_VAR {
        Ok(Some(en))
    } else {
        Ok(None)
    }
}
fn lookup_child(
    ps: *mut sift_abi::handles::PlanState,
) -> Result<*mut sift_abi::handles::PlanState, SiftError> {
    let psn = node_inspect_hint(ps.cast(), 2)?;
    if psn.i32s[0] == 1 || psn.i32s[0] == 2 {
        Ok(psn.ptrs[3].cast())
    } else {
        Ok(psn.ptrs[1].cast())
    }
}
fn lookup_var(
    mut ps: *mut sift_abi::handles::PlanState,
    target: *const sift_abi::PgNode,
    slot: i32,
) -> Result<Option<crate::plan::unnest::host::SiftUnPgNode>, SiftError> {
    let mut psn = node_inspect_hint(ps.cast(), 2)?;
    let mut v = target_var(psn.ptrs[0].cast(), slot)?;
    while ps.cast_const() != target.cast() {
        let Some(ref vn) = v else {
            break;
        };
        let pln = node_inspect_hint(psn.ptrs[0].cast_const().cast(), 1)?;
        if pln.i32s[0] == 8 {
            if vn.i32s[0] != pln.i32s[1] {
                return Ok(None);
            }
        } else {
            let expect = if pln.i32s[0] == 10 {
                INDEX_VAR
            } else {
                OUTER_VAR
            };
            if vn.i32s[0] != expect {
                return Ok(None);
            }
        }
        let next_slot = vn.i32s[1];
        ps = lookup_child(ps)?;
        psn = node_inspect_hint(ps.cast(), 2)?;
        v = target_var(psn.ptrs[0].cast(), next_slot)?;
    }
    if ps.cast_const() == target.cast()
        && let Some(ref vn) = v
        && vn.i32s[0] == INDEX_VAR
    {
        let pln = node_inspect_hint(psn.ptrs[0].cast_const().cast(), 1)?;
        if pln.i32s[0] == 3 {
            let te = get_tle_by_resno(pln.ptrs[3].cast(), vn.i32s[1])?;
            if te.is_null() {
                return Ok(None);
            }
            let e = strip_relabel_const(node_inspect(te.cast())?.ptrs[0].cast())?;
            let en = node_inspect(e.cast())?;
            return Ok(if en.tag == TAG_VAR { Some(en) } else { None });
        }
    }
    Ok(v)
}
unsafe extern "C" fn resolve_ios_vars_cb(
    node: *mut sift_abi::PgNode,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let res = (|| -> Result<*mut sift_abi::PgNode, SiftError> {
        if node.is_null() {
            return Ok(ptr::null_mut());
        }
        let ni = node_inspect(node.cast())?;
        if ni.tag == TAG_VAR {
            if ni.i32s[0] == INDEX_VAR && ni.i32s[2] == 0 {
                let te = get_tle_by_resno(ctx.cast(), ni.i32s[1])?;
                if !te.is_null() {
                    return pg_copy(node_inspect(te.cast())?.ptrs[0].cast_const().cast());
                }
            }
            return pg_copy(node.cast());
        }
        mutator_recurse(
            node.cast(),
            (resolve_ios_vars_cb as *mut u8).cast(),
            ctx.cast(),
        )
    })();
    unsafe { cb_finish((res).map(|p| p.cast()), node.cast(), st, err) }
}
fn resolve_ios_vars(
    qual: *mut sift_abi::PgList,
    indextlist: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let out = unsafe { resolve_ios_vars_cb(qual.cast(), indextlist.cast(), &mut st, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    Ok(out.cast())
}
fn foreign_qual(expr: *const sift_abi::PgNode, rel: u32) -> Result<bool, SiftError> {
    if expr.is_null() {
        return Ok(false);
    }
    let ni = node_inspect(expr.cast())?;
    if ni.tag == TAG_VAR {
        return Ok(ni.i32s[0] as u32 != rel || ni.i32s[2] != 0);
    }
    if matches!(ni.tag, TAG_PARAM | TAG_SUBPLAN | TAG_ALTSUBPLAN) {
        return Ok(true);
    }
    let kids = node_children(expr.cast())?;
    for i in 0..list_len(kids.cast())? {
        if foreign_qual(list_nth(kids.cast(), i)?.cast(), rel)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn collect_static_qual(
    out: &mut CSiftTwoDeadLookupPlan,
    qual: *mut sift_abi::PgList,
    rti: u32,
) -> Result<bool, SiftError> {
    if foreign_qual(qual.cast(), rti)? || !safety_flag(1, qual.cast(), ptr::null(), 0)? {
        return Ok(false);
    }
    let copy = pg_copy(qual.cast())?;
    let mut cr = requests::ChangeVars::default();
    cr.arg0 = copy;
    cr.u32s[0] = rti;
    cr.u32s[1] = 1;
    cr.execute()?;
    let mut fr = requests::FixOperators::default();
    fr.arg0 = copy;
    fr.execute()?;
    if !list_member(out.static_quals.cast(), copy)? {
        out.static_quals = lappend(out.static_quals.cast(), copy)?.cast();
    }
    Ok(true)
}
fn key_param(
    nest_params: *const sift_abi::PgNode,
    expr: *const sift_abi::PgNode,
) -> Result<Option<crate::plan::unnest::host::SiftUnPgNode>, SiftError> {
    if nest_params.is_null() {
        return Ok(None);
    }
    let p = node_inspect(strip_relabel_const(expr.cast())?.cast())?;
    if p.tag != TAG_PARAM || p.i32s[0] != PARAM_EXEC {
        return Ok(None);
    }
    for i in 0..list_len(nest_params.cast())? {
        let nlp = node_inspect(list_nth(nest_params.cast(), i)?)?;
        if nlp.i32s[0] == p.i32s[1] {
            return Ok(Some(nlp));
        }
    }
    Ok(None)
}
fn collect_key_qual(
    out: &mut CSiftTwoDeadLookupPlan,
    root: *mut sift_abi::HostPlannerInfo,
    join: *mut sift_abi::handles::PlanState,
    qual: *const sift_abi::PgNode,
    rti: u32,
) -> Result<bool, SiftError> {
    let op = node_inspect(qual.cast())?;
    if op.tag != TAG_OPEXPR || list_len(op.ptrs[0].cast())? != 2 || !coll_det(op.u32s[3])? {
        return Ok(false);
    }
    let nest_params = if join.is_null() {
        ptr::null_mut()
    } else {
        let jps = node_inspect_hint(join.cast(), 2)?;
        node_inspect_hint(jps.ptrs[0].cast_const().cast(), 1)?.ptrs[2]
    };
    let root_tlist = node_inspect_hint(
        node_inspect_hint(root.cast(), 2)?.ptrs[0]
            .cast_const()
            .cast(),
        1,
    )?
    .ptrs[0];
    for side in 0..2 {
        let v =
            node_inspect(strip_relabel_const(list_nth(op.ptrs[0].cast(), side)?.cast())?.cast())?;
        let Some(nlp) = key_param(
            nest_params.cast_const().cast(),
            list_nth(op.ptrs[0].cast(), 1 - side)?.cast(),
        )?
        else {
            continue;
        };
        let pval = node_inspect(nlp.ptrs[0].cast_const().cast())?;
        let mut eqr = requests::TypeCache::default();
        eqr.u32s[0] = v.u32s[0];
        let eq_opr = eqr.execute(15)?.u64s[0] as u32;
        if v.tag != TAG_VAR
            || v.i32s[0] as u32 != rti
            || v.i32s[1] <= 0
            || op.u32s[3] != v.u32s[1]
            || pval.u32s[0] != v.u32s[0]
            || op.u32s[0] != eq_opr
        {
            continue;
        }
        for i in 0..list_len(root_tlist.cast())? {
            let te = node_inspect(list_nth(root_tlist.cast(), i)?)?;
            let Some(key) = lookup_var(root.cast(), join.cast(), te.i32s[0])? else {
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
    dim_ps: *mut sift_abi::handles::PlanState,
    fact: *const sift_abi::handles::SiftAggScanSrc,
    out: &mut CSiftTwoDeadLookupPlan,
) -> Result<bool, SiftError> {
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
    if dim_ps.is_null() {
        return Ok(false);
    }
    let mut join: *mut sift_abi::PgNode = ptr::null_mut();
    let mut distinct = None;
    let mut inner = dim_ps;
    loop {
        let ips = node_inspect_hint(inner.cast(), 2)?;
        let pl = node_inspect_hint(ips.ptrs[0].cast_const().cast(), 1)?;
        if matches!(pl.i32s[0], 1..=4) {
            break;
        }
        if !pl.ptrs[1].is_null() {
            return Ok(false);
        }
        if pl.i32s[0] == 5 {
            if !join.is_null() || pl.i32s[1] != JOIN_INNER || !pl.ptrs[3].is_null() {
                return Ok(false);
            }
            join = inner.cast();
            inner = ips.ptrs[2].cast();
            if inner.is_null() {
                return Ok(false);
            }
            continue;
        }
        if pl.i32s[0] == 6 {
            let cnt = node_inspect(pl.ptrs[2].cast_const().cast())?;
            if join.is_null()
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
        } else if let Some(info) =
            crate::plan::order::first_path::distinct_on_res(ips.ptrs[0].cast_const().cast())?
        {
            if distinct.is_some() {
                return Ok(false);
            }
            distinct = Some((inner, info));
        } else if pl.i32s[0] != 8 && !(pl.i32s[0] == 9 && !out.has_limit_one) {
            return Ok(false);
        }
        inner = lookup_child(inner)?;
        if inner.is_null() {
            return Ok(false);
        }
    }
    out.parameterized = !join.is_null();
    if safety_flag(14, dim_ps.cast(), fact.cast(), i32::from(out.parameterized))? {
        return Ok(false);
    }
    let ips = node_inspect_hint(inner.cast(), 2)?;
    let pl = node_inspect_hint(ips.ptrs[0].cast_const().cast(), 1)?;
    let (index_quals, index_pred) = match pl.i32s[0] {
        2 | 3 => {
            let mut pr = requests::IndexPredicate::default();
            pr.arg0 = ips.ptrs[5].cast();
            (pl.ptrs[2], pr.execute()?.arg0)
        }
        4 => {
            let outer_ps = ips.ptrs[1];
            if outer_ps.is_null() {
                return Ok(false);
            }
            let ops = node_inspect_hint(outer_ps.cast_const().cast(), 2)?;
            if ops.i32s[0] != 5 {
                return Ok(false);
            }
            let mut pr = requests::IndexPredicate::default();
            pr.arg0 = ops.ptrs[5].cast();
            (pl.ptrs[2], pr.execute()?.arg0)
        }
        1 => (ptr::null_mut(), ptr::null_mut()),
        _ => return Ok(false),
    };
    let scanrelid = pl.i32s[1] as u32;
    if let Some((distinct_ps, info)) = distinct {
        if !join.is_null() {
            return Ok(false);
        }
        let dchild = lookup_child(distinct_ps)?;
        let (nkey, katt, keq, kcoll) = info.keys();
        for k in 0..nkey as usize {
            let (att, eqop, coll) = unsafe { (*katt.add(k), *keq.add(k), *kcoll.add(k)) };
            let Some(v) = lookup_var(dchild, inner.cast(), i32::from(att))? else {
                return Ok(false);
            };
            let mut eqr = requests::TypeCache::default();
            eqr.u32s[0] = v.u32s[0];
            if v.i32s[0] as u32 != scanrelid
                || v.i32s[1] <= 0
                || eqop != eqr.execute(15)?.u64s[0] as u32
                || coll != v.u32s[1]
                || !coll_det(coll)?
            {
                return Ok(false);
            }
            out.unique_keys = lappend_int(out.unique_keys.cast(), v.i32s[1])?.cast();
        }
    }
    let is_ios = pl.i32s[0] == 3;
    for qlist in [pl.ptrs[1], index_quals] {
        for i in 0..list_len(qlist.cast())? {
            let qual = list_nth(qlist.cast(), i)?;
            let q = if is_ios {
                resolve_ios_vars(qual.cast(), pl.ptrs[3].cast())?
            } else {
                qual
            };
            if !collect_key_qual(out, dim_ps.cast(), join.cast(), q.cast(), scanrelid)?
                && !collect_static_qual(out, q.cast(), scanrelid)?
            {
                return Ok(false);
            }
        }
    }
    for i in 0..list_len(index_pred.cast())? {
        if !collect_static_qual(out, list_nth(index_pred.cast(), i)?.cast(), 1)? {
            return Ok(false);
        }
    }
    let dim_tlist = node_inspect_hint(
        node_inspect_hint(dim_ps.cast(), 2)?.ptrs[0]
            .cast_const()
            .cast(),
        1,
    )?
    .ptrs[0];
    let mut npay = 0usize;
    for i in 0..list_len(dim_tlist.cast())? {
        let te = node_inspect(list_nth(dim_tlist.cast(), i)?)?;
        let mut v = lookup_var(
            dim_ps,
            if !join.is_null() {
                join.cast()
            } else {
                inner.cast()
            },
            te.i32s[0],
        )?;
        if !join.is_null() {
            if let Some(ref vn) = v
                && vn.i32s[0] == INNER_VAR
            {
                let jinner = node_inspect_hint(join, 2)?.ptrs[2];
                v = lookup_var(jinner.cast(), inner.cast(), vn.i32s[1])?;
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
    let mut rr = requests::RelationInfo::default();
    rr.arg0 = ips.ptrs[4].cast();
    out.lookup_relid = rr.execute()?.u64s[0] as u32;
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
        let old = mcxt_switch(cx)?;
        let mut scan = core::mem::MaybeUninit::<CSiftTwoDeadLookupPlan>::zeroed().assume_init();
        let ok_res = inspect_dead_dim_plan(ps.cast(), fact.cast(), &mut scan);
        let _ = mcxt_switch(old);
        if !ok_res? {
            return Ok(());
        }
        let nuk = list_len(scan.unique_keys.cast())? as usize;
        let mut uks = Vec::with_capacity(nuk);
        for i in 0..nuk {
            uks.push(list_nth_int(scan.unique_keys.cast(), i as i32)?);
        }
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
fn jexpr_build_obj_rcol(x: &CSiftAggExt, n: *const sift_abi::PgNode) -> Result<c_int, SiftError> {
    let f = node_inspect(strip_relabel_const(n.cast())?.cast())?;
    if f.tag != TAG_FUNCEXPR
        || f.u32s[0] != F_JSONB_BUILD_OBJECT_ANY
        || f.i32s[1] != 0
        || list_len(f.ptrs[0].cast())? != 2
    {
        return Ok(-1);
    }
    let k = node_inspect(strip_relabel_const(list_nth(f.ptrs[0].cast(), 0)?.cast())?.cast())?;
    if k.tag != TAG_CONST || k.i32s[2] != 0 {
        return Ok(-1);
    }
    let v = node_inspect(strip_relabel_const(list_nth(f.ptrs[0].cast(), 1)?.cast())?.cast())?;
    if v.tag != TAG_VAR || v.i32s[2] != 0 || v.i32s[1] < 1 || v.i32s[1] > x.nrcol {
        return Ok(-1);
    }
    Ok(v.i32s[1] - 1)
}
fn is_null_const(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let ni = node_inspect(strip_relabel_const(n.cast())?.cast())?;
    Ok(ni.tag == TAG_CONST && ni.i32s[2] != 0)
}
pub unsafe fn jexpr_injective_dim_pay_inner(
    x_ptr: *const CSiftAggExt,
    jslot: c_int,
    lookup_dims: u32,
    dim_out: &mut c_int,
    pay_out: &mut c_int,
) -> Result<bool, SiftError> {
    if x_ptr.is_null() {
        return Ok(false);
    }
    unsafe {
        let x = &*x_ptr;
        if jslot < 0 || jslot >= list_len(x.jexpr.cast())? {
            return Ok(false);
        }
        let expr = strip_relabel_const(list_nth(x.jexpr.cast(), jslot)?.cast())?;
        let en = node_inspect(expr.cast())?;
        if en.tag == 0 {
            return Ok(false);
        }
        let rcol = if en.tag == TAG_CASEEXPR {
            if !en.ptrs[0].is_null() || list_len(en.ptrs[1].cast())? != 1 {
                return Ok(false);
            }
            let w = node_inspect(list_nth(en.ptrs[1].cast(), 0)?)?;
            let cond = node_inspect(strip_relabel_const(w.ptrs[0].cast())?.cast())?;
            if cond.tag != TAG_NULLTEST || cond.i32s[1] != 0 {
                return Ok(false);
            }
            let var = node_inspect(strip_relabel_const(cond.ptrs[0].cast())?.cast())?;
            if var.tag != TAG_VAR || var.i32s[2] != 0 || var.i32s[1] < 1 || var.i32s[1] > x.nrcol {
                return Ok(false);
            }
            let cond_rcol = var.i32s[1] - 1;
            if cond.i32s[0] == IS_NULL {
                if !is_null_const(w.ptrs[1].cast())?
                    || jexpr_build_obj_rcol(x, en.ptrs[2].cast())? != cond_rcol
                {
                    return Ok(false);
                }
            } else if cond.i32s[0] == IS_NOT_NULL {
                if (!en.ptrs[2].is_null() && !is_null_const(en.ptrs[2].cast())?)
                    || jexpr_build_obj_rcol(x, w.ptrs[1].cast())? != cond_rcol
                {
                    return Ok(false);
                }
            } else {
                return Ok(false);
            }
            cond_rcol
        } else {
            jexpr_build_obj_rcol(x, expr.cast_const().cast())?
        };
        if rcol < 0 || rcol >= x.nrcol {
            return Ok(false);
        }
        let rc = &x.rcol[rcol as usize];
        if !jexpr_injective_col_ok(
            rc.derive,
            rc.src,
            rc.dim,
            rc.slot,
            rc.typid,
            lookup_dims,
            SIFT_STAR_MAX_PAY as c_int,
        ) {
            return Ok(false);
        }
        *dim_out = rc.dim;
        *pay_out = rc.slot;
        Ok(true)
    }
}
fn elem_var_slot(n: *const sift_abi::PgNode, vt: &mut u32) -> Result<c_int, SiftError> {
    let vn = node_inspect(strip_relabel_const(n.cast())?.cast())?;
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
pub fn elem_single_eq_slot_inner(s: *const sift_abi::PgNode) -> Result<c_int, SiftError> {
    let sn = node_inspect(s.cast())?;
    let mut vt = 0u32;
    let mut opno = 0u32;
    let mut coll = 0u32;
    let mut slot = -1;
    if sn.tag == TAG_OPEXPR && list_len(sn.ptrs[0].cast())? == 2 {
        let l = strip_relabel_const(list_nth(sn.ptrs[0].cast(), 0)?.cast())?;
        let r = strip_relabel_const(list_nth(sn.ptrs[0].cast(), 1)?.cast())?;
        let ln = node_inspect(l.cast())?;
        let rn = node_inspect(r.cast())?;
        let lc = ln.tag == TAG_CONST || (ln.tag == TAG_PARAM && ln.i32s[0] == PARAM_EXTERN);
        let rc = rn.tag == TAG_CONST || (rn.tag == TAG_PARAM && rn.i32s[0] == PARAM_EXTERN);
        if rc {
            slot = elem_var_slot(l.cast(), &mut vt)?;
        }
        if slot < 0 && lc {
            slot = elem_var_slot(r.cast(), &mut vt)?;
        }
        if slot >= 0 {
            opno = sn.u32s[0];
            coll = sn.u32s[3];
        }
    } else if sn.tag == TAG_SAOP && sn.i32s[0] != 0 && list_len(sn.ptrs[0].cast())? == 2 {
        let mut ar = requests::PlanOutput::default();
        ar.i32s[0] = 4;
        ar.arg0 = list_nth(sn.ptrs[0].cast(), 1)?;
        if ar.execute()?.u64s[0] as i32 == 1 {
            slot = elem_var_slot(list_nth(sn.ptrs[0].cast(), 0)?, &mut vt)?;
            if slot >= 0 {
                opno = sn.u32s[0];
                coll = sn.u32s[2];
            }
        }
    }
    if slot < 0 {
        return Ok(-1);
    }
    let mut fr = requests::BtreeFamily::default();
    fr.u32s[0] = vt;
    let opf = fr.execute()?.u64s[0] as u32;
    if opf == 0 {
        return Ok(-1);
    }
    let mut sr = requests::OperatorStrategy::default();
    sr.u32s[0] = opno;
    sr.u32s[1] = opf;
    if sr.execute()?.u64s[0] as i32 != BTEQUAL_STRATEGY_NUMBER {
        return Ok(-1);
    }
    if matches!(vt, TEXTOID | VARCHAROID | BPCHAROID) && !text_bytes_equal(coll)? {
        return Ok(-1);
    }
    Ok(slot)
}
