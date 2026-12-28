#[cfg(feature = "host-pg")]
pub mod inits;
#[cfg(feature = "host-pg")]
pub mod lookup;
#[cfg(feature = "host-pg")]
pub mod plan;
use crate::hooks::{
    SiftRsUnExistsSubplanFlagsOkArgs, sift_rs_un_exists_cmp_op, sift_rs_un_exists_find_param,
    sift_rs_un_exists_outer_cmp_types_ok, sift_rs_un_exists_subplan_flags_ok,
};
use crate::plan::abi::join::{CSiftAggElemRte, CSiftAggExistsTestDim};
use crate::plan::abi::unnest::{
    CSiftAggExistsSplit, EXISTS_SUBLINK, IS_TRUE, NOT_EXPR, OR_EXPR, PARAM_EXEC, RELOPT_BASEREL,
    vatt_is_json,
};
use crate::plan::unnest::elements_quals::{
    UnnestElemClauseExecInnerArgs, elem_qual_inner, unnest_elem_clause_exec_inner,
};
use crate::plan::unnest::exists::inits::{
    exists_collect_inits_inner, exists_has_subplan_param_inner,
};
pub use crate::plan::unnest::exists::plan::{
    UnnestTestInfoInnerArgs, unnest_test_info_inner, unnest_test_ri_inner,
    unnest_tests_beside_inner,
};
use crate::plan::unnest::host::UNNEST_TAG_AGGREF as TAG_AGGREF;
use crate::plan::unnest::host::UNNEST_TAG_BOOLEANTEST as TAG_BOOLEANTEST;
use crate::plan::unnest::host::UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR;
use crate::plan::unnest::host::UNNEST_TAG_CASEEXPR as TAG_CASEEXPR;
use crate::plan::unnest::host::UNNEST_TAG_OPEXPR as TAG_OPEXPR;
use crate::plan::unnest::host::UNNEST_TAG_PARAM as TAG_PARAM;
use crate::plan::unnest::host::UNNEST_TAG_SUBPLAN as TAG_SUBPLAN;
use crate::plan::unnest::host::UNNEST_TAG_VAR as TAG_VAR;
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    bms_is_empty, cb_finish, get_commutator, get_negator, lappend, list_len, list_make1,
    list_make2, list_member_ptr, list_nth, list_nth_int, make_ands_explicit, make_ands_implicit,
    mcxt_alloc, mcxt_current, mutator_recurse, node_children, node_inspect, pg_copy, pg_equal,
};
use crate::plan::unnest::host_plan::{agg_plan_view, safety_flag};
use crate::plan::unnest::jsonb::unnest_exists_rte_inner;
use crate::plan::unnest::path::{unnest_path_call_inner, unnest_path_members_inner};
use crate::plan::unnest::test_eval::unnest_or_arms_inner;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostPlannerInfo, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{
    CSiftAggXCmp, CSiftAggXTest, SIFT_AGG_MAX_FCOLS, SIFT_AGG_XCMPS, SIFT_AGG_XELEM_COLS,
    SIFT_AGG_XSTREAMS, SIFT_AGG_XTESTS,
};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::core_filter_eval::CSiftClause;
pub const EXISTS_ROW_OPERATORS: f64 = 50.0;
pub const VECTOR_TEST_ROW_OPERATORS: f64 = 8.0;
#[repr(C)]
#[derive(Debug)]
pub struct TestCand {
    pub node: *const sift_abi::PgNode,
    pub negated: bool,
    pub r#where: *const sift_abi::handles::RestrictInfo,
    pub sp: *const sift_abi::handles::SubPlan,
    pub sub: *const sift_abi::HostPlannerInfo,
    pub td: *const CSiftAggExistsTestDim,
    pub bind: *const sift_abi::handles::CaseExpr,
    pub value: *const sift_abi::handles::Const,
}
#[repr(C)]
#[derive(Debug)]
pub struct TestBuilt {
    pub cand: *const TestCand,
    pub index: c_int,
    pub test: CSiftAggXTest,
    pub quals: *mut sift_abi::PgList,
    pub ors: *mut sift_abi::PgList,
    pub parts: *mut sift_abi::PgList,
    pub heap: *mut HostRel,
    pub map: [c_int; SIFT_AGG_XELEM_COLS],
    pub elem_rel: *mut sift_abi::HostRelOptInfo,
}
#[derive(Debug)]
pub struct TestStreams {
    pub n: usize,
    pub nfixed: usize,
    pub rte: [CSiftAggElemRte; SIFT_AGG_XSTREAMS],
}
impl TestStreams {
    pub fn new() -> Self {
        Self {
            n: 0,
            nfixed: 0,
            rte: [CSiftAggElemRte::default(); SIFT_AGG_XSTREAMS],
        }
    }
}
pub fn sub_rel(
    sub: *const sift_abi::HostPlannerInfo,
) -> Result<*mut sift_abi::HostRelOptInfo, SiftError> {
    let mut pr = requests::PlannerInfo::default();
    pr.arg0 = sub.cast_mut().cast();
    let sz = pr.execute()?.i32s[0];
    let mut one: *mut u8 = core::ptr::null_mut();
    for r in 1..sz {
        let mut srr = requests::PlannerRelation::default();
        srr.arg0 = sub.cast_mut().cast();
        srr.i32s[0] = 0;
        srr.i32s[1] = r;
        let rel = srr.execute()?.arg0;
        if rel.is_null() {
            continue;
        }
        let mut rr = requests::RelationPaths::default();
        rr.arg0 = rel;
        if !one.is_null() || rr.execute()?.i32s[1] != RELOPT_BASEREL {
            return Ok(ptr::null_mut());
        }
        one = rel.cast();
    }
    Ok(one.cast())
}
fn exists_subplan(
    root: *const HostPlannerInfo,
    n: *const sift_abi::PgNode,
    sub_out: &mut *const HostPlannerInfo,
) -> Result<*const sift_abi::handles::SubPlan, SiftError> {
    let sp = node_inspect(n.cast())?;
    if sp.tag != TAG_SUBPLAN
        || sp.i32s[0] != EXISTS_SUBLINK
        || sp.i32s[1] != 0
        || !sp.ptrs[0].is_null()
        || sp.ptrs[2].is_null()
        || list_len(sp.ptrs[2].cast())? != list_len(sp.ptrs[1].cast())?
    {
        return Ok(ptr::null());
    }
    let mut pr = requests::PlannerInfo::default();
    pr.arg0 = root.cast_mut().cast();
    let subroots = pr.execute()?.arg1;
    let sub = list_nth(subroots.cast(), sp.i32s[2] - 1)?;
    *sub_out = sub.cast();
    let mut spr = requests::PlannerInfo::default();
    spr.arg0 = sub;
    let q = node_inspect(spr.execute()?.arg0)?;
    let fl = q.u32s[0];
    if !sift_rs_un_exists_subplan_flags_ok(SiftRsUnExistsSubplanFlagsOkArgs {
        has_sub_rel: !sub_rel(sub.cast())?.is_null(),
        has_aggs: (fl & 1) != 0,
        has_window_funcs: (fl & 2) != 0,
        has_target_srfs: (fl & 4) != 0,
        has_group_clause: (fl & 64) != 0,
        has_having_qual: (fl & 256) != 0,
        has_limit_count: (fl & 512) != 0,
        has_limit_offset: (fl & 1024) != 0,
        has_distinct_clause: (fl & 2048) != 0,
        has_row_marks: (fl & 4096) != 0,
        has_set_ops: (fl & 8192) != 0,
        has_cte_list: (fl & 16384) != 0,
    }) {
        return Ok(ptr::null());
    }
    Ok(n.cast())
}
fn phv_unwrap(
    root: *const HostPlannerInfo,
    c: *const sift_abi::PgNode,
) -> Result<*const sift_abi::PgNode, SiftError> {
    let mut r = requests::PlanAction::default();
    r.arg0 = root.cast_mut().cast();
    r.arg1 = c.cast_mut();
    Ok(r.execute(36)?.arg0)
}
pub fn test_node(
    root: *const HostPlannerInfo,
    c_in: *const sift_abi::PgNode,
    table: bool,
    negated: &mut bool,
) -> Result<*const sift_abi::PgNode, SiftError> {
    let mut c = phv_unwrap(root, c_in.cast())?;
    let mut cn = node_inspect(c)?;
    if cn.tag == TAG_BOOLEANTEST && cn.i32s[0] == IS_TRUE {
        c = phv_unwrap(root, cn.ptrs[0].cast_const().cast())?;
        cn = node_inspect(c)?;
    }
    *negated = cn.tag == TAG_BOOLEXPR && cn.i32s[0] == NOT_EXPR;
    if *negated {
        c = phv_unwrap(root, list_nth(cn.ptrs[0].cast(), 0)?)?;
        cn = node_inspect(c)?;
    }
    if cn.tag == TAG_SUBPLAN || unnest_path_call_inner(c, table)? {
        Ok(c.cast())
    } else {
        Ok(ptr::null())
    }
}
fn cand_of(
    root: *const HostPlannerInfo,
    clause: *const sift_abi::PgNode,
    table: bool,
    r#where: *const sift_abi::handles::RestrictInfo,
    aggplan_for_pres: *const sift_abi::handles::SiftAggRel,
    test_dims: *const sift_abi::PgList,
) -> Result<*mut TestCand, SiftError> {
    let c = mcxt_alloc(ptr::null_mut(), size_of::<TestCand>(), true)?.cast::<TestCand>();
    unsafe {
        (*c).node = test_node(root, clause.cast(), table, &mut (*c).negated)?.cast();
        (*c).r#where = r#where.cast();
        let td = if !r#where.is_null() {
            let mut r = requests::PlanAction::default();
            r.arg0 = test_dims.cast_mut().cast();
            r.arg1 = r#where.cast_mut().cast();
            r.execute(41)?.arg0.cast::<CSiftAggExistsTestDim>()
        } else if !(*c).node.is_null() && node_inspect((*c).node.cast())?.tag == TAG_SUBPLAN {
            let mut r = requests::PlanAction::default();
            r.arg0 = test_dims.cast_mut().cast();
            r.arg1 = (*c).node.cast_mut().cast();
            r.execute(42)?.arg0.cast::<CSiftAggExistsTestDim>()
        } else {
            ptr::null()
        };
        (*c).td = td;
        if !td.is_null() {
            let ri = (*td).ri;
            let bad_ri = if !ri.is_null() {
                let rin = node_inspect(ri.cast())?;
                rin.i32s[1] == 0
                    || rin.i32s[2] != 0
                    || ((*c).negated && !bms_is_empty(rin.ptrs[1].cast())?)
            } else {
                false
            };
            if bad_ri || (*c).node.is_null() || node_inspect((*c).node.cast())?.tag != TAG_SUBPLAN {
                return Ok(ptr::null_mut());
            }
            (*c).sp = (*td).sp;
            (*c).sub = (*td).sub;
            return Ok(c);
        }
        if (*c).node.is_null() {
            return Ok(ptr::null_mut());
        }
        if node_inspect((*c).node.cast())?.tag == TAG_SUBPLAN {
            (*c).sp = exists_subplan(root, (*c).node.cast(), &mut (*c).sub)?.cast();
            if (*c).sp.is_null() {
                return Ok(ptr::null_mut());
            }
        }
        if !aggplan_for_pres.is_null() && (*c).sp.is_null() {
            let mut pr = requests::PlanTarget::default();
            pr.arg0 = aggplan_for_pres.cast_mut().cast();
            pr.arg1 = (*c).node.cast_mut().cast();
            if pr.execute(46)?.i32s[0] != 0 {
                return Ok(ptr::null_mut());
            }
        }
        Ok(c)
    }
}
fn case_conds_walk(
    n: *const sift_abi::PgNode,
    filters: &mut *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    let ni = node_inspect(n.cast())?;
    if ni.tag == TAG_CASEEXPR {
        for i in 0..list_len(ni.ptrs[1].cast())? {
            let w = node_inspect(list_nth(ni.ptrs[1].cast(), i)?)?;
            *filters = lappend(*filters, w.ptrs[0].cast())?;
        }
    }
    let kids = node_children(n.cast())?;
    for i in 0..list_len(kids.cast())? {
        case_conds_walk(list_nth(kids.cast(), i)?.cast(), filters)?;
    }
    Ok(())
}
fn collect_filters_walk(
    n: *const sift_abi::PgNode,
    filters: &mut *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    let ni = node_inspect(n.cast())?;
    if ni.tag == TAG_CASEEXPR {
        for i in 0..list_len(ni.ptrs[1].cast())? {
            let w = node_inspect(list_nth(ni.ptrs[1].cast(), i)?)?;
            *filters = lappend(*filters, w.ptrs[0].cast())?;
        }
    }
    if ni.tag != TAG_AGGREF {
        let kids = node_children(n.cast())?;
        for i in 0..list_len(kids.cast())? {
            collect_filters_walk(list_nth(kids.cast(), i)?.cast(), filters)?;
        }
        return Ok(());
    }
    if !ni.ptrs[1].is_null() {
        *filters = lappend(*filters, ni.ptrs[1].cast())?;
    }
    case_conds_walk(ni.ptrs[0].cast(), filters)
}
fn filter_cands(
    root: *const HostPlannerInfo,
    clause: *mut sift_abi::PgNode,
    table: bool,
    mut cands: *mut sift_abi::PgList,
    aggplan_for_pres: *const sift_abi::handles::SiftAggRel,
    test_dims: *const sift_abi::PgList,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let conjs = make_ands_implicit(clause.cast())?;
    for i in 0..list_len(conjs.cast())? {
        let conj = list_nth(conjs.cast(), i)?;
        let cn = node_inspect(conj)?;
        let is_or = cn.tag == TAG_BOOLEXPR && cn.i32s[0] == OR_EXPR;
        let c = if is_or {
            ptr::null_mut()
        } else {
            cand_of(
                root,
                conj.cast(),
                table,
                ptr::null(),
                aggplan_for_pres,
                test_dims,
            )?
        };
        if is_or {
            for ai in 0..list_len(cn.ptrs[0].cast())? {
                cands = filter_cands(
                    root,
                    list_nth(cn.ptrs[0].cast(), ai)?.cast(),
                    table,
                    cands,
                    aggplan_for_pres,
                    test_dims,
                )?
                .cast();
            }
        } else if c.is_null() {
            cands = member_cands(
                root,
                conj.cast(),
                table,
                cands.cast(),
                aggplan_for_pres,
                test_dims,
            )?
            .cast();
        }
        if !c.is_null() {
            let mut seen = false;
            for oi in 0..list_len(cands.cast_const().cast())? {
                let o = unsafe { &*list_nth(cands.cast_const().cast(), oi)?.cast::<TestCand>() };
                let cnode = unsafe { (*c).node };
                if o.r#where.is_null() && o.bind.is_null() && pg_equal(o.node.cast(), cnode.cast())?
                {
                    seen = true;
                }
            }
            if !seen {
                cands = lappend(cands.cast(), c.cast())?.cast();
            }
        }
    }
    Ok(cands.cast())
}
fn where_or_cands(
    root: *const HostPlannerInfo,
    clause: *mut sift_abi::PgNode,
    table: bool,
    mut cands: *mut sift_abi::PgList,
    aggplan_for_pres: *const sift_abi::handles::SiftAggRel,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let sub = filter_cands(
        root,
        clause,
        table,
        ptr::null_mut(),
        aggplan_for_pres,
        ptr::null(),
    )?;
    for i in 0..list_len(sub.cast())? {
        let c_ptr = list_nth(sub.cast(), i)?.cast::<TestCand>();
        let c = unsafe { &*c_ptr };
        let mut seen = !c.sp.is_null();
        for oi in 0..list_len(cands.cast_const().cast())? {
            let o = unsafe { &*list_nth(cands.cast_const().cast(), oi)?.cast::<TestCand>() };
            if o.r#where.is_null() && o.bind.is_null() && pg_equal(o.node.cast(), c.node.cast())? {
                seen = true;
            }
        }
        if !seen {
            cands = lappend(cands.cast(), c_ptr.cast())?.cast();
        }
    }
    Ok(cands.cast())
}
fn member_cands(
    root: *const HostPlannerInfo,
    n: *mut sift_abi::PgNode,
    table: bool,
    mut cands: *mut sift_abi::PgList,
    aggplan_for_pres: *const sift_abi::handles::SiftAggRel,
    test_dims: *const sift_abi::PgList,
) -> Result<*mut sift_abi::PgList, SiftError> {
    if n.is_null() {
        return Ok(cands);
    }
    let mut rest = ptr::null_mut();
    let members = unnest_path_members_inner(n.cast(), &mut rest)?;
    if !members.is_null() {
        return filter_cands(
            root,
            make_ands_explicit(members.cast())?.cast(),
            table,
            cands.cast(),
            aggplan_for_pres,
            test_dims,
        );
    }
    let kids = node_children(n.cast())?;
    for i in 0..list_len(kids.cast())? {
        cands = member_cands(
            root,
            list_nth(kids.cast(), i)?.cast(),
            table,
            cands,
            aggplan_for_pres,
            test_dims,
        )?;
    }
    Ok(cands)
}
fn split_cands(
    root: *const HostPlannerInfo,
    splits: *const sift_abi::PgList,
    table: bool,
    mut cands: *mut sift_abi::PgList,
    aggplan_for_pres: *const sift_abi::handles::SiftAggRel,
) -> Result<*mut sift_abi::PgList, SiftError> {
    for si in 0..list_len(splits.cast())? {
        let sx_ptr = list_nth(splits.cast(), si)?.cast::<CSiftAggExistsSplit>();
        let sx = unsafe { &*sx_ptr };
        let mut vr = requests::PlanAction::default();
        vr.arg0 = sx_ptr.cast();
        let vals = vr.execute(11)?.arg0;
        for vi in 0..list_len(vals.cast())? {
            let value = list_nth(vals.cast(), vi)?;
            let c = cand_of(
                root,
                sx.sp.cast(),
                table,
                ptr::null(),
                aggplan_for_pres,
                ptr::null(),
            )?;
            if c.is_null() {
                return Ok(ptr::null_mut());
            }
            unsafe {
                (*c).bind = sx.inner;
                (*c).value = value.cast();
            }
            cands = lappend(cands.cast(), c.cast())?.cast();
        }
    }
    Ok(cands)
}
fn exists_unnest(
    root: *const HostPlannerInfo,
    n_in: *const sift_abi::PgNode,
    test_dims: *const sift_abi::PgList,
    one: &mut CSiftAggElemRte,
    raises: &mut bool,
) -> Result<bool, SiftError> {
    let mut neg = false;
    let n = test_node(root, n_in, false, &mut neg)?;
    if n.is_null() {
        return Ok(false);
    }
    if node_inspect(n.cast())?.tag == TAG_SUBPLAN {
        let mut r = requests::PlanAction::default();
        r.arg0 = test_dims.cast_mut().cast();
        r.arg1 = n.cast_mut().cast();
        let td = r.execute(42)?.arg0.cast::<CSiftAggExistsTestDim>();
        if !td.is_null() {
            *one = unsafe { (*td).rte };
            *raises = false;
            return Ok(true);
        }
    }
    let mut sub = ptr::null();
    let sp = exists_subplan(root, n.cast(), &mut sub)?;
    if sp.is_null() {
        return Ok(false);
    }
    let srel = sub_rel(sub.cast())?;
    let mut rr = requests::RelationPaths::default();
    rr.arg0 = srel.cast();
    let ri = rr.execute()?;
    *raises = safety_flag(7, sub.cast(), ri.arg3, 0)?;
    let mut rter = requests::PlannerRelation::default();
    rter.arg0 = sub.cast_mut().cast();
    rter.i32s[0] = 1;
    rter.u32s[0] = ri.i32s[0] as u32;
    let rte = rter.execute()?.arg0;
    unnest_exists_rte_inner(rte.cast(), sp.cast(), one)
}
fn test_first(
    root: *const HostPlannerInfo,
    f: *const sift_abi::PgNode,
    test_dims: *const sift_abi::PgList,
) -> Result<bool, SiftError> {
    let fn_node = node_inspect(f.cast())?;
    let args = if fn_node.tag == TAG_BOOLEXPR
        && (fn_node.i32s[0] == crate::plan::abi::unnest::AND_EXPR || fn_node.i32s[0] == OR_EXPR)
    {
        fn_node.ptrs[0]
    } else {
        ptr::null_mut()
    };
    let mut first = CSiftAggElemRte::default();
    let mut raises = false;
    let unnest = !args.is_null()
        && exists_unnest(
            root,
            list_nth(args.cast(), 0)?.cast(),
            test_dims,
            &mut first,
            &mut raises,
        )?;
    let mut ok = if args.is_null() {
        let mut neg = false;
        !test_node(root, f.cast(), false, &mut neg)?.is_null()
    } else {
        test_first(root, list_nth(args.cast(), 0)?.cast(), test_dims)?
    };
    for i in 1..list_len(args.cast())? {
        let a = list_nth(args.cast(), i)?;
        let mut one = CSiftAggElemRte::default();
        let mut r2 = false;
        let arm_ok = !crate::plan::unnest::host::contain_subplans(a.cast())?
            || (unnest
                && exists_unnest(root, a.cast(), test_dims, &mut one, &mut r2)?
                && !r2
                && one.r#fn == first.r#fn
                && pg_equal(one.array.cast(), first.array.cast())?
                && pg_equal(one.names.cast(), first.names.cast())?
                && pg_equal(one.types.cast(), first.types.cast())?);
        ok &= arm_ok;
    }
    Ok(ok)
}
fn filter_exists_ordered(
    root: *const HostPlannerInfo,
    filters: *const sift_abi::PgList,
    exprs: *mut sift_abi::PgNode,
    test_dims: *const sift_abi::PgList,
) -> Result<bool, SiftError> {
    let mut lr = requests::PlanAction::default();
    lr.arg0 = filters.cast_mut().cast();
    lr.arg1 = exprs.cast();
    let mut ordered = lr.execute(43)?.u64s[0] == 0;
    for i in 0..list_len(filters.cast())? {
        let f = list_nth(filters.cast(), i)?;
        ordered &= !crate::plan::unnest::host::contain_subplans(f.cast())?
            || test_first(root, f.cast(), test_dims)?;
    }
    Ok(ordered)
}
#[derive(Debug)]
pub struct CollectCandsArgs {
    pub root: *mut HostPlannerInfo,
    pub rel: *mut sift_abi::HostRel,
    pub out: *mut sift_abi::HostRelOptInfo,
    pub extra: *mut sift_abi::PgNode,
    pub or_arms: bool,
    pub table: bool,
    pub splits: *const sift_abi::PgList,
    pub aggplan_for_pres: *const sift_abi::handles::SiftAggRel,
    pub test_dims: *const sift_abi::PgList,
}
pub fn collect_cands(
    CollectCandsArgs {
        root,
        rel,
        out,
        extra,
        or_arms,
        table,
        splits,
        aggplan_for_pres,
        test_dims,
    }: CollectCandsArgs,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let mut cands = ptr::null_mut();
    let mut filters = ptr::null_mut();
    let mut rr = requests::RelationPaths::default();
    rr.arg0 = rel.cast();
    let br = rr.execute()?.arg3;
    for i in 0..list_len(br.cast())? {
        let ri_ptr = list_nth(br.cast(), i)?;
        let ri = node_inspect(ri_ptr)?;
        let c = if ri.i32s[0] != 0 {
            ptr::null_mut()
        } else {
            let mut gr = requests::PlanAction::default();
            gr.arg0 = root.cast();
            gr.arg1 = rel.cast();
            gr.arg2 = ri_ptr;
            let gq = gr.execute(44)?.arg0;
            cand_of(
                root,
                gq.cast(),
                table,
                ri_ptr.cast(),
                aggplan_for_pres,
                test_dims.cast(),
            )?
        };
        if !c.is_null() {
            cands = lappend(cands, c.cast())?;
        } else if or_arms && ri.i32s[0] == 0 {
            let cln = node_inspect(ri.ptrs[0].cast_const().cast())?;
            if cln.tag == TAG_BOOLEXPR && cln.i32s[0] == OR_EXPR {
                let wo = where_or_cands(
                    root,
                    ri.ptrs[0].cast(),
                    table,
                    cands.cast(),
                    aggplan_for_pres,
                )?;
                cands = member_cands(
                    root,
                    ri.ptrs[0].cast(),
                    table,
                    wo,
                    aggplan_for_pres,
                    test_dims.cast(),
                )?
                .cast();
            } else {
                cands = member_cands(
                    root,
                    ri.ptrs[0].cast(),
                    table,
                    cands.cast(),
                    aggplan_for_pres,
                    test_dims.cast(),
                )?
                .cast();
            }
        }
    }
    for i in 0..list_len(test_dims.cast())? {
        let td = unsafe { &*list_nth(test_dims.cast(), i)?.cast::<CSiftAggExistsTestDim>() };
        if !td.ri.is_null() {
            let rin = node_inspect(td.ri.cast())?;
            if rin.i32s[1] != 0
                && rin.i32s[2] == 0
                && bms_is_empty(rin.ptrs[1].cast())?
                && !list_member_ptr(br.cast(), td.ri.cast())?
            {
                let mut gr = requests::PlanAction::default();
                gr.arg0 = root.cast();
                gr.arg1 = rel.cast();
                gr.arg2 = td.ri.cast_mut().cast();
                let gq = gr.execute(44)?.arg0;
                let c = cand_of(
                    root,
                    gq.cast(),
                    table,
                    td.ri.cast(),
                    aggplan_for_pres,
                    test_dims.cast(),
                )?;
                if !c.is_null() {
                    cands = lappend(cands, c.cast())?;
                }
            }
        }
    }
    let mut or = requests::RelationPaths::default();
    or.arg0 = out.cast();
    let out_exprs = or.execute()?.arg5;
    collect_filters_walk(out_exprs.cast(), &mut filters)?;
    let mut pr = requests::PlannerInfo::default();
    pr.arg0 = root.cast();
    let parse = pr.execute()?.arg0;
    if (node_inspect(parse)?.u32s[0] & 64) != 0 {
        let mut gpr = requests::PlanAction::default();
        gpr.arg0 = root.cast();
        collect_filters_walk(gpr.execute(23)?.arg0.cast(), &mut filters)?;
    }
    let mut hr = requests::PathTarget::default();
    hr.arg0 = extra;
    let having = hr.execute()?.arg0;
    if !having.is_null() {
        collect_filters_walk(having.cast(), &mut filters)?;
    }
    for i in 0..list_len(filters.cast())? {
        let f = list_nth(filters.cast(), i)?;
        let fc = filter_cands(
            root,
            f.cast(),
            table,
            cands.cast(),
            aggplan_for_pres,
            test_dims.cast(),
        )?;
        cands = member_cands(
            root,
            f.cast(),
            table,
            fc,
            aggplan_for_pres,
            test_dims.cast(),
        )?
        .cast();
    }
    if !splits.is_null() {
        cands = split_cands(root, splits.cast(), table, cands.cast(), aggplan_for_pres)?.cast();
        if cands.is_null() {
            return Ok(ptr::null_mut());
        }
    }
    if filter_exists_ordered(
        root,
        filters.cast(),
        list_make2(out_exprs, having)?.cast(),
        test_dims.cast(),
    )? && (aggplan_for_pres.is_null() || list_len(cands.cast())? as usize <= SIFT_AGG_XTESTS)
    {
        Ok(cands.cast())
    } else {
        Ok(ptr::null_mut())
    }
}
fn cmp_op_of(opno: u32, op_out: &mut c_int) -> Result<bool, SiftError> {
    let neg = get_negator(opno)?;
    let mut os = [0i32; 16];
    let mut ns = [0i32; 16];
    let mut sr1 = requests::Strategies::default();
    sr1.u32s[0] = opno;
    let l1 = sr1.execute()?.arg0;
    let no = (list_len(l1.cast())? as usize).min(16);
    for i in 0..no {
        os[i] = list_nth_int(l1.cast(), i as i32)?;
    }
    let mut nn = 0usize;
    if neg != 0 {
        let mut sr2 = requests::Strategies::default();
        sr2.u32s[0] = neg;
        let l2 = sr2.execute()?.arg0;
        nn = (list_len(l2.cast())? as usize).min(16);
        for i in 0..nn {
            ns[i] = list_nth_int(l2.cast(), i as i32)?;
        }
    }
    Ok(sift_rs_un_exists_cmp_op(&os[..no], &ns[..nn], op_out))
}
unsafe fn outer_cmp(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    b: &TestBuilt,
    op_node: &crate::plan::unnest::host::SiftUnPgNode,
    out: &mut CSiftAggXCmp,
) -> Result<bool, SiftError> {
    let sp = node_inspect(unsafe { (*b.cand).sp.cast() })?;
    let mut l = list_nth(op_node.ptrs[0].cast(), 0)?;
    let mut r = list_nth(op_node.ptrs[0].cast(), 1)?;
    let mut opno = op_node.u32s[0];
    if node_inspect(l)?.tag == TAG_PARAM && node_inspect(r)?.tag == TAG_VAR {
        core::mem::swap(&mut l, &mut r);
        opno = get_commutator(opno)?;
    }
    let ln = node_inspect(l)?;
    let rn = node_inspect(r)?;
    let mut er = requests::RelationPaths::default();
    er.arg0 = b.elem_rel.cast();
    let elem_relid = er.execute()?.i32s[0];
    if opno == 0
        || ln.tag != TAG_VAR
        || rn.tag != TAG_PARAM
        || ln.i32s[0] != elem_relid
        || ln.i32s[2] != 0
        || rn.i32s[0] != PARAM_EXEC
    {
        return Ok(false);
    }
    let np = list_len(sp.ptrs[1].cast())? as usize;
    let mut pids = Vec::with_capacity(np);
    for i in 0..np {
        pids.push(list_nth_int(sp.ptrs[1].cast(), i as i32)?);
    }
    let k = sift_rs_un_exists_find_param(&pids[..np], rn.i32s[1]);
    if k < 0 {
        return Ok(false);
    }
    let mut col = CSiftAggCol::default();
    let mut pr = requests::PlanAction::default();
    pr.arg0 = p.cast();
    pr.arg1 = list_nth(sp.ptrs[2].cast(), k)?;
    pr.arg2 = (&raw mut col).cast();
    pr.i32s[0] = 0;
    if pr.execute(25)?.u64s[0] == 0 || col.jmember > 0 || vatt_is_json(col.attno) {
        return Ok(false);
    }
    if !sift_rs_un_exists_outer_cmp_types_ok(ln.u32s[0], col.typid)
        || !cmp_op_of(opno, &mut out.op)?
    {
        return Ok(false);
    }
    out.elem = b.map[(ln.i32s[1] - 1) as usize];
    out.outer = col.attno;
    out.outer_type = col.typid;
    Ok(true)
}
fn elem_clause_ok(q: *mut sift_abi::handles::Expr) -> Result<bool, SiftError> {
    unsafe {
        let mut clause = core::mem::MaybeUninit::<CSiftClause>::zeroed().assume_init();
        let mut col = [0; SIFT_AGG_MAX_FCOLS];
        let mut nvec = 0;
        unnest_elem_clause_exec_inner(UnnestElemClauseExecInnerArgs {
            cx: mcxt_current()?,
            quals: list_make1(q.cast())?.cast(),
            params: ptr::null_mut(),
            estate: ptr::null_mut(),
            allow_unbound: true,
            out: &mut clause,
            col: col.as_mut_ptr(),
            nvec: &mut nvec,
        })
    }
}
unsafe fn add_cmp(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    b: &mut TestBuilt,
    clause: *const sift_abi::PgNode,
    group: c_int,
) -> Result<bool, SiftError> {
    let cn = node_inspect(clause.cast())?;
    if cn.tag != TAG_OPEXPR
        || list_len(cn.ptrs[0].cast())? != 2
        || b.test.ncmps as usize == SIFT_AGG_XCMPS
    {
        return Ok(false);
    }
    let mut cmp = CSiftAggXCmp {
        op: 0,
        elem: 0,
        outer: 0,
        outer_type: 0,
        group,
    };
    if !unsafe { outer_cmp(p, b, &cn, &mut cmp)? } {
        return Ok(false);
    }
    b.test.cmp[b.test.ncmps as usize] = cmp;
    b.test.ncmps += 1;
    Ok(true)
}
unsafe fn add_or(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    b: &mut TestBuilt,
    or_args: *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p);
    let group = list_len(b.ors.cast())? + 1;
    let mut arms = ptr::null_mut();
    unsafe {
        let cand = &*b.cand;
        for i in 0..list_len(or_args.cast_const().cast())? {
            let arm = list_nth(or_args.cast_const().cast(), i)?;
            let mut q = ptr::null_mut();
            if !exists_has_subplan_param_inner(arm, cand.sp.cast())?
                && exists_collect_inits_inner(
                    p.cast(),
                    cand.sub.cast(),
                    cand.sp.cast(),
                    arm.cast(),
                    &mut *(&raw mut (*(*pv.xseed)).test_inits).cast(),
                )?
            {
                q = elem_qual_inner(p, arm.cast(), true)?;
            }
            if q.is_null() && !add_cmp(p, b, arm.cast(), group)? {
                return Ok(false);
            }
            if !q.is_null() {
                arms = lappend(arms, q)?;
            }
        }
        b.ors = lappend(b.ors.cast(), arms)?.cast();
        Ok(arms.is_null() || elem_clause_ok(unnest_or_arms_inner(arms.cast())?.cast())?)
    }
}
unsafe extern "C" fn bind_case_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let res = (|| -> Result<*mut sift_abi::PgNode, SiftError> {
            if n.is_null() {
                return Ok(ptr::null_mut());
            }
            let c = &*ctx.cast::<TestCand>();
            if pg_equal(n.cast_const().cast(), c.bind.cast())? {
                return pg_copy(c.value.cast());
            }
            mutator_recurse(n.cast(), (bind_case_cb as *mut u8).cast(), ctx.cast())
        })();
        cb_finish((res).map(|p| p.cast()), n, st, err)
    }
}
pub unsafe fn exists_quals(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    b: &mut TestBuilt,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p);
    unsafe {
        let cand = &*b.cand;
        let mut rr = requests::RelationPaths::default();
        rr.arg0 = b.elem_rel.cast();
        let br = rr.execute()?.arg3;
        for i in 0..list_len(br.cast())? {
            let ri = node_inspect(list_nth(br.cast(), i)?)?;
            if ri.i32s[0] != 0 {
                return Ok(false);
            }
            let clause = if cand.bind.is_null() {
                ri.ptrs[0]
            } else {
                let mut st = SiftStatus::Ok;
                let mut eb = SiftErrBuf::default();
                let res = bind_case_cb(ri.ptrs[0], b.cand.cast_mut().cast(), &mut st, &mut eb);
                sift_pg_base::pg::error::check_status(st, &eb)?;
                res
            };
            if exists_has_subplan_param_inner(clause.cast_const().cast(), cand.sp.cast())? {
                let cn = node_inspect(clause.cast_const().cast())?;
                let ok = if cn.tag == TAG_BOOLEXPR && cn.i32s[0] == OR_EXPR {
                    add_or(p, b, cn.ptrs[0].cast())?
                } else {
                    add_cmp(p, b, clause.cast(), 0)?
                };
                if !ok {
                    return Ok(false);
                }
                continue;
            }
            if !exists_collect_inits_inner(
                p.cast(),
                cand.sub.cast(),
                cand.sp.cast(),
                clause.cast(),
                &mut *(&raw mut (*(*pv.xseed)).test_inits).cast(),
            )? {
                return Ok(false);
            }
            let q = elem_qual_inner(p, clause.cast(), true)?;
            if q.is_null() || !elem_clause_ok(q.cast())? {
                return Ok(false);
            }
            b.quals = lappend(b.quals.cast(), q)?.cast();
        }
        Ok(true)
    }
}
