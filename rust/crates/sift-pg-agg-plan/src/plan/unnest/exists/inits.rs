use crate::plan::abi::unnest::{
    ANY_SUBLINK, ARRAY_SUBLINK, CMD_SELECT, CSiftAggKey, EXISTS_SUBLINK, F_JSONB_ARRAY_ELEMENTS,
    JOIN_LEFT, PARAM_EXEC, PARAM_EXTERN, PARAM_SUBLINK, PVC_RECURSE_PLACEHOLDERS,
    RELKIND_PARTITIONED_TABLE, RTE_FUNCTION, RTE_SUBQUERY, SIFT_AGG_UNIQUE_KEYS,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::host::unnest::node_inspect_hint;
use crate::plan::unnest::exists::lookup::{
    fn_rte_ok, initplan_of, is_text_type, join_op_ok, lk_rte_ok, lookup_var_of, make_array_saop,
    op_strict, query_has_tablesample, subroot_of, try_rewrite_join,
};
use crate::plan::unnest::host::UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR;
use crate::plan::unnest::host::UNNEST_TAG_JOINEXPR as TAG_JOINEXPR;
use crate::plan::unnest::host::UNNEST_TAG_OPEXPR as TAG_OPEXPR;
use crate::plan::unnest::host::UNNEST_TAG_PARAM as TAG_PARAM;
use crate::plan::unnest::host::UNNEST_TAG_QUERY as TAG_QUERY;
use crate::plan::unnest::host::UNNEST_TAG_RTR as TAG_RTR;
use crate::plan::unnest::host::UNNEST_TAG_SUBLINK as TAG_SUBLINK;
use crate::plan::unnest::host::UNNEST_TAG_SUBPLAN as TAG_SUBPLAN;
use crate::plan::unnest::host::UNNEST_TAG_VAR as TAG_VAR;
use crate::plan::unnest::host::{TAG_ALTSUBPLAN, TAG_RELABELTYPE, requests};
use crate::plan::unnest::host::{
    bms_equal, bms_make_singleton, cb_finish, check_stack_and_interrupts, contain_volatile,
    get_commutator, lappend, list_concat, list_len, list_make1, list_make2, list_member_int,
    list_nth, list_set_nth, make_ands_explicit, make_ands_implicit, make_const, mutator_recurse,
    node_children, node_inspect, pg_copy, pull_var_clause, pull_varnos_of_level, text_bytes_equal,
};
use crate::plan::unnest::host_plan::{agg_plan_view, safety_flag};
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::SubPlan;
use sift_abi::pg::INT8OID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggExt;
fn rewrite_in_sublink(
    sub: *mut sift_abi::handles::Query,
    sl_ptr: *mut sift_abi::PgNode,
    fn_rti: u32,
) -> Result<*mut sift_abi::handles::ScalarArrayOpExpr, SiftError> {
    let sl = node_inspect(sl_ptr.cast())?;
    if sl.i32s[0] != ANY_SUBLINK {
        return Ok(ptr::null_mut());
    }
    let op = node_inspect(sl.ptrs[0].cast_const().cast())?;
    let lk_q = node_inspect(sl.ptrs[1].cast_const().cast())?;
    if op.tag != TAG_OPEXPR || lk_q.tag != TAG_QUERY || list_len(op.ptrs[0].cast())? != 2 {
        return Ok(ptr::null_mut());
    }
    let a0 = list_nth(op.ptrs[0].cast(), 0)?;
    let a1 = list_nth(op.ptrs[0].cast(), 1)?;
    let n0 = node_inspect(a0)?;
    let n1 = node_inspect(a1)?;
    let (e_var, e_vn, prm, opno) = if n0.tag == TAG_VAR && n1.tag == TAG_PARAM {
        (a0, n0, n1, op.u32s[0])
    } else if n1.tag == TAG_VAR && n0.tag == TAG_PARAM {
        let comm = get_commutator(op.u32s[0])?;
        if comm == 0 {
            return Ok(ptr::null_mut());
        }
        (a1, n1, n0, comm)
    } else {
        return Ok(ptr::null_mut());
    };
    if e_vn.i32s[0] as u32 != fn_rti
        || e_vn.i32s[2] != 0
        || e_vn.i32s[1] <= 0
        || prm.i32s[0] != PARAM_SUBLINK
        || prm.i32s[1] != 1
    {
        return Ok(ptr::null_mut());
    }
    let fl = lk_q.u32s[0];
    if lk_q.i32s[0] != CMD_SELECT || (fl & (4 | 8 | 16 | 4096)) != 0 {
        return Ok(ptr::null_mut());
    }
    let mut tle_expr: *mut sift_abi::PgNode = ptr::null_mut();
    for i in 0..list_len(lk_q.ptrs[2].cast())? {
        let te = node_inspect(list_nth(lk_q.ptrs[2].cast(), i)?)?;
        if te.i32s[1] != 0 {
            continue;
        }
        if !tle_expr.is_null() {
            return Ok(ptr::null_mut());
        }
        tle_expr = te.ptrs[0].cast();
    }
    if tle_expr.is_null() || !join_op_ok(e_vn.u32s[0], tle_expr.cast(), opno)? {
        return Ok(ptr::null_mut());
    }
    if is_text_type(e_vn.u32s[0]) && !text_bytes_equal(op.u32s[3])? {
        return Ok(ptr::null_mut());
    }
    if safety_flag(11, sl.ptrs[1].cast_const().cast(), ptr::null(), 0)?
        || contain_volatile(sl.ptrs[1].cast_const().cast())?
        || safety_flag(9, sub.cast(), sl.ptrs[1].cast_const().cast(), 0)?
        || safety_flag(12, sl.ptrs[1].cast_const().cast(), ptr::null(), 0)?
        || query_has_tablesample(sl.ptrs[1].cast(), ptr::null_mut(), ptr::null_mut())?
    {
        return Ok(ptr::null_mut());
    }
    make_array_saop(
        e_var.cast(),
        opno,
        op.u32s[3],
        pg_copy(sl.ptrs[1].cast_const().cast())?.cast(),
        sl.i32s[1],
    )
}
fn try_rewrite_in(sub: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let qn = node_inspect(sub.cast())?;
    let jt = node_inspect(qn.ptrs[0].cast_const().cast())?;
    if list_len(jt.ptrs[0].cast())? != 1 {
        return Ok(false);
    }
    let r0 = node_inspect(list_nth(jt.ptrs[0].cast(), 0)?)?;
    if r0.tag != TAG_RTR {
        return Ok(false);
    }
    let fn_rti = r0.i32s[0] as u32;
    let fn_rte = list_nth(qn.ptrs[1].cast(), (fn_rti - 1) as i32)?;
    if !fn_rte_ok(fn_rte.cast())? || jt.ptrs[1].is_null() {
        return Ok(false);
    }
    let quals = make_ands_implicit(jt.ptrs[1].cast())?;
    let mut out = ptr::null_mut();
    let mut changed = false;
    for i in 0..list_len(quals.cast())? {
        let c = list_nth(quals.cast(), i)?;
        let saop = if node_inspect(c)?.tag == TAG_SUBLINK {
            rewrite_in_sublink(sub.cast(), c.cast(), fn_rti)?
        } else {
            ptr::null_mut()
        };
        if !saop.is_null() {
            changed = true;
            out = lappend(out, saop.cast())?;
        } else {
            out = lappend(out, c)?;
        }
    }
    if changed {
        let mut qr = requests::EditNode::default();
        qr.i32s[0] = 8;
        qr.i32s[1] = 2 | 16;
        qr.i32s[2] = 1;
        qr.arg0 = sub.cast();
        qr.arg4 = make_ands_explicit(out.cast())?.cast();
        qr.execute(36)?;
    }
    Ok(changed)
}
unsafe extern "C" fn lookup_probe_qual_cb(
    n: *mut sift_abi::PgNode,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let res = (|| -> Result<*mut sift_abi::PgNode, SiftError> {
        if n.is_null() {
            return Ok(ptr::null_mut());
        }
        let ni = node_inspect(n.cast())?;
        if ni.tag == TAG_VAR {
            let v = pg_copy(n.cast())?;
            let lookup = unsafe { *ctx.cast::<u32>() };
            let mut mr = requests::EditNode::default();
            mr.i32s[0] = 1;
            if ni.i32s[2] == 0 && ni.i32s[0] as u32 == lookup {
                mr.u32s[1] = 1 | 2;
                mr.i32s[1] = 1;
                mr.i32s[2] = 1;
            } else {
                mr.i32s[3] = 1;
            }
            mr.arg0 = v;
            mr.execute(36)?;
            return Ok(v);
        }
        mutator_recurse(
            n.cast(),
            (lookup_probe_qual_cb as *mut u8).cast(),
            ctx.cast(),
        )
    })();
    unsafe { cb_finish((res).map(|p| p.cast()), n.cast(), st, err) }
}
fn rewrite_unique_left_lookup(q: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let qn = node_inspect(q.cast())?;
    let jt = node_inspect(qn.ptrs[0].cast_const().cast())?;
    if list_len(jt.ptrs[0].cast())? != 1 {
        return Ok(false);
    }
    let join_ptr = list_nth(jt.ptrs[0].cast(), 0)?;
    let join = node_inspect(join_ptr)?;
    if join.tag != TAG_JOINEXPR || join.i32s[0] != JOIN_LEFT {
        return Ok(false);
    }
    let la = node_inspect(join.ptrs[0].cast_const().cast())?;
    let ra = node_inspect(join.ptrs[1].cast_const().cast())?;
    if la.tag != TAG_RTR || ra.tag != TAG_RTR {
        return Ok(false);
    }
    let elem = la.i32s[0] as u32;
    let mut lookup = ra.i32s[0] as u32;
    let rtable = qn.ptrs[1];
    let rte_ptr = list_nth(rtable.cast(), (lookup - 1) as i32)?;
    let fn_ptr = list_nth(rtable.cast(), (elem - 1) as i32)?;
    let rte = node_inspect(rte_ptr)?;
    let fn_rte = node_inspect(fn_ptr)?;
    let mut sub_r = requests::HasSubclass::default();
    sub_r.u32s[0] = rte.u32s[0];
    let has_sub = rte.i32s[4] != 0 && sub_r.execute()?.u64s[0] != 0;
    if fn_rte.i32s[0] != RTE_FUNCTION
        || fn_rte.i32s[2] != 0
        || list_len(fn_rte.ptrs[0].cast())? != 1
        || !lk_rte_ok(q.cast(), rte_ptr.cast())?
        || safety_flag(10, q.cast(), jt.ptrs[1].cast_const().cast(), 0)?
        || rte.i32s[1] == RELKIND_PARTITIONED_TABLE
        || has_sub
        || !safety_flag(1, join.ptrs[2].cast_const().cast(), ptr::null(), 0)?
    {
        return Ok(false);
    }
    let rtf = node_inspect(list_nth(fn_rte.ptrs[0].cast(), 0)?)?;
    let fexpr = node_inspect(rtf.ptrs[0].cast_const().cast())?;
    if fexpr.tag != TAG_FUNCEXPR || fexpr.u32s[0] != F_JSONB_ARRAY_ELEMENTS {
        return Ok(false);
    }
    let mut keys = [CSiftAggKey {
        expr: ptr::null(),
        opno: 0,
        collid: 0,
        null_safe: false,
    }; SIFT_AGG_UNIQUE_KEYS];
    let mut nkeys = 0usize;
    let jquals = make_ands_implicit(join.ptrs[2].cast())?;
    for i in 0..list_len(jquals.cast())? {
        let n = list_nth(jquals.cast(), i)?;
        let op = node_inspect(n)?;
        let mut sr = requests::Sublinks::default();
        sr.arg0 = n;
        if op.tag != TAG_OPEXPR || list_len(op.ptrs[0].cast())? != 2 || sr.execute()?.u64s[0] != 0 {
            return Ok(false);
        }
        let a0 = list_nth(op.ptrs[0].cast(), 0)?;
        let a1 = list_nth(op.ptrs[0].cast(), 1)?;
        let mut key_opt = lookup_var_of(a0.cast())?;
        let mut key_ptr = a0;
        let mut probe = a1;
        let mut opno = op.u32s[0];
        if key_opt.is_none_or(|kv| kv.i32s[0] as u32 != lookup || kv.i32s[2] != 0) {
            key_opt = lookup_var_of(a1.cast())?;
            key_ptr = a1;
            probe = a0;
            opno = get_commutator(opno)?;
        }
        let Some(kv) = key_opt else {
            return Ok(false);
        };
        let kn_raw = node_inspect(key_ptr)?;
        let key_var_ptr = if kn_raw.tag == TAG_RELABELTYPE {
            kn_raw.ptrs[0]
        } else {
            key_ptr.cast()
        };
        if kv.i32s[0] as u32 != lookup
            || kv.i32s[2] != 0
            || kv.i32s[1] <= 0
            || opno == 0
            || !op_strict(opno)?
            || nkeys == SIFT_AGG_UNIQUE_KEYS
            || !bms_equal(
                pull_varnos_of_level(ptr::null_mut(), probe.cast(), 0)?.cast(),
                bms_make_singleton(elem as i32)?.cast(),
            )?
        {
            return Ok(false);
        }
        keys[nkeys] = CSiftAggKey {
            expr: key_var_ptr.cast(),
            opno,
            collid: op.u32s[3],
            null_safe: false,
        };
        nkeys += 1;
    }
    if nkeys == 0 {
        return Ok(false);
    }
    let mut uqr = requests::PlanAction::default();
    uqr.u32s[0] = rte.u32s[0];
    uqr.u32s[1] = lookup;
    uqr.i32s[0] = nkeys as i32;
    uqr.arg0 = keys.as_ptr().cast_mut().cast();
    if uqr.execute(31)?.u64s[0] == 0 {
        return Ok(false);
    }
    let vars = pull_var_clause(
        list_make2(qn.ptrs[2].cast(), jt.ptrs[1].cast())?.cast(),
        PVC_RECURSE_PLACEHOLDERS,
    )?;
    for i in 0..list_len(vars.cast())? {
        let vn = node_inspect(list_nth(vars.cast(), i)?)?;
        if vn.i32s[0] as u32 == lookup && vn.i32s[1] <= 0 {
            return Ok(false);
        }
    }
    let inner = pg_copy(rte_ptr)?;
    let perms = if rte.i32s[7] != 0 {
        let mut pr = requests::Permissions::default();
        pr.arg0 = qn.ptrs[5].cast();
        pr.arg1 = rte_ptr;
        let p = list_make1(pg_copy(pr.execute()?.arg0)?)?;
        let mut ir = requests::EditNode::default();
        ir.i32s[0] = 9;
        ir.i32s[1] = 2;
        ir.i32s[3] = 1;
        ir.arg0 = inner;
        ir.execute(36)?;
        p
    } else {
        ptr::null_mut()
    };
    let mut er = requests::ExpandRte::default();
    er.arg0 = inner;
    er.i32s[0] = 1;
    let eo = er.execute()?;
    let names = eo.arg0;
    let cols = eo.arg1;
    let mut tlist = ptr::null_mut();
    for i in 0..list_len(names.cast())? {
        let mut ter = requests::TargetEntry::default();
        ter.arg0 = list_nth(cols.cast(), i)?;
        ter.i32s[0] = i + 1;
        ter.arg1 = node_inspect(list_nth(names.cast(), i)?)?
            .cstr
            .cast_mut()
            .cast();
        tlist = lappend(tlist, ter.execute()?.arg0)?;
    }
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let probe_q = unsafe {
        lookup_probe_qual_cb(
            join.ptrs[2].cast(),
            (&raw mut lookup).cast(),
            &mut st,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    let mut sqr = requests::PlanAction::default();
    sqr.arg0 = inner;
    sqr.arg1 = perms;
    sqr.arg2 = probe_q.cast();
    sqr.arg3 = tlist;
    let subq = sqr.execute(54)?.arg0;
    let lim1 = make_const(INT8OID, -1, 0, 8, 1, false, true)?;
    let mut qlr = requests::EditNode::default();
    qlr.i32s[0] = 8;
    qlr.i32s[1] = 8;
    qlr.arg0 = subq;
    qlr.arg3 = lim1;
    qlr.execute(36)?;
    let mut lrr = requests::EditNode::default();
    lrr.i32s[0] = 5;
    lrr.arg0 = rte.ptrs[4].cast();
    lrr.arg1 = rte.ptrs[5].cast();
    lrr.arg2 = subq;
    let lateral = lrr.execute(35)?.arg0;
    list_set_nth(rtable.cast(), (lookup - 1) as i32, lateral.cast())?;
    let mut jqr = requests::EditNode::default();
    jqr.i32s[0] = 10;
    jqr.arg0 = join_ptr;
    jqr.execute(36)?;
    Ok(true)
}
fn rewrite_exists_sublink(sub: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let qn = node_inspect(sub.cast())?;
    let fl = qn.u32s[0];
    if qn.i32s[0] != CMD_SELECT
        || (fl & (1 | 2 | 4 | 8 | 64 | 128 | 256 | 512 | 1024 | 2048 | 4096 | 8192 | 16384)) != 0
        || qn.ptrs[0].is_null()
    {
        return Ok(false);
    }
    let tl = qn.ptrs[2];
    let mut sr = requests::Sublinks::default();
    sr.arg0 = tl.cast();
    if sr.execute()?.u64s[0] != 0
        || safety_flag(4, tl.cast_const().cast(), ptr::null(), 1)?
        || contain_volatile(tl.cast_const().cast())?
        || safety_flag(9, sub.cast(), tl.cast_const().cast(), 0)?
    {
        return Ok(false);
    }
    if try_rewrite_join(sub)? || rewrite_unique_left_lookup(sub)? {
        return Ok(true);
    }
    try_rewrite_in(sub)
}
fn rewrite_walk(n: *mut sift_abi::PgNode, changed: &mut bool) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    check_stack_and_interrupts()?;
    let ni = node_inspect(n.cast())?;
    if ni.tag == TAG_SUBLINK {
        let sub = ni.ptrs[1];
        if node_inspect(sub.cast_const().cast())?.tag == TAG_QUERY {
            if ni.i32s[0] == EXISTS_SUBLINK && rewrite_exists_sublink(sub.cast())? {
                *changed = true;
                return Ok(());
            }
            rewrite_query(sub.cast(), changed)?;
        }
        return Ok(());
    }
    if ni.tag == TAG_QUERY {
        return rewrite_query(n, changed);
    }
    let kids = node_children(n.cast())?;
    for i in 0..list_len(kids.cast())? {
        rewrite_walk(list_nth(kids.cast(), i)?.cast(), changed)?;
    }
    Ok(())
}
fn rewrite_query(q: *mut sift_abi::PgNode, changed: &mut bool) -> Result<(), SiftError> {
    if q.is_null() {
        return Ok(());
    }
    let qn = node_inspect(q.cast())?;
    for i in 0..list_len(qn.ptrs[4].cast())? {
        let cte = node_inspect(list_nth(qn.ptrs[4].cast(), i)?)?;
        if node_inspect(cte.ptrs[0].cast_const().cast())?.tag == TAG_QUERY {
            rewrite_query(cte.ptrs[0].cast(), changed)?;
        }
    }
    for i in 0..list_len(qn.ptrs[1].cast())? {
        let rte = node_inspect(list_nth(qn.ptrs[1].cast(), i)?)?;
        if rte.i32s[0] == RTE_SUBQUERY && !rte.ptrs[1].is_null() {
            rewrite_query(rte.ptrs[1].cast(), changed)?;
        }
    }
    if !qn.ptrs[0].is_null() {
        let jt = node_inspect(qn.ptrs[0].cast_const().cast())?;
        rewrite_walk(jt.ptrs[1].cast(), changed)?;
    }
    rewrite_walk(qn.ptrs[2].cast(), changed)?;
    rewrite_walk(qn.ptrs[3].cast(), changed)?;
    Ok(())
}
pub unsafe extern "C" fn sift_agg_exists_lookup_rewrite(q: *mut sift_abi::PgNode) -> bool {
    pg_call_ret(false, || {
        if q.is_null() {
            return Ok(false);
        }
        let qn = node_inspect(q.cast())?;
        if qn.i32s[0] != CMD_SELECT || (qn.u32s[0] & (16 | 4096)) != 0 {
            return Ok(false);
        }
        let mut changed = false;
        rewrite_query(q, &mut changed)?;
        Ok(changed)
    })
}
pub fn exists_has_subplan_param_inner(
    n: *const sift_abi::PgNode,
    sp: *const sift_abi::handles::SiftAggSpec,
) -> Result<bool, SiftError> {
    let par_param = node_inspect(sp.cast())?.ptrs[1];
    fn walk(
        n: *const sift_abi::PgNode,
        par_param: *const sift_abi::PgNode,
    ) -> Result<bool, SiftError> {
        if n.is_null() {
            return Ok(false);
        }
        check_stack_and_interrupts()?;
        let ni = node_inspect(n.cast())?;
        if ni.tag == TAG_PARAM {
            return Ok(ni.i32s[0] == PARAM_EXEC && list_member_int(par_param.cast(), ni.i32s[1])?);
        }
        let kids = node_children(n.cast())?;
        for i in 0..list_len(kids.cast())? {
            if walk(list_nth(kids.cast(), i)?.cast(), par_param)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    walk(n.cast(), par_param.cast_const().cast())
}
pub unsafe extern "C" fn sift_agg_exists_has_subplan_param(
    n: *const sift_abi::PgNode,
    sp: *const SubPlan,
) -> bool {
    pg_call_ret(false, || {
        exists_has_subplan_param_inner(n.cast(), sp.cast())
    })
}
fn outer_exec_param(root: *mut sift_abi::HostPlannerInfo, paramid: i32) -> Result<bool, SiftError> {
    let mut pr = requests::PlannerInfo::default();
    pr.arg0 = root.cast();
    let mut r = pr.execute()?.arg6;
    while !r.is_null() {
        let mut rr = requests::PlannerInfo::default();
        rr.arg0 = r;
        let ri = rr.execute()?;
        for i in 0..list_len(ri.arg7.cast())? {
            if node_inspect(list_nth(ri.arg7.cast(), i)?)?.i32s[0] == paramid {
                return Ok(true);
            }
        }
        r = ri.arg6;
    }
    Ok(false)
}
fn append_init_unique(
    inits: &mut *mut sift_abi::PgList,
    isp: *mut sift_abi::handles::SubPlan,
) -> Result<(), SiftError> {
    let pid = node_inspect(isp.cast())?.i32s[2];
    for i in 0..list_len((*inits).cast())? {
        if node_inspect(list_nth((*inits).cast(), i)?)?.i32s[2] == pid {
            return Ok(());
        }
    }
    *inits = lappend((*inits).cast(), isp.cast())?.cast();
    Ok(())
}
fn adopt_initplan_ok(
    root: *mut sift_abi::HostPlannerInfo,
    pr: *mut sift_abi::handles::Param,
    isp: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let mut rr = requests::PlannerInfo::default();
    rr.arg0 = root.cast();
    let subroots = rr.execute()?.arg1;
    let isp_n = node_inspect(isp.cast())?;
    let pid = isp_n.i32s[2];
    if subroots.is_null() || pid < 1 || pid > list_len(subroots.cast())? {
        return Ok(false);
    }
    let isp_sub = list_nth(subroots.cast(), pid - 1)?;
    let mut sr = requests::PlannerInfo::default();
    sr.arg0 = isp_sub;
    let parse = sr.execute()?.arg0;
    let _ = subroot_of(ptr::null(), 0)?;
    Ok(safety_flag(16, root.cast(), pr.cast(), 0)?
        && isp_n.i32s[0] == ARRAY_SUBLINK
        && !safety_flag(12, parse, ptr::null(), 0)?
        && !query_has_tablesample(parse.cast(), isp_sub.cast(), subroots)?)
}
pub unsafe fn exists_collect_inits_inner(
    p: *const sift_abi::PgNode,
    sub: *const sift_abi::PgNode,
    sp: *const sift_abi::handles::SiftAggSpec,
    clause: *const sift_abi::PgNode,
    inits: &mut *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p.cast_mut().cast());
    let root = unsafe { *pv.root };
    let par_param = node_inspect(sp.cast())?.ptrs[1];
    fn walk(
        n: *const sift_abi::PgNode,
        root: *mut sift_abi::HostPlannerInfo,
        sub: *mut sift_abi::PgNode,
        par_param: *const sift_abi::PgNode,
        inits: &mut *mut sift_abi::PgList,
    ) -> Result<bool, SiftError> {
        if n.is_null() {
            return Ok(true);
        }
        check_stack_and_interrupts()?;
        let ni = node_inspect(n.cast())?;
        if matches!(ni.tag, TAG_SUBPLAN | TAG_ALTSUBPLAN | TAG_SUBLINK) {
            return Ok(false);
        }
        if ni.tag == TAG_PARAM {
            if ni.i32s[0] == PARAM_EXTERN {
                return Ok(true);
            }
            if ni.i32s[0] == PARAM_EXEC && !list_member_int(par_param.cast(), ni.i32s[1])? {
                let isp = initplan_of(sub.cast(), n.cast_mut().cast())?;
                if !isp.is_null() {
                    if !adopt_initplan_ok(sub.cast(), n.cast_mut().cast(), isp.cast())? {
                        return Ok(false);
                    }
                    append_init_unique(inits, isp)?;
                    return Ok(true);
                }
                let isp2 = initplan_of(root, n.cast_mut().cast())?;
                if !isp2.is_null() {
                    return adopt_initplan_ok(root, n.cast_mut().cast(), isp2.cast());
                }
                if outer_exec_param(root, ni.i32s[1])? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        let kids = node_children(n.cast())?;
        for i in 0..list_len(kids.cast())? {
            if !walk(
                list_nth(kids.cast(), i)?.cast(),
                root,
                sub,
                par_param,
                inits,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    walk(
        clause.cast(),
        root,
        sub.cast_mut(),
        par_param.cast_const().cast(),
        inits,
    )
}
pub fn exists_inits_cost_inner(
    root: *const sift_abi::HostPlannerInfo,
    inits: *const sift_abi::PgNode,
) -> Result<f64, SiftError> {
    let mut pr = requests::PlannerInfo::default();
    pr.arg0 = root.cast_mut().cast();
    let subplans = pr.execute()?.arg2;
    let nsp = list_len(subplans.cast())?;
    let mut cost = 0.0f64;
    for i in 0..list_len(inits.cast())? {
        let pid = node_inspect(list_nth(inits.cast(), i)?)?.i32s[2];
        if pid >= 1 && pid <= nsp {
            let ip = list_nth(subplans.cast(), pid - 1)?;
            cost += node_inspect_hint(ip, 1)?.f64;
        }
    }
    Ok(cost)
}
pub unsafe extern "C" fn sift_agg_exists_adopt_inits(
    root: *mut sift_abi::HostPlannerInfo,
    ext: *mut CSiftAggExt,
) {
    pg_call(|| {
        if ext.is_null() {
            return Ok(());
        }
        unsafe {
            if !(*ext).test_inits.is_null() {
                let mut pr = requests::PlannerInfo::default();
                pr.arg0 = root.cast();
                let cur_inits = pr.execute()?.u64s[1] as usize as *mut u8;
                let merged = list_concat(cur_inits.cast(), pg_copy((*ext).test_inits.cast())?)?;
                let mut sr = requests::PlannerRelation::default();
                sr.arg0 = root.cast();
                sr.i32s[0] = 3;
                sr.arg1 = merged;
                sr.execute()?;
                (*ext).test_inits = ptr::null_mut();
            }
            Ok(())
        }
    });
}
