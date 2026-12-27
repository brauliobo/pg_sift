//! Rust port of `src/host_pg/agg_plan_unnest_exists.c`.
//!
//! Planning of EXISTS, jsonpath, and JSONB containment tests over array
//! elements as row-level flags of the aggregate scan of an unnest.

#[cfg(feature = "host-pg")]
pub mod inits;
#[cfg(feature = "host-pg")]
pub mod lookup;
#[cfg(feature = "host-pg")]
pub mod plan;

use crate::plan::unnest::host::requests;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::hooks::{
    sift_rs_un_exists_cmp_op, sift_rs_un_exists_find_param, sift_rs_un_exists_outer_cmp_types_ok,
    sift_rs_un_exists_subplan_flags_ok,
};
use crate::plan::abi::join::{CSiftAggElemRte, CSiftAggExistsTestDim};
use crate::plan::abi::unnest::{
    CSiftAggExistsSplit, EXISTS_SUBLINK, IS_TRUE, NOT_EXPR, OR_EXPR, PARAM_EXEC, RELOPT_BASEREL,
    vatt_is_json,
};
use crate::plan::unnest::elements_quals::{elem_qual_inner, unnest_elem_clause_exec_inner};
use crate::plan::unnest::exists::inits::{
    exists_collect_inits_inner, exists_has_subplan_param_inner,
};
use crate::plan::unnest::host::{
    UNNEST_TAG_AGGREF as TAG_AGGREF, UNNEST_TAG_BOOLEANTEST as TAG_BOOLEANTEST,
    UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR, UNNEST_TAG_CASEEXPR as TAG_CASEEXPR,
    UNNEST_TAG_OPEXPR as TAG_OPEXPR, UNNEST_TAG_PARAM as TAG_PARAM,
    UNNEST_TAG_SUBPLAN as TAG_SUBPLAN, UNNEST_TAG_VAR as TAG_VAR, bms_is_empty, cb_finish,
    get_commutator, get_negator, lappend, list_len, list_make1, list_make2, list_member_ptr,
    list_nth, list_nth_int, make_ands_explicit, make_ands_implicit, mcxt_alloc, mcxt_current,
    mutator_recurse, node_children, node_inspect, pg_copy, pg_equal,
};
use crate::plan::unnest::host_plan::{agg_plan_view, safety_flag};
use crate::plan::unnest::jsonb::unnest_exists_rte_inner;
use crate::plan::unnest::path::{unnest_path_call_inner, unnest_path_members_inner};
use crate::plan::unnest::test_eval::unnest_or_arms_inner;
use sift_pg_agg_abi::agg::{
    CSiftAggXCmp, CSiftAggXTest, SIFT_AGG_MAX_FCOLS, SIFT_AGG_XCMPS, SIFT_AGG_XELEM_COLS,
    SIFT_AGG_XSTREAMS, SIFT_AGG_XTESTS,
};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::core_filter_eval::CSiftClause;

pub use crate::plan::unnest::exists::plan::{
    unnest_test_info_inner, unnest_test_ri_inner, unnest_tests_beside_inner,
};
pub const EXISTS_ROW_OPERATORS: f64 = 50.0;
pub const VECTOR_TEST_ROW_OPERATORS: f64 = 8.0;

#[repr(C)]
#[derive(Debug)]
pub struct TestCand {
    pub node: *const c_void,
    pub negated: bool,
    pub r#where: *const c_void,
    pub sp: *const c_void,
    pub sub: *const c_void,
    pub td: *const CSiftAggExistsTestDim,
    pub bind: *const c_void,
    pub value: *const c_void,
}

#[repr(C)]
#[derive(Debug)]
pub struct TestBuilt {
    pub cand: *const TestCand,
    pub index: c_int,
    pub test: CSiftAggXTest,
    pub quals: *mut c_void,
    pub ors: *mut c_void,
    pub parts: *mut c_void,
    pub heap: *mut HostRel,
    pub map: [c_int; SIFT_AGG_XELEM_COLS],
    pub elem_rel: *mut c_void,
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
            rte: [CSiftAggElemRte::zeroed(); SIFT_AGG_XSTREAMS],
        }
    }
}

