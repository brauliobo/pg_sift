use super::native;
use super::safety::{agg_node_quiet, node_may_raise_impl};
use crate::hooks::pg_children_iter;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, TAG_AGGREF, TAG_BOOL_TEST, TAG_BOOLEXPR, TAG_CASE_EXPR, TAG_COALESCE, TAG_CONST,
    TAG_PARAM, TAG_SUBPLAN, list_append, list_len, list_nth, node_tag, nodes_equal, pg_alloc_in,
    tree_mutate, u64_ptr,
};
use crate::ile_pg_entry;
use crate::plan::abi::join::{CSiftAggExistsTestDim, CSiftAggJoinShape};
use crate::plan::consts::{IS_TRUE_WORD as IS_TRUE, NOT_EXPR_WORD as NOT_EXPR};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::mem;
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_ht::exists_driver::{ex_run_extend, ex_run_main_unique};
use sift_ht::exists_plan::ex_star_preserves_dim;
use sift_pg_agg_exec::shared::fields;
use sift_pg_core::sys::crt::host_cb as native_ast;
pub(crate) const SAGG_TEST_ROW_FILTER: u32 = 0;
const SAGG_TEST_AGG_FILTER: u32 = 1;
const SAGG_TEST_BOOL_EXPR: u32 = 2;
use super::exists_plan::*;
use crate::abi::consts::PARAM_EXTERN;
pub fn exists_test_subplan_impl(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *const CSiftAggJoinShape,
    ri: *const sift_abi::PgNode,
) -> Result<*const sift_abi::PgNode, SiftError> {
    let fact = unsafe { (*sh).fact };
    let mut q = native::checked_ptr(
        1,
        root.cast(),
        fact as *mut _,
        ri.cast_mut(),
        ptr::null_mut(),
    )?;
    let outer_relids = native::restriction_raw(ri as *mut _)?[4] as usize as *mut sift_abi::PgNode;
    if !q.is_null() && native::expression_bool(outer_relids, 8, 0)? {
        if node_tag(q)? == TAG_BOOL_TEST
            && native::make_raw(14, q, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[0]
                == IS_TRUE
        {
            q = u64_ptr(
                native::make_raw(14, q, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[1],
            );
        }
        if node_tag(q)? == TAG_BOOLEXPR && native_ast::bool_kind(q.cast()) == NOT_EXPR {
            q = list_nth(u64_ptr(native_ast::bool_args(q.cast())), 0)?;
        }
    }
    exists_subplan_impl(q)
}
pub unsafe fn sift_agg_exists_test_subplan(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *const CSiftAggJoinShape,
    ri: *const sift_abi::PgNode,
) -> *const sift_abi::PgNode {
    ile_pg_entry!(ptr::null(), { exists_test_subplan_impl(root, sh, ri) })
}
pub(crate) fn run_test_dim(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *mut CSiftAggJoinShape,
    ri: *mut sift_abi::PgNode,
    sp_in: *const sift_abi::PgNode,
    mode: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let mut trial = *sh;
        let sp = if !ri.is_null() {
            exists_test_subplan_impl(root, sh, ri)?
        } else {
            sp_in
        };
        let mut host = IleExHost {
            root,
            sub: ptr::null_mut(),
            sh: &mut trial,
            ri,
            sp,
            mode,
            td: ptr::null_mut(),
            map: Vec::new(),
            outer_resid_len: 0,
            ok: true,
        };
        let ok = ex_run_extend(&mut host, true)?;
        if ok {
            *sh = trial;
        }
        Ok(ok)
    }
}
pub unsafe fn sift_agg_exists_test_dim(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *mut CSiftAggJoinShape,
    ri: *mut sift_abi::PgNode,
) -> bool {
    ile_pg_entry!(false, {
        run_test_dim(root, sh, ri, ptr::null(), SAGG_TEST_ROW_FILTER)
    })
}
pub(crate) fn exists_test_dim_of_impl(
    test_dims: *const PgList,
    r#where: *const sift_abi::PgNode,
) -> Result<*const CSiftAggExistsTestDim, SiftError> {
    for &item in crate::plan::host::client::ptr_list_slice(test_dims) {
        let td = item as usize as *const CSiftAggExistsTestDim;
        if unsafe { !(*td).ri.is_null() && (*td).ri == r#where.cast() } {
            return Ok(td);
        }
    }
    Ok(ptr::null())
}
pub unsafe extern "C" fn sift_agg_exists_test_dim_of(
    test_dims: *const PgList,
    r#where: *const sift_abi::PgNode,
) -> *const CSiftAggExistsTestDim {
    ile_pg_entry!(ptr::null(), { exists_test_dim_of_impl(test_dims, r#where) })
}
fn test_dim_of_sp_impl(
    test_dims: *const PgList,
    sp: *const sift_abi::PgNode,
) -> Result<*const CSiftAggExistsTestDim, SiftError> {
    for i in 0..list_len(test_dims.cast())? {
        let td = list_nth(test_dims.cast(), i)?.cast::<CSiftAggExistsTestDim>();
        if unsafe { (*td).sp == sp.cast() } {
            return Ok(td.cast_const());
        }
    }
    Ok(ptr::null())
}
pub unsafe extern "C" fn sift_agg_exists_test_dim_of_sp(
    test_dims: *const PgList,
    sp: *const sift_abi::PgNode,
) -> *const CSiftAggExistsTestDim {
    ile_pg_entry!(ptr::null(), { test_dim_of_sp_impl(test_dims, sp) })
}
fn exists_subplan_walk(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if !exists_subplan_impl(n)?.is_null() {
        return Ok(true);
    }
    for ch in pg_children_iter(u64_p(n.cast_mut()), 0, 0, false)? {
        if exists_subplan_walk(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe fn sift_agg_exists_in_stmt(
    rel: *const sift_abi::PgNode,
    out: *const sift_abi::PgNode,
    extra: *const sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    {
        let br = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[6]);
        for i in 0..list_len(br.cast_const().cast())? {
            let cl = u64_ptr::<c_void>(
                native::restriction_raw(list_nth(br.cast_const().cast(), i)?)?[0],
            );
            if !exists_subplan_impl(cl.cast_const().cast())?.is_null() {
                return Ok(true);
            }
        }
        if !out.is_null() {
            let exprs = u64_ptr::<c_void>(native::rel_paths_raw(out as *mut _)?[1]);
            if exists_subplan_walk(exprs.cast_const().cast())? {
                return Ok(true);
            }
        }
        if !extra.is_null() {
            let hq = native::having_ptr(extra as *mut _)?;
            if exists_subplan_walk(hq)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
fn collect_clause_filter_dims(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *mut CSiftAggJoinShape,
    mode: u32,
    clause: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let conjs = u64_ptr::<sift_abi::PgNode>(native_ast::implicit(clause.cast())?);
    for i in 0..list_len(conjs.cast_const().cast())? {
        let mut c = list_nth(conjs.cast_const().cast(), i)?;
        if native::operand_bool(15, c, 0, 0, ptr::null_mut())? {
            let args = u64_ptr::<sift_abi::PgNode>(native_ast::bool_args(c.cast()));
            for j in 0..list_len(args.cast_const().cast())? {
                collect_clause_filter_dims(root, sh, mode, list_nth(args.cast_const().cast(), j)?)?;
            }
            continue;
        }
        if node_tag(c)? == TAG_BOOL_TEST
            && native::make_raw(14, c, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[0]
                == IS_TRUE
        {
            c = u64_ptr(
                native::make_raw(14, c, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[1],
            );
        }
        if node_tag(c)? == TAG_BOOLEXPR && native_ast::bool_kind(c.cast()) == NOT_EXPR {
            c = list_nth(u64_ptr(native_ast::bool_args(c.cast())), 0)?;
        }
        if !exists_subplan_impl(c)?.is_null() {
            let tds = unsafe { (*sh).test_dims };
            if test_dim_of_sp_impl(tds, c)?.is_null() {
                let _ = run_test_dim(root, sh, ptr::null_mut(), c, mode)?;
            }
        }
    }
    Ok(())
}
fn filter_dim_walk(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *mut CSiftAggJoinShape,
    n: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n)? {
        TAG_AGGREF => {
            let flt = pg_fields::agg_filter(n.cast());
            if !flt.is_null() {
                collect_clause_filter_dims(root, sh, SAGG_TEST_AGG_FILTER, flt)?;
            }
            let args = pg_fields::agg_args(n.cast());
            for ch in pg_children_iter(u64_p(args), 0, 0, false)? {
                filter_dim_walk(root, sh, u64_ptr(ch))?;
            }
            return Ok(());
        }
        TAG_CASE_EXPR => {
            let whens = u64_ptr::<sift_abi::PgNode>(native_ast::case_arms(n.cast()));
            for i in 0..list_len(whens.cast_const().cast())? {
                let w = list_nth(whens.cast_const().cast(), i)?;
                let ex = u64_ptr::<sift_abi::PgNode>(native_ast::when_expr(w.cast()));
                collect_clause_filter_dims(root, sh, SAGG_TEST_BOOL_EXPR, ex.cast())?;
            }
        }
        _ => {}
    }
    for ch in pg_children_iter(u64_p(n), 0, 0, false)? {
        filter_dim_walk(root, sh, u64_ptr(ch))?;
    }
    Ok(())
}
pub(crate) fn exists_collect_filter_dims_impl(
    root: *mut sift_abi::HostPlannerInfo,
    out: *const sift_abi::PgNode,
    extra: *const sift_abi::PgNode,
    sh: *mut CSiftAggJoinShape,
) -> Result<(), SiftError> {
    if unsafe { (*sh).semi } || out.is_null() {
        return Ok(());
    }
    let exprs = u64_ptr::<c_void>(native::rel_paths_raw(out as *mut _)?[1]);
    filter_dim_walk(root, sh, exprs.cast())?;
    if !extra.is_null() {
        let hq = native::having_ptr(extra as *mut _)?;
        if !hq.is_null() {
            filter_dim_walk(root, sh, hq)?;
        }
    }
    Ok(())
}
pub unsafe fn sift_agg_exists_collect_filter_dims(
    root: *mut sift_abi::HostPlannerInfo,
    out: *const sift_abi::PgNode,
    extra: *const sift_abi::PgNode,
    sh: *mut CSiftAggJoinShape,
) {
    ile_pg_entry!((), {
        exists_collect_filter_dims_impl(root, out, extra, sh)
    })
}
pub(crate) fn exists_main_unique_impl(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *const CSiftAggJoinShape,
) -> Result<bool, SiftError> {
    let mut host = IleExHost {
        root,
        sub: ptr::null_mut(),
        sh: sh.cast_mut(),
        ri: ptr::null_mut(),
        sp: ptr::null(),
        mode: 0,
        td: ptr::null_mut(),
        map: Vec::new(),
        outer_resid_len: 0,
        ok: true,
    };
    ex_run_main_unique(&mut host)
}
pub unsafe fn sift_agg_exists_main_unique(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *const CSiftAggJoinShape,
) -> bool {
    ile_pg_entry!(true, { exists_main_unique_impl(root, sh) })
}
fn split_walk(
    root: *mut sift_abi::HostPlannerInfo,
    fact_relids: u64,
    sp: *const sift_abi::PgNode,
    n: *mut sift_abi::PgNode,
    inner: &mut *const sift_abi::PgNode,
    ok: &mut bool,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n)? {
        TAG_CASE_EXPR => {
            let def = u64_ptr::<sift_abi::PgNode>(native_ast::case_default(n.cast()));
            let whens = u64_ptr::<sift_abi::PgNode>(native_ast::case_arms(n.cast()));
            let mut consts = def.is_null() || node_tag(def.cast_const().cast())? == TAG_CONST;
            for i in 0..list_len(whens.cast_const().cast())? {
                let res = u64_ptr::<c_void>(native_ast::when_result(
                    (list_nth(whens.cast_const().cast(), i)?) as *const _,
                ));
                consts &= node_tag(res.cast_const().cast())? == TAG_CONST;
            }
            let mut dummy_ok = true;
            let e = subst_subplan(n, sp, &[], 0, &mut dummy_ok)?;
            let evnos = native::varnos_ptr(root as *mut _, e as *mut _)?;
            if consts && !native::expression_bool(evnos, 7, fact_relids)? {
                *ok &= (inner.is_null() || nodes_equal(*inner, n)?) && unsafe { agg_node_quiet(e) };
                *inner = n;
                return Ok(());
            }
        }
        TAG_PARAM => {
            if (native_ast::param(n.cast()) & 0xff) as u32 == PARAM_EXTERN {
                return Ok(());
            }
            let mut dummy_ok = true;
            let e = subst_subplan(n, sp, &[], 0, &mut dummy_ok)?;
            let evnos = native::varnos_ptr(root as *mut _, e as *mut _)?;
            *ok &= native::expression_bool(evnos, 7, fact_relids)?;
        }
        _ => {}
    }
    for ch in pg_children_iter(u64_p(n), 0, 0, false)? {
        split_walk(root, fact_relids, sp, u64_ptr(ch), inner, ok)?;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_exists_split(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *mut CSiftAggJoinShape,
    ri: *const sift_abi::PgNode,
) -> bool {
    unsafe {
        ile_pg_entry!(false, {
            let riw = native::restriction_raw(ri as *mut _)?;
            let sp = u64_ptr::<c_void>(riw[0]);
            let spw = fields::subplan((sp).cast());
            let s = &mut *sh;
            if (riw[6] & 4) == 0
                || (riw[6] & 8) != 0
                || !native::expression_bool(riw[4] as usize as *mut sift_abi::PgNode, 8, 0)?
                || s.semi
                || spw[3] != 0
                || spw[4] != 0
                || list_len(u64_ptr(spw[6]))? != list_len(u64_ptr(spw[5]))?
                || (spw[0] as i32) < 1
            {
                return Ok(false);
            }
            for d in 0..(s.nd.clamp(0, 16) as usize) {
                if ex_star_preserves_dim(s.dim[d].mode as i32) {
                    return Ok(false);
                }
            }
            let glob = fields::planner((root).cast())[2];
            let subroots = u64_ptr::<c_void>(
                fields::global((glob as usize as *const sift_abi::PgNode).cast())[0],
            );
            let sub = list_nth(subroots.cast_const().cast(), (spw[0] as i32) - 1)?;
            let srw = fields::planner((sub).cast());
            let arr = u64_ptr::<*mut sift_abi::PgNode>(srw[6]);
            let arr_sz = srw[7] as usize;
            let fact_relids = native::join_path_raw(0, s.fact, 0, 0, 0, 0, 0, 0, 0)?[7];
            let (mut inner, mut ok) = (ptr::null(), true);
            for r in 1..arr_sz {
                let rel = *arr.add(r);
                if rel.is_null() {
                    continue;
                }
                let br = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[6]);
                for j in 0..list_len(br.cast_const().cast())? {
                    let q = u64_ptr::<c_void>(
                        native::restriction_raw(list_nth(br.cast_const().cast(), j)?)?[0],
                    );
                    split_walk(
                        root,
                        fact_relids,
                        sp.cast_const().cast(),
                        q.cast(),
                        &mut inner,
                        &mut ok,
                    )?;
                }
            }
            if !ok || inner.is_null() {
                return Ok(false);
            }
            let mut dok = true;
            let cx = subst_subplan(inner.cast_mut(), sp.cast_const().cast(), &[], 0, &mut dok)?;
            let sx = pg_alloc_in(
                ptr::null_mut(),
                mem::size_of::<CSiftAggExistsSplit>(),
                false,
            )?
            .cast::<CSiftAggExistsSplit>();
            *sx = CSiftAggExistsSplit {
                sp: sp.cast_const().cast(),
                inner: inner.cast(),
                cx: cx.cast_const().cast(),
            };
            s.splits = list_append(s.splits, sx.cast())?;
            Ok(true)
        })
    }
}
pub(crate) fn split_else_impl(
    sx: &CSiftAggExistsSplit,
) -> Result<*const sift_abi::PgNode, SiftError> {
    let cx = sx.cx;
    let def = u64_ptr::<sift_abi::PgNode>(native_ast::case_default(cx.cast()));
    if !def.is_null() {
        return Ok(def.cast_const().cast());
    }
    let tc = native_ast::case_type(cx.cast());
    Ok(native::operand_ptr(
        16,
        tc & 0xffff_ffff,
        -1i32 as i64 as u64,
        tc >> 32,
        ptr::null_mut(),
    )?
    .cast_const())
}
pub unsafe fn sift_agg_exists_split_else(
    sx: *const CSiftAggExistsSplit,
) -> *const sift_abi::PgNode {
    ile_pg_entry!(ptr::null(), { split_else_impl(unsafe { &*(sx) }) })
}
pub unsafe fn sift_agg_exists_split_values(
    sx: *const CSiftAggExistsSplit,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    {
        let cx = unsafe { (*sx).cx };
        let whens = u64_ptr::<sift_abi::PgNode>(native_ast::case_arms(cx.cast()));
        let mut out: *mut sift_abi::PgNode = ptr::null_mut();
        for i in 0..list_len(whens.cast_const().cast())? {
            let res =
                native_ast::when_result((list_nth(whens.cast_const().cast(), i)?) as *const _);
            out = native::operand_ptr(8, out, res, 0, ptr::null_mut())?;
        }
        let el = split_else_impl(unsafe { &*(sx) })?;
        native::operand_ptr(8, out, el.cast_mut(), 0, ptr::null_mut())
    }
}
fn no_subplans(n: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    tree_mutate(n, false, 0, |cur| {
        if node_tag(cur)? == TAG_SUBPLAN {
            return Ok(MutAction::Replace(native::operand_ptr(
                17,
                0,
                0,
                0,
                ptr::null_mut(),
            )?));
        }
        Ok(MutAction::Recurse)
    })
}
fn raises_beside_exists(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if node_tag(n)? == TAG_AGGREF || !native::operand_bool(3, n, 0, 0, ptr::null_mut())? {
        return node_may_raise_impl(no_subplans(n)?);
    }
    for ch in pg_children_iter(u64_p(n), 0, 0, false)? {
        if raises_beside_exists(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn case_subplans(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if matches!(node_tag(n)?, TAG_CASE_EXPR | TAG_COALESCE) {
        return Ok(native_ast::subplans(n.cast())? != 0);
    }
    for ch in pg_children_iter(u64_p(n.cast_mut()), 0, 0, false)? {
        if case_subplans(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn case_late(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if node_tag(n)? != TAG_AGGREF {
        for ch in pg_children_iter(u64_p(n.cast_mut()), 0, 0, false)? {
            if case_late(u64_ptr(ch))? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let args = pg_fields::agg_args(n.cast()).cast::<sift_abi::PgNode>();
    if !pg_fields::agg_filter(n.cast()).is_null() {
        return Ok(native_ast::subplans(args.cast_const())? != 0);
    }
    let mut late = false;
    for i in 0..list_len(args.cast::<sift_abi::PgNode>())? {
        let ex =
            pg_fields::target_expr((list_nth(args.cast::<sift_abi::PgNode>(), i)?) as *const _)
                .cast::<sift_abi::PgNode>();
        match node_tag(ex)? {
            TAG_CASE_EXPR => {
                late |= native_ast::subplans((native_ast::case_arg(ex.cast())) as *const _)? != 0
                    || native_ast::subplans((native_ast::case_default(ex.cast())) as *const _)?
                        != 0;
                let whens = u64_ptr::<sift_abi::PgNode>(native_ast::case_arms(ex.cast()));
                for j in 0..list_len(whens.cast_const().cast())? {
                    let w = list_nth(whens.cast_const().cast(), j)?;
                    late |= (j > 0
                        && native_ast::subplans((native_ast::when_expr(w.cast())) as *const _)?
                            != 0)
                        || native_ast::subplans((native_ast::when_result(w.cast())) as *const _)?
                            != 0;
                }
            }
            TAG_COALESCE => {
                let cargs = u64_ptr::<sift_abi::PgNode>(native_ast::coalesce_args(ex.cast()));
                for j in 1..list_len(cargs.cast_const().cast())? {
                    late |= native_ast::subplans(
                        (list_nth(cargs.cast_const().cast(), j)?) as *const _,
                    )? != 0;
                }
            }
            _ => {
                late |= case_subplans(ex)?;
            }
        }
    }
    Ok(late)
}
pub unsafe fn sift_agg_exists_filters_late(
    filters: *const sift_abi::PgNode,
    exprs: *mut PgList,
) -> Result<bool, sift_host::SiftError> {
    {
        Ok(native_ast::subplans(filters.cast())? != 0
            && (raises_beside_exists(exprs.cast())? || case_late(exprs.cast())?))
    }
}
pub unsafe fn sift_agg_exists_join(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *mut CSiftAggJoinShape,
    ri: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    {
        let mut trial = unsafe { *sh };
        trial.resid = crate::ile::pg::list_copy(trial.resid)?;
        let gq = native::checked_ptr(1, root.cast(), trial.fact as *mut _, ri, ptr::null_mut())?;
        let sp = exists_subplan_impl(gq)?;
        let mut host = IleExHost {
            root,
            sub: ptr::null_mut(),
            sh: &mut trial,
            ri,
            sp,
            mode: 0,
            td: ptr::null_mut(),
            map: Vec::new(),
            outer_resid_len: 0,
            ok: true,
        };
        let ok = ex_run_extend(&mut host, false)?;
        let outer_relids =
            native::restriction_raw(ri as *mut _)?[4] as usize as *mut sift_abi::PgNode;
        let outer_empty = native::expression_bool(outer_relids, 8, 0)?;
        if !ok || (!outer_empty && trial.nd != trial.nmain) {
            return Ok(false);
        }
        if !outer_empty {
            trial.sub_qual = ri.cast_const().cast();
        }
        unsafe { *sh = trial };
        Ok(true)
    }
}
pub unsafe fn sift_agg_exists_subplan(clause: *const sift_abi::PgNode) -> *const sift_abi::PgNode {
    ile_pg_entry!(ptr::null(), { exists_subplan_impl(clause) })
}
pub unsafe extern "C" fn sift_agg_exists_join_clause(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *const CSiftAggJoinShape,
    ri: *const sift_abi::PgNode,
) -> bool {
    ile_pg_entry!(false, {
        let s = unsafe { &*sh };
        let ci = leaf::closing_dimension(sh.cast())? as i64 as i32;
        let d = (ci >= 0
            && s.dim[ci as usize].mode as i32 == sift_ht::exists_plan::EX_J_RIGHT_EQUI)
            .then(|| &s.dim[ci as usize]);
        let gq = native::checked_ptr(
            1,
            root.cast(),
            s.fact as *mut _,
            ri.cast_mut(),
            ptr::null_mut(),
        )?;
        let has_sp = !exists_subplan_impl(gq)?.is_null();
        let riw = native::restriction_raw(ri as *mut _)?;
        let ri2 = native::make_raw(
            13,
            ri.cast_mut(),
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            0,
            ptr::null_mut(),
        )?;
        let pushed = (riw[6] & 4) != 0;
        let is_clone = (riw[6] & 8) != 0;
        let outer_empty = native::expression_bool(riw[4] as usize as *mut sift_abi::PgNode, 8, 0)?;
        let closing = if let Some(dim) = d {
            native::change_bool(riw[4], 3, dim.rels, 0)?
                && native::expression_bool(ri2[1] as usize as *mut sift_abi::PgNode, 7, dim.under)?
        } else {
            false
        };
        Ok(sift_ht::exists_plan::ex_join_clause_ok(
            has_sp,
            pushed,
            is_clone,
            outer_empty,
            closing,
        ))
    })
}
