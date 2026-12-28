use crate::hooks::sift_rs_un_exists_types_compat;
use crate::plan::abi::unnest::{
    AND_EXPR, F_JSONB_TO_RECORDSET, IS_FALSE, IS_NOT_NULL, IS_NOT_UNKNOWN, IS_TRUE, JOIN_INNER,
    JOIN_LEFT, NOT_EXPR, OR_EXPR, PARAM_EXEC, RELKIND_MATVIEW, RELKIND_PARTITIONED_TABLE,
    RELKIND_RELATION, RTE_FUNCTION, RTE_RELATION,
};
use crate::plan::consts::QTW_EXAMINE_RTES_BEFORE;
pub use crate::plan::unnest::exists::inits::{
    exists_collect_inits_inner, exists_has_subplan_param_inner, exists_inits_cost_inner,
};
use crate::plan::unnest::host::UNNEST_TAG_BOOLEANTEST as TAG_BOOLEANTEST;
use crate::plan::unnest::host::UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR;
use crate::plan::unnest::host::UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR;
use crate::plan::unnest::host::UNNEST_TAG_JOINEXPR as TAG_JOINEXPR;
use crate::plan::unnest::host::UNNEST_TAG_NULLTEST as TAG_NULLTEST;
use crate::plan::unnest::host::UNNEST_TAG_OPEXPR as TAG_OPEXPR;
use crate::plan::unnest::host::UNNEST_TAG_PARAM as TAG_PARAM;
use crate::plan::unnest::host::UNNEST_TAG_PHV as TAG_PHV;
use crate::plan::unnest::host::UNNEST_TAG_QUERY as TAG_QUERY;
use crate::plan::unnest::host::UNNEST_TAG_RTE as TAG_RTE;
use crate::plan::unnest::host::UNNEST_TAG_RTR as TAG_RTR;
use crate::plan::unnest::host::UNNEST_TAG_SAOP as TAG_SAOP;
use crate::plan::unnest::host::UNNEST_TAG_SUBPLAN as TAG_SUBPLAN;
use crate::plan::unnest::host::UNNEST_TAG_VAR as TAG_VAR;
use crate::plan::unnest::host::{TAG_RELABELTYPE, requests};
use crate::plan::unnest::host::{
    bms_is_empty, cb_finish, check_stack_and_interrupts, contain_volatile, expr_type,
    get_base_type, get_commutator, get_opcode, lappend, list_concat, list_copy, list_len,
    list_make1, list_nth, make_ands_explicit, make_ands_implicit, make_const, mutator_recurse,
    node_children, node_inspect, pg_copy, pull_varnos_of_level, text_bytes_equal,
};
use crate::plan::unnest::host_plan::safety_flag;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, INT4OID, TEXTOID, VARCHAROID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub fn subroot_of(
    glob: *const sift_abi::PgNode,
    plan_id: i32,
) -> Result<*mut sift_abi::HostPlannerInfo, SiftError> {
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
    pr: *mut sift_abi::handles::Param,
) -> Result<*mut sift_abi::handles::SubPlan, SiftError> {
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
    let mut pr = requests::PlannerInfo::default();
    pr.arg0 = sub;
    let parse = pr.execute()?.arg0;
    let _ = run_tablesample_walk(parse, w)?;
    w.inits = prev;
    Ok(w.found)
}
unsafe extern "C" fn tablesample_walk_cb(
    n: *mut sift_abi::PgNode,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let res = (|| -> Result<bool, SiftError> {
            let w = &mut *ctx.cast::<TablesampleWalk>();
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
            if ni.tag == TAG_QUERY {
                check_stack_and_interrupts()?;
                let mut wr = requests::Walk::default();
                wr.i32s[0] = 1;
                wr.i32s[1] = QTW_EXAMINE_RTES_BEFORE;
                wr.arg0 = n.cast();
                wr.arg1 = (tablesample_walk_cb as *mut u8).cast();
                wr.arg2 = ctx.cast();
                return Ok(wr.execute()?.u64s[0] != 0);
            }
            if ni.tag == TAG_SUBPLAN {
                if walk_subroot(w, ni.i32s[2])? {
                    return Ok(true);
                }
                let mut wr = requests::Walk::default();
                wr.arg0 = n.cast();
                wr.arg1 = (tablesample_walk_cb as *mut u8).cast();
                wr.arg2 = ctx.cast();
                return Ok(wr.execute()?.u64s[0] != 0);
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
            let mut wr = requests::Walk::default();
            wr.arg0 = n.cast();
            wr.arg1 = (tablesample_walk_cb as *mut u8).cast();
            wr.arg2 = ctx.cast();
            Ok(wr.execute()?.u64s[0] != 0)
        })();
        res.unwrap_or_else(|e| {
            if let Some(eb) = err.as_mut() {
                e.write_to_buf(eb);
            }
            *st = e.status();
            true
        })
    }
}
fn run_tablesample_walk(
    n: *mut sift_abi::PgNode,
    w: &mut TablesampleWalk,
) -> Result<bool, SiftError> {
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let res =
        unsafe { tablesample_walk_cb(n.cast(), core::ptr::from_mut(w).cast(), &mut st, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    Ok(res)
}
pub fn query_has_tablesample(
    q: *mut sift_abi::handles::Query,
    inits: *mut sift_abi::HostPlannerInfo,
    subroots: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let mut w = TablesampleWalk {
        inits: inits.cast(),
        subroots: subroots.cast(),
        found: false,
    };
    let _ = run_tablesample_walk(q.cast(), &mut w)?;
    Ok(w.found)
}
pub fn lookup_var_of(
    n: *const sift_abi::PgNode,
) -> Result<Option<crate::plan::unnest::host::SiftUnPgNode>, SiftError> {
    let mut cur = n;
    let ni = node_inspect(cur.cast())?;
    if ni.tag == TAG_RELABELTYPE
        && ni.u32s[0] == TEXTOID
        && expr_type(ni.ptrs[0].cast_const().cast())? == VARCHAROID
    {
        cur = ni.ptrs[0].cast();
    }
    let cn = node_inspect(cur.cast())?;
    Ok(if cn.tag == TAG_VAR { Some(cn) } else { None })
}
pub fn is_text_type(t: u32) -> bool {
    t == TEXTOID || t == VARCHAROID
}
pub fn join_op_ok(
    fn_type: u32,
    lk_expr: *const sift_abi::PgNode,
    opno: u32,
) -> Result<bool, SiftError> {
    let lk_type = expr_type(lk_expr.cast())?;
    if !sift_rs_un_exists_types_compat(
        fn_type,
        get_base_type(fn_type)?,
        lk_type,
        get_base_type(lk_type)?,
    ) {
        return Ok(false);
    }
    if get_opcode(opno)? == 0 {
        return Ok(false);
    }
    let mut ar = requests::ArrayType::default();
    ar.u32s[0] = lk_type;
    if ar.execute()?.u64s[0] == 0 {
        return Ok(false);
    }
    let mut mr = requests::JoinSupport::default();
    mr.u32s[0] = opno;
    mr.u32s[1] = fn_type;
    if mr.execute()?.u64s[0] == 0 {
        return Ok(false);
    }
    let mut sr = requests::PlanInput::default();
    sr.i32s[0] = 5;
    sr.u32s[0] = opno;
    sr.u32s[1] = fn_type;
    Ok(sr.execute()?.u64s[0] as i32 == BTEQUAL_STRATEGY_NUMBER)
}
pub fn fn_rte_ok(rte_ptr: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let rte = node_inspect(rte_ptr.cast())?;
    if rte.i32s[0] != RTE_FUNCTION || rte.i32s[2] != 0 || list_len(rte.ptrs[0].cast())? != 1 {
        return Ok(false);
    }
    let rtf = node_inspect(list_nth(rte.ptrs[0].cast(), 0)?)?;
    let fe = node_inspect(rtf.ptrs[0].cast_const().cast())?;
    if fe.tag != TAG_FUNCEXPR
        || fe.u32s[0] != F_JSONB_TO_RECORDSET
        || list_len(fe.ptrs[0].cast())? != 1
    {
        return Ok(false);
    }
    let arg = list_nth(fe.ptrs[0].cast(), 0)?;
    let mut sr = requests::Sublinks::default();
    sr.arg0 = arg;
    if sr.execute()?.u64s[0] != 0 || safety_flag(4, arg, ptr::null(), 1)? {
        return Ok(false);
    }
    bms_is_empty(pull_varnos_of_level(ptr::null_mut(), arg.cast(), 0)?.cast())
}
pub fn lk_rte_ok(
    sub: *const sift_abi::handles::Query,
    rte_ptr: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let rte = node_inspect(rte_ptr.cast())?;
    Ok(rte.i32s[0] == RTE_RELATION
        && matches!(
            rte.i32s[1],
            RELKIND_RELATION | RELKIND_PARTITIONED_TABLE | RELKIND_MATVIEW
        )
        && rte.ptrs[2].is_null()
        && rte.i32s[3] == 0
        && rte.ptrs[3].is_null()
        && !safety_flag(13, sub.cast(), rte_ptr.cast(), 0)?)
}
#[repr(C)]
struct StripNullingCtx {
    join_rti: u32,
    depth: i32,
}
unsafe extern "C" fn strip_nulling_cb(
    n: *mut sift_abi::PgNode,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let res = (|| -> Result<*mut sift_abi::PgNode, SiftError> {
        if n.is_null() {
            return Ok(ptr::null_mut());
        }
        let c = unsafe { &mut *ctx.cast::<StripNullingCtx>() };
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
            mr.u32s[0] = if c.join_rti > 0 && ni.i32s[0] == c.depth {
                c.join_rti
            } else {
                0
            };
            mr.arg0 = phv;
            mr.arg1 = inner;
            mr.execute(36)?;
            return Ok(phv);
        }
        if ni.tag == TAG_QUERY {
            c.depth += 1;
            let mut mr = requests::Mutate::default();
            mr.i32s[0] = 1;
            mr.arg0 = n.cast();
            mr.arg1 = (strip_nulling_cb as *mut u8).cast();
            mr.arg2 = ctx.cast();
            let q = mr.execute();
            c.depth -= 1;
            return Ok(q?.arg0);
        }
        mutator_recurse(n.cast(), (strip_nulling_cb as *mut u8).cast(), ctx.cast())
    })();
    unsafe { cb_finish((res).map(|p| p.cast()), n.cast(), st, err) }
}
fn run_strip_nulling(
    n: *mut sift_abi::PgNode,
    c: &mut StripNullingCtx,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let out =
        unsafe { strip_nulling_cb(n.cast(), core::ptr::from_mut(c).cast(), &mut st, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    Ok(out.cast())
}
pub fn op_strict(opno: u32) -> Result<bool, SiftError> {
    let mut r = requests::OperatorInfo::default();
    r.u32s[0] = opno;
    Ok(r.execute(11)?.u64s[0] != 0)
}
fn func_strict(fnid: u32) -> Result<bool, SiftError> {
    let mut r = requests::FunctionInfo::default();
    r.u32s[0] = fnid;
    Ok(r.execute(12)?.u64s[0] != 0)
}
fn clause_null_on_rel(expr: *const sift_abi::PgNode, lk_rti: u32) -> Result<bool, SiftError> {
    if expr.is_null() {
        return Ok(false);
    }
    let ni = node_inspect(expr.cast())?;
    if ni.tag == TAG_RELABELTYPE {
        return clause_null_on_rel(ni.ptrs[0].cast(), lk_rti);
    }
    if ni.tag == TAG_VAR {
        return Ok(ni.i32s[0] as u32 == lk_rti && ni.i32s[2] == 0 && ni.i32s[1] > 0);
    }
    if ni.tag == TAG_BOOLEXPR {
        let alen = list_len(ni.ptrs[0].cast())?;
        if ni.i32s[0] == NOT_EXPR {
            return Ok(
                alen > 0 && clause_null_on_rel(list_nth(ni.ptrs[0].cast(), 0)?.cast(), lk_rti)?
            );
        }
        if ni.i32s[0] == AND_EXPR || ni.i32s[0] == OR_EXPR {
            for i in 0..alen {
                if !clause_null_on_rel(list_nth(ni.ptrs[0].cast(), i)?.cast(), lk_rti)? {
                    return Ok(false);
                }
            }
            return Ok(alen > 0);
        }
        return Ok(false);
    }
    if ni.tag == TAG_OPEXPR || ni.tag == TAG_FUNCEXPR {
        let strict = if ni.tag == TAG_OPEXPR {
            op_strict(ni.u32s[0])?
        } else {
            func_strict(ni.u32s[0])?
        };
        if !strict {
            return Ok(false);
        }
        for i in 0..list_len(ni.ptrs[0].cast())? {
            if clause_null_on_rel(list_nth(ni.ptrs[0].cast(), i)?.cast(), lk_rti)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
fn clause_rejects_null_rel(
    clause: *const sift_abi::PgNode,
    lk_rti: u32,
) -> Result<bool, SiftError> {
    if clause_null_on_rel(clause, lk_rti)? || clause.is_null() {
        return Ok(!clause.is_null());
    }
    let ni = node_inspect(clause.cast())?;
    if ni.tag == TAG_RELABELTYPE {
        return clause_rejects_null_rel(ni.ptrs[0].cast(), lk_rti);
    }
    if ni.tag == TAG_BOOLEXPR {
        let alen = list_len(ni.ptrs[0].cast())?;
        if ni.i32s[0] == AND_EXPR {
            for i in 0..alen {
                if clause_rejects_null_rel(list_nth(ni.ptrs[0].cast(), i)?.cast(), lk_rti)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if ni.i32s[0] == OR_EXPR {
            for i in 0..alen {
                if !clause_rejects_null_rel(list_nth(ni.ptrs[0].cast(), i)?.cast(), lk_rti)? {
                    return Ok(false);
                }
            }
            return Ok(alen > 0);
        }
        if ni.i32s[0] == NOT_EXPR {
            return Ok(
                alen > 0 && clause_null_on_rel(list_nth(ni.ptrs[0].cast(), 0)?.cast(), lk_rti)?
            );
        }
        return Ok(false);
    }
    if ni.tag == TAG_NULLTEST {
        return Ok(ni.i32s[1] == 0
            && ni.i32s[0] == IS_NOT_NULL
            && clause_null_on_rel(ni.ptrs[0].cast(), lk_rti)?);
    }
    if ni.tag == TAG_BOOLEANTEST {
        if ni.i32s[0] == IS_TRUE {
            return clause_rejects_null_rel(ni.ptrs[0].cast(), lk_rti);
        }
        if ni.i32s[0] == IS_FALSE || ni.i32s[0] == IS_NOT_UNKNOWN {
            return clause_null_on_rel(ni.ptrs[0].cast(), lk_rti);
        }
        return Ok(false);
    }
    if ni.tag == TAG_SAOP {
        if ni.i32s[0] == 0 || list_len(ni.ptrs[0].cast())? != 2 {
            return Ok(false);
        }
        return Ok((op_strict(ni.u32s[0])?
            && clause_null_on_rel(list_nth(ni.ptrs[0].cast(), 0)?.cast(), lk_rti)?)
            || clause_null_on_rel(list_nth(ni.ptrs[0].cast(), 1)?.cast(), lk_rti)?);
    }
    Ok(false)
}
pub fn make_array_saop(
    e_var: *const sift_abi::handles::Var,
    eq_opno: u32,
    inputcollid: u32,
    arr_q: *mut sift_abi::handles::Query,
    location: i32,
) -> Result<*mut sift_abi::handles::ScalarArrayOpExpr, SiftError> {
    let mut r = requests::EditNode::default();
    r.i32s[0] = 1;
    r.i32s[1] = location;
    r.u32s[0] = eq_opno;
    r.u32s[1] = inputcollid;
    r.arg0 = e_var.cast_mut().cast();
    r.arg1 = arr_q.cast();
    Ok(r.execute(35)?.arg0.cast())
}
fn remap_lk_node(
    node: *mut sift_abi::PgNode,
    lk_rti: u32,
    sn: &mut StripNullingCtx,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut c = requests::ChangeVars::default();
    c.arg0 = node.cast();
    c.u32s[0] = lk_rti;
    c.u32s[1] = 1;
    c.execute()?;
    run_strip_nulling(node.cast(), sn)
}
struct BuildArraySaopArgs {
    e_var: *const sift_abi::handles::Var,
    eq_opno: u32,
    inputcollid: u32,
    lk_expr: *const sift_abi::PgNode,
    lk_rte: *mut sift_abi::PgNode,
    sub_rteperminfos: *mut sift_abi::handles::Query,
    lk_rti: u32,
    join_rti: u32,
    lk_quals: *mut sift_abi::PgList,
}
fn build_array_saop(
    BuildArraySaopArgs {
        e_var,
        eq_opno,
        inputcollid,
        lk_expr,
        lk_rte,
        sub_rteperminfos,
        lk_rti,
        join_rti,
        lk_quals,
    }: BuildArraySaopArgs,
) -> Result<*mut sift_abi::handles::ScalarArrayOpExpr, SiftError> {
    let lk_copy = pg_copy(lk_rte.cast())?;
    let mut sn = StripNullingCtx { join_rti, depth: 0 };
    let mut quals = remap_lk_node(pg_copy(lk_quals.cast())?.cast(), lk_rti, &mut sn)?;
    let target = remap_lk_node(pg_copy(lk_expr.cast())?.cast(), lk_rti, &mut sn)?;
    let mut nr = requests::EditNode::default();
    nr.i32s[0] = 2;
    nr.i32s[1] = IS_NOT_NULL;
    nr.arg0 = pg_copy(target)?;
    let nonnull = nr.execute(35)?.arg0;
    quals = lappend(quals, nonnull)?;
    let lk_info = node_inspect(lk_rte.cast())?;
    let perm_idx = lk_info.i32s[7];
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
        let mut pr = requests::Permissions::default();
        pr.arg0 = sub_rteperminfos.cast();
        pr.arg1 = lk_rte.cast();
        list_make1(pg_copy(pr.execute()?.arg0)?)?
    };
    let mut ter = requests::TargetEntry::default();
    ter.arg0 = target;
    ter.i32s[0] = 1;
    ter.arg1 = c"k".as_ptr().cast_mut().cast();
    let te = ter.execute()?.arg0;
    let mut qr = requests::PlanAction::default();
    qr.arg0 = lk_copy;
    qr.arg1 = perms;
    qr.arg2 = make_ands_explicit(quals.cast())?.cast();
    qr.arg3 = list_make1(te)?;
    let arr_q = qr.execute(54)?.arg0;
    make_array_saop(e_var, eq_opno, inputcollid, arr_q.cast(), -1)
}
fn match_join_eq(
    c: *mut sift_abi::PgNode,
    fn_rti: u32,
    lk_rti: u32,
) -> Result<Option<(*mut sift_abi::PgNode, *mut sift_abi::PgNode, u32, u32)>, SiftError> {
    let op = node_inspect(c.cast())?;
    let mut sr = requests::Sublinks::default();
    sr.arg0 = c.cast();
    if op.tag != TAG_OPEXPR
        || list_len(op.ptrs[0].cast())? != 2
        || sr.execute()?.u64s[0] != 0
        || safety_flag(4, c.cast(), ptr::null(), 0)?
        || !safety_flag(1, c.cast(), ptr::null(), 0)?
    {
        return Ok(None);
    }
    let l = list_nth(op.ptrs[0].cast(), 0)?;
    let r = list_nth(op.ptrs[0].cast(), 1)?;
    let ln = node_inspect(l)?;
    let rn = node_inspect(r)?;
    let (e_var, e_vtype, lk_expr, opno) = if ln.tag == TAG_VAR
        && ln.i32s[0] as u32 == fn_rti
        && ln.i32s[2] == 0
        && ln.i32s[1] > 0
    {
        let Some(rv) = lookup_var_of(r.cast())? else {
            return Ok(None);
        };
        if rv.i32s[0] as u32 != lk_rti || rv.i32s[2] != 0 || rv.i32s[1] <= 0 {
            return Ok(None);
        }
        (l, ln.u32s[0], r, op.u32s[0])
    } else if rn.tag == TAG_VAR && rn.i32s[0] as u32 == fn_rti && rn.i32s[2] == 0 && rn.i32s[1] > 0
    {
        let Some(lv) = lookup_var_of(l.cast())? else {
            return Ok(None);
        };
        if lv.i32s[0] as u32 != lk_rti || lv.i32s[2] != 0 || lv.i32s[1] <= 0 {
            return Ok(None);
        }
        let comm = get_commutator(op.u32s[0])?;
        if comm == 0 {
            return Ok(None);
        }
        (r, rn.u32s[0], l, comm)
    } else {
        return Ok(None);
    };
    if !join_op_ok(e_vtype, lk_expr.cast(), opno)? {
        return Ok(None);
    }
    if is_text_type(e_vtype) && !text_bytes_equal(op.u32s[3])? {
        return Ok(None);
    }
    Ok(Some((e_var, lk_expr, opno, op.u32s[3])))
}
fn rel_use_walk(
    n: *const sift_abi::PgNode,
    fn_rti: u32,
    lk_rti: u32,
    join_rti: u32,
    has_fn: &mut bool,
    has_lk: &mut bool,
    has_join: &mut bool,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    let ni = node_inspect(n.cast())?;
    if ni.tag == TAG_VAR {
        if ni.i32s[2] == 0 {
            let vn = ni.i32s[0] as u32;
            *has_fn |= vn == fn_rti;
            *has_lk |= vn == lk_rti;
            *has_join |= join_rti > 0 && vn == join_rti;
        }
        return Ok(());
    }
    let kids = node_children(n.cast())?;
    for i in 0..list_len(kids.cast())? {
        rel_use_walk(
            list_nth(kids.cast(), i)?.cast(),
            fn_rti,
            lk_rti,
            join_rti,
            has_fn,
            has_lk,
            has_join,
        )?;
    }
    Ok(())
}
pub fn try_rewrite_join(sub: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let qn = node_inspect(sub.cast())?;
    let jt = node_inspect(qn.ptrs[0].cast_const().cast())?;
    let flen = list_len(jt.ptrs[0].cast())?;
    let rtable = qn.ptrs[1];
    let mut jtype = JOIN_INNER;
    let mut join_rti = 0u32;
    let mut fn_rti;
    let mut lk_rti;
    let mut on_quals = ptr::null_mut();
    if flen == 1 && node_inspect(list_nth(jt.ptrs[0].cast(), 0)?)?.tag == TAG_JOINEXPR {
        let j = node_inspect(list_nth(jt.ptrs[0].cast(), 0)?)?;
        let la = node_inspect(j.ptrs[0].cast_const().cast())?;
        let ra = node_inspect(j.ptrs[1].cast_const().cast())?;
        if (j.i32s[0] != JOIN_INNER && j.i32s[0] != JOIN_LEFT)
            || la.tag != TAG_RTR
            || ra.tag != TAG_RTR
        {
            return Ok(false);
        }
        jtype = j.i32s[0];
        join_rti = j.i32s[1] as u32;
        fn_rti = la.i32s[0] as u32;
        lk_rti = ra.i32s[0] as u32;
        if !j.ptrs[2].is_null() {
            on_quals = make_ands_implicit(j.ptrs[2].cast())?;
        }
        if jtype == JOIN_INNER
            && node_inspect(list_nth(rtable.cast(), (fn_rti - 1) as i32)?)?.i32s[0] != RTE_FUNCTION
        {
            core::mem::swap(&mut fn_rti, &mut lk_rti);
        }
    } else if flen == 2 {
        let r0 = node_inspect(list_nth(jt.ptrs[0].cast(), 0)?)?;
        let r1 = node_inspect(list_nth(jt.ptrs[0].cast(), 1)?)?;
        if r0.tag != TAG_RTR || r1.tag != TAG_RTR {
            return Ok(false);
        }
        fn_rti = r0.i32s[0] as u32;
        lk_rti = r1.i32s[0] as u32;
        if node_inspect(list_nth(rtable.cast(), (fn_rti - 1) as i32)?)?.i32s[0] != RTE_FUNCTION {
            core::mem::swap(&mut fn_rti, &mut lk_rti);
        }
    } else {
        return Ok(false);
    }
    let fn_rte = list_nth(rtable.cast(), (fn_rti - 1) as i32)?;
    let lk_rte = list_nth(rtable.cast(), (lk_rti - 1) as i32)?;
    if !fn_rte_ok(fn_rte.cast())? || !lk_rte_ok(sub.cast(), lk_rte.cast())? {
        return Ok(false);
    }
    let where_quals = if !jt.ptrs[1].is_null() {
        make_ands_implicit(jt.ptrs[1].cast())?
    } else {
        ptr::null_mut()
    };
    let all_quals = list_concat(list_copy(on_quals.cast())?, where_quals.cast())?;
    let mut lk_quals = ptr::null_mut();
    let mut elem_quals = ptr::null_mut();
    let mut eq_match: Option<(*mut sift_abi::PgNode, *mut sift_abi::PgNode, u32, u32)> = None;
    for i in 0..list_len(all_quals.cast())? {
        let c = list_nth(all_quals.cast(), i)?;
        let mut sr = requests::Sublinks::default();
        sr.arg0 = c;
        if sr.execute()?.u64s[0] != 0 {
            return Ok(false);
        }
        let (mut has_fn, mut has_lk, mut has_join) = (false, false, false);
        rel_use_walk(
            c.cast(),
            fn_rti,
            lk_rti,
            join_rti,
            &mut has_fn,
            &mut has_lk,
            &mut has_join,
        )?;
        if has_join || safety_flag(4, c, ptr::null(), 1)? {
            return Ok(false);
        }
        if has_lk {
            if has_fn {
                if eq_match.is_some() {
                    return Ok(false);
                }
                eq_match = match_join_eq(c.cast(), fn_rti, lk_rti)?;
                if eq_match.is_none() {
                    return Ok(false);
                }
            } else {
                if safety_flag(4, c, ptr::null(), 0)?
                    || contain_volatile(c)?
                    || safety_flag(10, sub.cast(), c, 0)?
                {
                    return Ok(false);
                }
                lk_quals = lappend(lk_quals, c)?;
            }
        } else {
            elem_quals = lappend(elem_quals, c)?;
        }
    }
    let Some((e_var, lk_expr, eq_opno, collid)) = eq_match else {
        return Ok(false);
    };
    if jtype == JOIN_LEFT {
        let mut strict = false;
        for i in 0..list_len(where_quals.cast())? {
            strict |= clause_rejects_null_rel(list_nth(where_quals.cast(), i)?.cast(), lk_rti)?;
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
    let saop = build_array_saop(BuildArraySaopArgs {
        e_var: e_var.cast(),
        eq_opno,
        inputcollid: collid,
        lk_expr: lk_expr.cast(),
        lk_rte: lk_rte.cast(),
        sub_rteperminfos: qn.ptrs[5].cast(),
        lk_rti,
        join_rti,
        lk_quals: lk_quals.cast(),
    })?;
    elem_quals = run_strip_nulling(elem_quals, &mut sn)?;
    let mut fe_req = requests::FromExpression::default();
    fe_req.arg0 = list_make1(fn_rtr)?;
    fe_req.arg1 = make_ands_explicit(lappend(elem_quals, saop.cast())?.cast())?.cast();
    let new_jt = fe_req.execute()?.arg0;
    let mut lkr = requests::EditNode::default();
    lkr.i32s[0] = 9;
    lkr.i32s[1] = 1;
    lkr.i32s[2] = 0;
    lkr.arg0 = lk_rte;
    lkr.execute(36)?;
    if join_rti > 0 {
        let jrte = list_nth(rtable.cast(), (join_rti - 1) as i32)?;
        let mut jrr = requests::EditNode::default();
        jrr.i32s[0] = 9;
        jrr.i32s[1] = 1 | 4;
        jrr.i32s[2] = 0;
        jrr.i32s[4] = JOIN_INNER;
        jrr.arg0 = jrte;
        jrr.execute(36)?;
    }
    let c1 = make_const(INT4OID, -1, 0, 4, 1, false, true)?;
    let mut ter = requests::TargetEntry::default();
    ter.arg0 = c1;
    ter.i32s[0] = 1;
    let te = ter.execute()?.arg0;
    let mut qr = requests::EditNode::default();
    qr.i32s[0] = 8;
    qr.i32s[1] = 1 | 2 | 4;
    qr.i32s[2] = 1;
    qr.arg0 = sub.cast();
    qr.arg1 = new_jt;
    qr.arg2 = list_make1(te)?;
    qr.execute(36)?;
    Ok(true)
}