pub fn sub_rel(sub: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut pr = requests::PlannerInfo::default();
    pr.arg0 = sub.cast_mut();
    let sz = pr.execute()?.i32s[0];
    let mut one: *mut c_void = ptr::null_mut();
    for r in 1..sz {
        let mut srr = requests::PlannerRelation::default();
        srr.arg0 = sub.cast_mut();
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
        one = rel;
    }
    Ok(one)
}

fn exists_subplan(
    root: *const c_void,
    n: *const c_void,
    sub_out: &mut *const c_void,
) -> Result<*const c_void, SiftError> {
    let sp = node_inspect(n)?;
    if sp.tag != TAG_SUBPLAN
        || sp.i32s[0] != EXISTS_SUBLINK
        || sp.i32s[1] != 0
        || !sp.ptrs[0].is_null()
        || sp.ptrs[2].is_null()
        || list_len(sp.ptrs[2])? != list_len(sp.ptrs[1])?
    {
        return Ok(ptr::null());
    }
    let mut pr = requests::PlannerInfo::default();
    pr.arg0 = root.cast_mut();
    let subroots = pr.execute()?.arg1;
    let sub = list_nth(subroots, sp.i32s[2] - 1)?;
    *sub_out = sub;
    let mut spr = requests::PlannerInfo::default();
    spr.arg0 = sub;
    let q = node_inspect(spr.execute()?.arg0)?;
    let fl = q.u32s[0];
    if !sift_rs_un_exists_subplan_flags_ok(
        !sub_rel(sub)?.is_null(),
        (fl & 1) != 0,
        (fl & 2) != 0,
        (fl & 4) != 0,
        (fl & 64) != 0,
        (fl & 256) != 0,
        (fl & 512) != 0,
        (fl & 1024) != 0,
        (fl & 2048) != 0,
        (fl & 4096) != 0,
        (fl & 8192) != 0,
        (fl & 16384) != 0,
    ) {
        return Ok(ptr::null());
    }
    Ok(n)
}

fn phv_unwrap(root: *const c_void, c: *const c_void) -> Result<*const c_void, SiftError> {
    let mut r = requests::PlanAction::default();
    r.arg0 = root.cast_mut();
    r.arg1 = c.cast_mut();
    Ok(r.execute(36)?.arg0)
}

pub fn test_node(
    root: *const c_void,
    c_in: *const c_void,
    table: bool,
    negated: &mut bool,
) -> Result<*const c_void, SiftError> {
    let mut c = phv_unwrap(root, c_in)?;
    let mut cn = node_inspect(c)?;
    if cn.tag == TAG_BOOLEANTEST && cn.i32s[0] == IS_TRUE {
        c = phv_unwrap(root, cn.ptrs[0])?;
        cn = node_inspect(c)?;
    }
    *negated = cn.tag == TAG_BOOLEXPR && cn.i32s[0] == NOT_EXPR;
    if *negated {
        c = phv_unwrap(root, list_nth(cn.ptrs[0], 0)?)?;
        cn = node_inspect(c)?;
    }
    if cn.tag == TAG_SUBPLAN || unnest_path_call_inner(c, table)? {
        Ok(c)
    } else {
        Ok(ptr::null())
    }
}

fn cand_of(
    root: *const c_void,
    clause: *const c_void,
    table: bool,
    r#where: *const c_void,
    aggplan_for_pres: *const c_void,
    test_dims: *const c_void,
) -> Result<*mut TestCand, SiftError> {
    let c = mcxt_alloc(ptr::null_mut(), size_of::<TestCand>(), true)?.cast::<TestCand>();
    // SAFETY: `c` was just zero-allocated in current memory context.
    unsafe {
        (*c).node = test_node(root, clause, table, &mut (*c).negated)?;
        (*c).r#where = r#where;
        let td = if !r#where.is_null() {
            let mut r = requests::PlanAction::default();
            r.arg0 = test_dims.cast_mut();
            r.arg1 = r#where.cast_mut();
            r.execute(41)?.arg0.cast::<CSiftAggExistsTestDim>()
        } else if !(*c).node.is_null() && node_inspect((*c).node)?.tag == TAG_SUBPLAN {
            let mut r = requests::PlanAction::default();
            r.arg0 = test_dims.cast_mut();
            r.arg1 = (*c).node.cast_mut();
            r.execute(42)?.arg0.cast::<CSiftAggExistsTestDim>()
        } else {
            ptr::null()
        };
        (*c).td = td;
        if !td.is_null() {
            let ri = (*td).ri;
            let bad_ri = if !ri.is_null() {
                let rin = node_inspect(ri)?;
                rin.i32s[1] == 0
                    || rin.i32s[2] != 0
                    || ((*c).negated && !bms_is_empty(rin.ptrs[1])?)
            } else {
                false
            };
            if bad_ri || (*c).node.is_null() || node_inspect((*c).node)?.tag != TAG_SUBPLAN {
                return Ok(ptr::null_mut());
            }
            (*c).sp = (*td).sp;
            (*c).sub = (*td).sub;
            return Ok(c);
        }
        if (*c).node.is_null() {
            return Ok(ptr::null_mut());
        }
        if node_inspect((*c).node)?.tag == TAG_SUBPLAN {
            (*c).sp = exists_subplan(root, (*c).node, &mut (*c).sub)?;
            if (*c).sp.is_null() {
                return Ok(ptr::null_mut());
            }
        }
        if !aggplan_for_pres.is_null() && (*c).sp.is_null() {
            let mut pr = requests::PlanTarget::default();
            pr.arg0 = aggplan_for_pres.cast_mut();
            pr.arg1 = (*c).node.cast_mut();
            if pr.execute(46)?.i32s[0] != 0 {
                return Ok(ptr::null_mut());
            }
        }
        Ok(c)
    }
}

fn case_conds_walk(n: *const c_void, filters: &mut *mut c_void) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    let ni = node_inspect(n)?;
    if ni.tag == TAG_CASEEXPR {
        for i in 0..list_len(ni.ptrs[1])? {
            let w = node_inspect(list_nth(ni.ptrs[1], i)?)?;
            *filters = lappend(*filters, w.ptrs[0])?;
        }
    }
    let kids = node_children(n)?;
    for i in 0..list_len(kids)? {
        case_conds_walk(list_nth(kids, i)?, filters)?;
    }
    Ok(())
}

fn collect_filters_walk(n: *const c_void, filters: &mut *mut c_void) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    let ni = node_inspect(n)?;
    if ni.tag == TAG_CASEEXPR {
        for i in 0..list_len(ni.ptrs[1])? {
            let w = node_inspect(list_nth(ni.ptrs[1], i)?)?;
            *filters = lappend(*filters, w.ptrs[0])?;
        }
    }
    if ni.tag != TAG_AGGREF {
        let kids = node_children(n)?;
        for i in 0..list_len(kids)? {
            collect_filters_walk(list_nth(kids, i)?, filters)?;
        }
        return Ok(());
    }
    if !ni.ptrs[1].is_null() {
        *filters = lappend(*filters, ni.ptrs[1])?;
    }
    case_conds_walk(ni.ptrs[0], filters)
}

fn filter_cands(
    root: *const c_void,
    clause: *mut c_void,
    table: bool,
    mut cands: *mut c_void,
    aggplan_for_pres: *const c_void,
    test_dims: *const c_void,
) -> Result<*mut c_void, SiftError> {
    let conjs = make_ands_implicit(clause)?;
    for i in 0..list_len(conjs)? {
        let conj = list_nth(conjs, i)?;
        let cn = node_inspect(conj)?;
        let is_or = cn.tag == TAG_BOOLEXPR && cn.i32s[0] == OR_EXPR;
        let c = if is_or {
            ptr::null_mut()
        } else {
            cand_of(root, conj, table, ptr::null(), aggplan_for_pres, test_dims)?
        };
        if is_or {
            for ai in 0..list_len(cn.ptrs[0])? {
                cands = filter_cands(
                    root,
                    list_nth(cn.ptrs[0], ai)?,
                    table,
                    cands,
                    aggplan_for_pres,
                    test_dims,
                )?;
            }
        } else if c.is_null() {
            cands = member_cands(root, conj, table, cands, aggplan_for_pres, test_dims)?;
        }
        if !c.is_null() {
            let mut seen = false;
            for oi in 0..list_len(cands)? {
                // SAFETY: `cands` holds `*mut TestCand`.
                let o = unsafe { &*list_nth(cands, oi)?.cast::<TestCand>() };
                // SAFETY: `c` is valid.
                let cnode = unsafe { (*c).node };
                if o.r#where.is_null() && o.bind.is_null() && pg_equal(o.node, cnode)? {
                    seen = true;
                }
            }
            if !seen {
                cands = lappend(cands, c.cast())?;
            }
        }
    }
    Ok(cands)
}

fn where_or_cands(
    root: *const c_void,
    clause: *mut c_void,
    table: bool,
    mut cands: *mut c_void,
    aggplan_for_pres: *const c_void,
) -> Result<*mut c_void, SiftError> {
    let sub = filter_cands(
        root,
        clause,
        table,
        ptr::null_mut(),
        aggplan_for_pres,
        ptr::null(),
    )?;
    for i in 0..list_len(sub)? {
        let c_ptr = list_nth(sub, i)?.cast::<TestCand>();
        // SAFETY: `c_ptr` is valid `TestCand`.
        let c = unsafe { &*c_ptr };
        let mut seen = !c.sp.is_null();
        for oi in 0..list_len(cands)? {
            // SAFETY: `cands` holds `*mut TestCand`.
            let o = unsafe { &*list_nth(cands, oi)?.cast::<TestCand>() };
            if o.r#where.is_null() && o.bind.is_null() && pg_equal(o.node, c.node)? {
                seen = true;
            }
        }
        if !seen {
            cands = lappend(cands, c_ptr.cast())?;
        }
    }
    Ok(cands)
}

fn member_cands(
    root: *const c_void,
    n: *mut c_void,
    table: bool,
    mut cands: *mut c_void,
    aggplan_for_pres: *const c_void,
    test_dims: *const c_void,
) -> Result<*mut c_void, SiftError> {
    if n.is_null() {
        return Ok(cands);
    }
    let mut rest = ptr::null_mut();
    let members = unnest_path_members_inner(n, &mut rest)?;
    if !members.is_null() {
        return filter_cands(
            root,
            make_ands_explicit(members)?,
            table,
            cands,
            aggplan_for_pres,
            test_dims,
        );
    }
    let kids = node_children(n)?;
    for i in 0..list_len(kids)? {
        cands = member_cands(
            root,
            list_nth(kids, i)?,
            table,
            cands,
            aggplan_for_pres,
            test_dims,
        )?;
    }
    Ok(cands)
}

fn split_cands(
    root: *const c_void,
    splits: *const c_void,
    table: bool,
    mut cands: *mut c_void,
    aggplan_for_pres: *const c_void,
) -> Result<*mut c_void, SiftError> {
    for si in 0..list_len(splits)? {
        let sx_ptr = list_nth(splits, si)?.cast::<CSiftAggExistsSplit>();
        // SAFETY: `sx_ptr` is valid `SiftAggExistsSplit`.
        let sx = unsafe { &*sx_ptr };
        let mut vr = requests::PlanAction::default();
        vr.arg0 = sx_ptr.cast();
        let vals = vr.execute(11)?.arg0;
        for vi in 0..list_len(vals)? {
            let value = list_nth(vals, vi)?;
            let c = cand_of(
                root,
                sx.sp,
                table,
                ptr::null(),
                aggplan_for_pres,
                ptr::null(),
            )?;
            if c.is_null() {
                return Ok(ptr::null_mut());
            }
            // SAFETY: `c` is valid.
            unsafe {
                (*c).bind = sx.inner;
                (*c).value = value;
            }
            cands = lappend(cands, c.cast())?;
        }
    }
    Ok(cands)
}

fn exists_unnest(
    root: *const c_void,
    n_in: *const c_void,
    test_dims: *const c_void,
    one: &mut CSiftAggElemRte,
    raises: &mut bool,
) -> Result<bool, SiftError> {
    let mut neg = false;
    let n = test_node(root, n_in, false, &mut neg)?;
    if n.is_null() {
        return Ok(false);
    }
    if node_inspect(n)?.tag == TAG_SUBPLAN {
        let mut r = requests::PlanAction::default();
        r.arg0 = test_dims.cast_mut();
        r.arg1 = n.cast_mut();
        let td = r.execute(42)?.arg0.cast::<CSiftAggExistsTestDim>();
        if !td.is_null() {
            // SAFETY: `td` is valid.
            *one = unsafe { (*td).rte };
            *raises = false;
            return Ok(true);
        }
    }
    let mut sub = ptr::null();
    let sp = exists_subplan(root, n, &mut sub)?;
    if sp.is_null() {
        return Ok(false);
    }
    let srel = sub_rel(sub)?;
    let mut rr = requests::RelationPaths::default();
    rr.arg0 = srel;
    let ri = rr.execute()?;
    *raises = safety_flag(7, sub, ri.arg3, 0)?;
    let mut rter = requests::PlannerRelation::default();
    rter.arg0 = sub.cast_mut();
    rter.i32s[0] = 1;
    rter.u32s[0] = ri.i32s[0] as u32;
    let rte = rter.execute()?.arg0;
    unnest_exists_rte_inner(rte, sp, one)
}

fn test_first(
    root: *const c_void,
    f: *const c_void,
    test_dims: *const c_void,
) -> Result<bool, SiftError> {
    let fn_node = node_inspect(f)?;
    let args = if fn_node.tag == TAG_BOOLEXPR
        && (fn_node.i32s[0] == crate::plan::abi::unnest::AND_EXPR || fn_node.i32s[0] == OR_EXPR)
    {
        fn_node.ptrs[0]
    } else {
        ptr::null_mut()
    };
    let mut first = CSiftAggElemRte::zeroed();
    let mut raises = false;
    let unnest = !args.is_null()
        && exists_unnest(root, list_nth(args, 0)?, test_dims, &mut first, &mut raises)?;
    let mut ok = if args.is_null() {
        let mut neg = false;
        !test_node(root, f, false, &mut neg)?.is_null()
    } else {
        test_first(root, list_nth(args, 0)?, test_dims)?
    };
    for i in 1..list_len(args)? {
        let a = list_nth(args, i)?;
        let mut one = CSiftAggElemRte::zeroed();
        let mut r2 = false;
        let arm_ok = !crate::plan::unnest::host::contain_subplans(a)?
            || (unnest
                && exists_unnest(root, a, test_dims, &mut one, &mut r2)?
                && !r2
                && one.r#fn == first.r#fn
                && pg_equal(one.array, first.array)?
                && pg_equal(one.names, first.names)?
                && pg_equal(one.types, first.types)?);
        ok &= arm_ok;
    }
    Ok(ok)
}

fn filter_exists_ordered(
    root: *const c_void,
    filters: *const c_void,
    exprs: *mut c_void,
    test_dims: *const c_void,
) -> Result<bool, SiftError> {
    let mut lr = requests::PlanAction::default();
    lr.arg0 = filters.cast_mut();
    lr.arg1 = exprs;
    let mut ordered = lr.execute(43)?.u64s[0] == 0;
    for i in 0..list_len(filters)? {
        let f = list_nth(filters, i)?;
        ordered &=
            !crate::plan::unnest::host::contain_subplans(f)? || test_first(root, f, test_dims)?;
    }
    Ok(ordered)
}

#[allow(clippy::too_many_arguments)]
pub fn collect_cands(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    out: *mut c_void,
    extra: *mut c_void,
    or_arms: bool,
    table: bool,
    splits: *const c_void,
    aggplan_for_pres: *const c_void,
    test_dims: *const c_void,
) -> Result<*mut c_void, SiftError> {
    let mut cands = ptr::null_mut();
    let mut filters = ptr::null_mut();
    let mut rr = requests::RelationPaths::default();
    rr.arg0 = rel;
    let br = rr.execute()?.arg3;
    for i in 0..list_len(br)? {
        let ri_ptr = list_nth(br, i)?;
        let ri = node_inspect(ri_ptr)?;
        let c = if ri.i32s[0] != 0 {
            ptr::null_mut()
        } else {
            let mut gr = requests::PlanAction::default();
            gr.arg0 = root.cast();
            gr.arg1 = rel;
            gr.arg2 = ri_ptr;
            let gq = gr.execute(44)?.arg0;
            cand_of(root.cast(), gq, table, ri_ptr, aggplan_for_pres, test_dims)?
        };
        if !c.is_null() {
            cands = lappend(cands, c.cast())?;
        } else if or_arms && ri.i32s[0] == 0 {
            let cln = node_inspect(ri.ptrs[0])?;
            if cln.tag == TAG_BOOLEXPR && cln.i32s[0] == OR_EXPR {
                let wo = where_or_cands(root.cast(), ri.ptrs[0], table, cands, aggplan_for_pres)?;
                cands = member_cands(
                    root.cast(),
                    ri.ptrs[0],
                    table,
                    wo,
                    aggplan_for_pres,
                    test_dims,
                )?;
            } else {
                cands = member_cands(
                    root.cast(),
                    ri.ptrs[0],
                    table,
                    cands,
                    aggplan_for_pres,
                    test_dims,
                )?;
            }
        }
    }
    for i in 0..list_len(test_dims)? {
        // SAFETY: `test_dims` holds `*const CSiftAggExistsTestDim`.
        let td = unsafe { &*list_nth(test_dims, i)?.cast::<CSiftAggExistsTestDim>() };
        if !td.ri.is_null() {
            let rin = node_inspect(td.ri)?;
            if rin.i32s[1] != 0
                && rin.i32s[2] == 0
                && bms_is_empty(rin.ptrs[1])?
                && !list_member_ptr(br, td.ri)?
            {
                let mut gr = requests::PlanAction::default();
                gr.arg0 = root.cast();
                gr.arg1 = rel;
                gr.arg2 = td.ri.cast_mut();
                let gq = gr.execute(44)?.arg0;
                let c = cand_of(root.cast(), gq, table, td.ri, aggplan_for_pres, test_dims)?;
                if !c.is_null() {
                    cands = lappend(cands, c.cast())?;
                }
            }
        }
    }
    let mut or = requests::RelationPaths::default();
    or.arg0 = out;
    let out_exprs = or.execute()?.arg5;
    collect_filters_walk(out_exprs, &mut filters)?;
    let mut pr = requests::PlannerInfo::default();
    pr.arg0 = root.cast();
    let parse = pr.execute()?.arg0;
    if (node_inspect(parse)?.u32s[0] & 64) != 0 {
        let mut gpr = requests::PlanAction::default();
        gpr.arg0 = root.cast();
        collect_filters_walk(gpr.execute(23)?.arg0, &mut filters)?;
    }
    let mut hr = requests::PathTarget::default();
    hr.arg0 = extra;
    let having = hr.execute()?.arg0;
    if !having.is_null() {
        collect_filters_walk(having, &mut filters)?;
    }
    for i in 0..list_len(filters)? {
        let f = list_nth(filters, i)?;
        let fc = filter_cands(root.cast(), f, table, cands, aggplan_for_pres, test_dims)?;
        cands = member_cands(root.cast(), f, table, fc, aggplan_for_pres, test_dims)?;
    }
    if !splits.is_null() {
        cands = split_cands(root.cast(), splits, table, cands, aggplan_for_pres)?;
        if cands.is_null() {
            return Ok(ptr::null_mut());
        }
    }
    if filter_exists_ordered(
        root.cast(),
        filters,
        list_make2(out_exprs, having)?,
        test_dims,
    )? && (aggplan_for_pres.is_null() || list_len(cands)? as usize <= SIFT_AGG_XTESTS)
    {
        Ok(cands)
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
    let no = (list_len(l1)? as usize).min(16);
    for i in 0..no {
        os[i] = list_nth_int(l1, i as i32)?;
    }
    let mut nn = 0usize;
    if neg != 0 {
        let mut sr2 = requests::Strategies::default();
        sr2.u32s[0] = neg;
        let l2 = sr2.execute()?.arg0;
        nn = (list_len(l2)? as usize).min(16);
        for i in 0..nn {
            ns[i] = list_nth_int(l2, i as i32)?;
        }
    }
    // SAFETY: arrays hold `no` and `nn` elements.
    Ok(unsafe { sift_rs_un_exists_cmp_op(os.as_ptr(), no as i32, ns.as_ptr(), nn as i32, op_out) })
}

unsafe fn outer_cmp(
    p: *mut c_void,
    b: &TestBuilt,
    op_node: &crate::plan::unnest::host::SiftUnPgNode,
    out: &mut CSiftAggXCmp,
) -> Result<bool, SiftError> {
    // SAFETY: `b.cand` is valid.
    let sp = node_inspect(unsafe { (*b.cand).sp })?;
    let mut l = list_nth(op_node.ptrs[0], 0)?;
    let mut r = list_nth(op_node.ptrs[0], 1)?;
    let mut opno = op_node.u32s[0];
    if node_inspect(l)?.tag == TAG_PARAM && node_inspect(r)?.tag == TAG_VAR {
        core::mem::swap(&mut l, &mut r);
        opno = get_commutator(opno)?;
    }
    let ln = node_inspect(l)?;
    let rn = node_inspect(r)?;
    let mut er = requests::RelationPaths::default();
    er.arg0 = b.elem_rel;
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
    let np = list_len(sp.ptrs[1])? as usize;
    let mut pids = Vec::with_capacity(np);
    for i in 0..np {
        pids.push(list_nth_int(sp.ptrs[1], i as i32)?);
    }
    // SAFETY: `pids` has `np` elements.
    let k = unsafe { sift_rs_un_exists_find_param(pids.as_ptr(), np as i32, rn.i32s[1]) };
    if k < 0 {
        return Ok(false);
    }
    let mut col = CSiftAggCol::zeroed();
    let mut pr = requests::PlanAction::default();
    pr.arg0 = p;
    pr.arg1 = list_nth(sp.ptrs[2], k)?;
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

fn elem_clause_ok(q: *mut c_void) -> Result<bool, SiftError> {
    // SAFETY: zeroed temporary `CSiftClause`.
    unsafe {
        let mut clause = core::mem::MaybeUninit::<CSiftClause>::zeroed().assume_init();
        let mut col = [0; SIFT_AGG_MAX_FCOLS];
        let mut nvec = 0;
        unnest_elem_clause_exec_inner(
            mcxt_current()?,
            list_make1(q)?,
            ptr::null_mut(),
            ptr::null_mut(),
            true,
            &mut clause,
            col.as_mut_ptr(),
            &mut nvec,
        )
    }
}

unsafe fn add_cmp(
    p: *mut c_void,
    b: &mut TestBuilt,
    clause: *const c_void,
    group: c_int,
) -> Result<bool, SiftError> {
    let cn = node_inspect(clause)?;
    if cn.tag != TAG_OPEXPR || list_len(cn.ptrs[0])? != 2 || b.test.ncmps as usize == SIFT_AGG_XCMPS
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
    // SAFETY: `p` and `b` are valid.
    if !unsafe { outer_cmp(p, b, &cn, &mut cmp)? } {
        return Ok(false);
    }
    b.test.cmp[b.test.ncmps as usize] = cmp;
    b.test.ncmps += 1;
    Ok(true)
}

unsafe fn add_or(
    p: *mut c_void,
    b: &mut TestBuilt,
    or_args: *mut c_void,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    let group = list_len(b.ors)? + 1;
    let mut arms = ptr::null_mut();
    // SAFETY: `b.cand` and `pv.xseed` are valid.
    unsafe {
        let cand = &*b.cand;
        for i in 0..list_len(or_args)? {
            let arm = list_nth(or_args, i)?;
            let mut q = ptr::null_mut();
            if !exists_has_subplan_param_inner(arm, cand.sp)?
                && exists_collect_inits_inner(
                    p,
                    cand.sub,
                    cand.sp,
                    arm,
                    &mut (*(*pv.xseed)).test_inits,
                )?
            {
                q = elem_qual_inner(p, arm, true)?;
            }
            if q.is_null() && !add_cmp(p, b, arm, group)? {
                return Ok(false);
            }
            if !q.is_null() {
                arms = lappend(arms, q)?;
            }
        }
        b.ors = lappend(b.ors, arms)?;
        Ok(arms.is_null() || elem_clause_ok(unnest_or_arms_inner(arms)?)?)
    }
}

unsafe extern "C" fn bind_case_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let res = (|| -> Result<*mut c_void, SiftError> {
        if n.is_null() {
            return Ok(ptr::null_mut());
        }
        // SAFETY: `ctx` is `*const TestCand`.
        let c = unsafe { &*ctx.cast::<TestCand>() };
        if pg_equal(n, c.bind)? {
            return pg_copy(c.value);
        }
        mutator_recurse(n, bind_case_cb as *mut c_void, ctx)
    })();
    // SAFETY: `st` and `err` are valid C callback error slots.
    unsafe { cb_finish(res, n, st, err) }
}

pub unsafe fn exists_quals(p: *mut c_void, b: &mut TestBuilt) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `b.cand` and `pv.xseed` are valid.
    unsafe {
        let cand = &*b.cand;
        let mut rr = requests::RelationPaths::default();
        rr.arg0 = b.elem_rel;
        let br = rr.execute()?.arg3;
        for i in 0..list_len(br)? {
            let ri = node_inspect(list_nth(br, i)?)?;
            if ri.i32s[0] != 0 {
                return Ok(false);
            }
            let clause = if cand.bind.is_null() {
                ri.ptrs[0]
            } else {
                let mut st = SiftStatus::Ok;
                let mut eb = SiftErrBuf::zeroed();
                let res = bind_case_cb(ri.ptrs[0], b.cand.cast_mut().cast(), &mut st, &mut eb);
                if st != SiftStatus::Ok {
                    return Err(crate::guard::err_from_buf(st, &eb));
                }
                res
            };
            if exists_has_subplan_param_inner(clause, cand.sp)? {
                let cn = node_inspect(clause)?;
                let ok = if cn.tag == TAG_BOOLEXPR && cn.i32s[0] == OR_EXPR {
                    add_or(p, b, cn.ptrs[0])?
                } else {
                    add_cmp(p, b, clause, 0)?
                };
                if !ok {
                    return Ok(false);
                }
                continue;
            }
            if !exists_collect_inits_inner(
                p,
                cand.sub,
                cand.sp,
                clause,
                &mut (*(*pv.xseed)).test_inits,
            )? {
                return Ok(false);
            }
            let q = elem_qual_inner(p, clause, true)?;
            if q.is_null() || !elem_clause_ok(q)? {
                return Ok(false);
            }
            b.quals = lappend(b.quals, q)?;
        }
        Ok(true)
    }
}
