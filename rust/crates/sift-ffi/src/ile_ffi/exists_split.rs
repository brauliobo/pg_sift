//! Rust implementation of `agg_exec_exists_plan.c`, implementing
//! `sift_ht::exists_driver::ExistsPlanHost` directly in Rust.

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;
use sift_ht::exists_driver::{ex_run_extend, ex_run_main_unique};
use sift_ht::exists_plan::ex_star_preserves_dim;

use crate::ile_pg_entry;
use crate::r3_apc_ffi::join_abi::{CSiftAggExistsTestDim, CSiftAggJoinShape};
use crate::r3_core_ffi::host_cb::{pg_children, pg_op};

use super::pg_leaf::{
    MutAction, TAG_BOOLEXPR, TAG_CONST, TAG_PARAM, ile_op, ile_op_bool, ile_op_ptr, ile_op_raw,
    list_append, list_len, list_nth, node_tag, nodes_equal, pg_alloc_in, ptr_u64, tree_mutate,
    u64_ptr,
};
use super::safety::{agg_node_quiet, node_may_raise_impl};

const IS_TRUE: u64 = 0;
const NOT_EXPR: u64 = 2;
const SAGG_TEST_ROW_FILTER: u32 = 0;
const SAGG_TEST_AGG_FILTER: u32 = 1;
const SAGG_TEST_BOOL_EXPR: u32 = 2;

const TAG_BOOL_TEST: i32 = 8;
const TAG_CASE_EXPR: i32 = 10;
const TAG_COALESCE: i32 = 11;
const TAG_AGGREF: i32 = 12;
const TAG_SUBPLAN: i32 = 21;

use super::exists_plan::*;
use crate::abi::consts::PARAM_EXTERN;
pub(crate) fn exists_test_subplan_impl(
    root: *mut c_void,
    sh: *const CSiftAggJoinShape,
    ri: *const c_void,
) -> Result<*const c_void, SiftError> {
    // SAFETY: `sh` is valid.
    let fact = unsafe { (*sh).fact };
    let mut q = ile_op_ptr(222, &[1, ptr_u64(root), ptr_u64(fact), ptr_u64(ri)])?;
    let outer_relids = ile_op_raw(19, &[ptr_u64(ri)])?[4];
    if !q.is_null() && ile_op_bool(38, &[outer_relids, 8])? {
        if node_tag(q)? == TAG_BOOL_TEST && ile_op_raw(45, &[14, ptr_u64(q)])?[0] == IS_TRUE {
            q = u64_ptr(ile_op_raw(45, &[14, ptr_u64(q)])?[1]);
        }
        if node_tag(q)? == TAG_BOOLEXPR && pg_op(14, ptr_u64(q), 0, 0)? == NOT_EXPR {
            q = list_nth(u64_ptr(pg_op(14, ptr_u64(q), 0, 1)?), 0)?;
        }
    }
    exists_subplan_impl(q)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_test_subplan(
    root: *mut c_void,
    sh: *const CSiftAggJoinShape,
    ri: *const c_void,
) -> *const c_void {
    ile_pg_entry!(ptr::null(), { exists_test_subplan_impl(root, sh, ri) })
}

fn run_test_dim(
    root: *mut c_void,
    sh: *mut CSiftAggJoinShape,
    ri: *mut c_void,
    sp_in: *const c_void,
    mode: u32,
) -> Result<bool, SiftError> {
    // SAFETY: `sh` is valid.
    let mut trial = unsafe { *sh };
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
        // SAFETY: `sh` is writable.
        unsafe { *sh = trial };
    }
    Ok(ok)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_test_dim(
    root: *mut c_void,
    sh: *mut CSiftAggJoinShape,
    ri: *mut c_void,
) -> bool {
    ile_pg_entry!(false, {
        run_test_dim(root, sh, ri, ptr::null(), SAGG_TEST_ROW_FILTER)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_test_dim_expr(
    root: *mut c_void,
    sh: *mut CSiftAggJoinShape,
    sp: *const c_void,
    mode: u32,
) -> bool {
    ile_pg_entry!(false, { run_test_dim(root, sh, ptr::null_mut(), sp, mode) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_test_dim_of(
    test_dims: *const c_void,
    r#where: *const c_void,
) -> *const CSiftAggExistsTestDim {
    ile_pg_entry!(ptr::null(), {
        for i in 0..list_len(test_dims)? {
            let td = list_nth(test_dims, i)?.cast::<CSiftAggExistsTestDim>();
            // SAFETY: element is `CSiftAggExistsTestDim`.
            if unsafe { !(*td).ri.is_null() && (*td).ri == r#where } {
                return Ok(td.cast_const());
            }
        }
        Ok(ptr::null())
    })
}

fn test_dim_of_sp_impl(
    test_dims: *const c_void,
    sp: *const c_void,
) -> Result<*const CSiftAggExistsTestDim, SiftError> {
    for i in 0..list_len(test_dims)? {
        let td = list_nth(test_dims, i)?.cast::<CSiftAggExistsTestDim>();
        // SAFETY: element is `CSiftAggExistsTestDim`.
        if unsafe { (*td).sp == sp } {
            return Ok(td.cast_const());
        }
    }
    Ok(ptr::null())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_test_dim_of_sp(
    test_dims: *const c_void,
    sp: *const c_void,
) -> *const CSiftAggExistsTestDim {
    ile_pg_entry!(ptr::null(), { test_dim_of_sp_impl(test_dims, sp) })
}

fn exists_subplan_walk(n: *const c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if !exists_subplan_impl(n)?.is_null() {
        return Ok(true);
    }
    for ch in pg_children(ptr_u64(n), 0, 0, false)? {
        if exists_subplan_walk(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_in_stmt(
    rel: *const c_void,
    out: *const c_void,
    extra: *const c_void,
) -> bool {
    ile_pg_entry!(false, {
        let br = u64_ptr::<c_void>(ile_op_raw(204, &[ptr_u64(rel)])?[6]);
        for i in 0..list_len(br)? {
            let cl = u64_ptr::<c_void>(ile_op_raw(19, &[ptr_u64(list_nth(br, i)?)])?[0]);
            if !exists_subplan_impl(cl)?.is_null() {
                return Ok(true);
            }
        }
        if !out.is_null() {
            let exprs = u64_ptr::<c_void>(ile_op_raw(205, &[ptr_u64(out)])?[1]);
            if exists_subplan_walk(exprs)? {
                return Ok(true);
            }
        }
        if !extra.is_null() {
            let hq = ile_op_ptr(49, &[ptr_u64(extra)])?;
            if exists_subplan_walk(hq)? {
                return Ok(true);
            }
        }
        Ok(false)
    })
}

fn collect_clause_filter_dims(
    root: *mut c_void,
    sh: *mut CSiftAggJoinShape,
    mode: u32,
    clause: *mut c_void,
) -> Result<(), SiftError> {
    let conjs = u64_ptr::<c_void>(pg_op(7, ptr_u64(clause), 0, 0)?);
    for i in 0..list_len(conjs)? {
        let mut c = list_nth(conjs, i)?;
        if ile_op_bool(44, &[15, ptr_u64(c)])? {
            let args = u64_ptr::<c_void>(pg_op(14, ptr_u64(c), 0, 1)?);
            for j in 0..list_len(args)? {
                collect_clause_filter_dims(root, sh, mode, list_nth(args, j)?)?;
            }
            continue;
        }
        if node_tag(c)? == TAG_BOOL_TEST && ile_op_raw(45, &[14, ptr_u64(c)])?[0] == IS_TRUE {
            c = u64_ptr(ile_op_raw(45, &[14, ptr_u64(c)])?[1]);
        }
        if node_tag(c)? == TAG_BOOLEXPR && pg_op(14, ptr_u64(c), 0, 0)? == NOT_EXPR {
            c = list_nth(u64_ptr(pg_op(14, ptr_u64(c), 0, 1)?), 0)?;
        }
        if !exists_subplan_impl(c)?.is_null() {
            // SAFETY: `sh` is valid.
            let tds = unsafe { (*sh).test_dims };
            if test_dim_of_sp_impl(tds, c)?.is_null() {
                let _ = run_test_dim(root, sh, ptr::null_mut(), c, mode)?;
            }
        }
    }
    Ok(())
}

fn filter_dim_walk(
    root: *mut c_void,
    sh: *mut CSiftAggJoinShape,
    n: *mut c_void,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n)? {
        TAG_AGGREF => {
            let flt = u64_ptr::<c_void>(pg_op(16, ptr_u64(n), 0, 2)?);
            if !flt.is_null() {
                collect_clause_filter_dims(root, sh, SAGG_TEST_AGG_FILTER, flt)?;
            }
            let args = pg_op(16, ptr_u64(n), 0, 1)?;
            for ch in pg_children(args, 0, 0, false)? {
                filter_dim_walk(root, sh, u64_ptr(ch))?;
            }
            return Ok(());
        }
        TAG_CASE_EXPR => {
            let whens = u64_ptr::<c_void>(pg_op(17, ptr_u64(n), 0, 1)?);
            for i in 0..list_len(whens)? {
                let w = list_nth(whens, i)?;
                let ex = u64_ptr::<c_void>(pg_op(17, ptr_u64(w), 0, 4)?);
                collect_clause_filter_dims(root, sh, SAGG_TEST_BOOL_EXPR, ex)?;
            }
        }
        _ => {}
    }
    for ch in pg_children(ptr_u64(n), 0, 0, false)? {
        filter_dim_walk(root, sh, u64_ptr(ch))?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_collect_filter_dims(
    root: *mut c_void,
    out: *const c_void,
    extra: *const c_void,
    sh: *mut CSiftAggJoinShape,
) {
    ile_pg_entry!((), {
        // SAFETY: `sh` is valid.
        if unsafe { (*sh).semi } || out.is_null() {
            return Ok(());
        }
        let exprs = u64_ptr::<c_void>(ile_op_raw(205, &[ptr_u64(out)])?[1]);
        filter_dim_walk(root, sh, exprs)?;
        if !extra.is_null() {
            let hq = ile_op_ptr(49, &[ptr_u64(extra)])?;
            if !hq.is_null() {
                filter_dim_walk(root, sh, hq)?;
            }
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_main_unique(
    root: *mut c_void,
    sh: *const CSiftAggJoinShape,
) -> bool {
    ile_pg_entry!(true, {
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
    })
}

fn split_walk(
    root: *mut c_void,
    fact_relids: u64,
    sp: *const c_void,
    n: *mut c_void,
    inner: &mut *const c_void,
    ok: &mut bool,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n)? {
        TAG_CASE_EXPR => {
            let def = u64_ptr::<c_void>(pg_op(17, ptr_u64(n), 0, 2)?);
            let whens = u64_ptr::<c_void>(pg_op(17, ptr_u64(n), 0, 1)?);
            let mut consts = def.is_null() || node_tag(def)? == TAG_CONST;
            for i in 0..list_len(whens)? {
                let res = u64_ptr::<c_void>(pg_op(17, ptr_u64(list_nth(whens, i)?), 0, 5)?);
                consts &= node_tag(res)? == TAG_CONST;
            }
            let mut dummy_ok = true;
            let e = subst_subplan(n, sp, &[], 0, &mut dummy_ok)?;
            let evnos = ile_op_ptr(26, &[ptr_u64(root), ptr_u64(e)])?;
            if consts && !ile_op_bool(38, &[ptr_u64(evnos), 7, fact_relids])? {
                // SAFETY: calls our own `agg_node_quiet`.
                *ok &= (inner.is_null() || nodes_equal(*inner, n)?) && unsafe { agg_node_quiet(e) };
                *inner = n;
                return Ok(());
            }
        }
        TAG_PARAM => {
            if (pg_op(19, ptr_u64(n), 0, 0)? & 0xff) as u32 == PARAM_EXTERN {
                return Ok(());
            }
            let mut dummy_ok = true;
            let e = subst_subplan(n, sp, &[], 0, &mut dummy_ok)?;
            let evnos = ile_op_ptr(26, &[ptr_u64(root), ptr_u64(e)])?;
            *ok &= ile_op_bool(38, &[ptr_u64(evnos), 7, fact_relids])?;
        }
        _ => {}
    }
    for ch in pg_children(ptr_u64(n), 0, 0, false)? {
        split_walk(root, fact_relids, sp, u64_ptr(ch), inner, ok)?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_split(
    root: *mut c_void,
    sh: *mut CSiftAggJoinShape,
    ri: *const c_void,
) -> bool {
    ile_pg_entry!(false, {
        let riw = ile_op_raw(19, &[ptr_u64(ri)])?;
        let sp = u64_ptr::<c_void>(riw[0]);
        let spw = ile_op_raw(37, &[ptr_u64(sp), 13])?;
        // SAFETY: `sh` is valid.
        let s = unsafe { &mut *sh };
        if (riw[6] & 4) == 0
            || (riw[6] & 8) != 0
            || !ile_op_bool(38, &[riw[4], 8])?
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
        let glob = ile_op_raw(37, &[ptr_u64(root), 18])?[2];
        let subroots = u64_ptr::<c_void>(ile_op(37, &[glob, 19])?);
        let sub = list_nth(subroots, (spw[0] as i32) - 1)?;
        let srw = ile_op_raw(37, &[ptr_u64(sub), 18])?;
        let arr = u64_ptr::<*mut c_void>(srw[6]);
        let arr_sz = srw[7] as usize;
        let fact_relids = ile_op_raw(225, &[0, ptr_u64(s.fact)])?[7];
        let mut inner: *const c_void = ptr::null();
        let mut ok = true;
        for r in 1..arr_sz {
            // SAFETY: `r < arr_sz`.
            let rel = unsafe { *arr.add(r) };
            if rel.is_null() {
                continue;
            }
            let br = u64_ptr::<c_void>(ile_op_raw(204, &[ptr_u64(rel)])?[6]);
            for j in 0..list_len(br)? {
                let q = u64_ptr::<c_void>(ile_op_raw(19, &[ptr_u64(list_nth(br, j)?)])?[0]);
                split_walk(root, fact_relids, sp, q, &mut inner, &mut ok)?;
            }
        }
        if !ok || inner.is_null() {
            return Ok(false);
        }
        let mut dok = true;
        let cx = subst_subplan(inner.cast_mut(), sp, &[], 0, &mut dok)?;
        let sx = pg_alloc_in(
            ptr::null_mut(),
            core::mem::size_of::<CSiftAggExistsSplit>(),
            false,
        )?
        .cast::<CSiftAggExistsSplit>();
        // SAFETY: `sx` was freshly allocated.
        unsafe { *sx = CSiftAggExistsSplit { sp, inner, cx } };
        s.splits = list_append(s.splits, sx.cast())?;
        Ok(true)
    })
}

fn split_else_impl(sx: *const CSiftAggExistsSplit) -> Result<*const c_void, SiftError> {
    // SAFETY: `sx` is valid.
    let cx = unsafe { (*sx).cx };
    let def = u64_ptr::<c_void>(pg_op(17, ptr_u64(cx), 0, 2)?);
    if !def.is_null() {
        return Ok(def.cast_const());
    }
    let tc = pg_op(17, ptr_u64(cx), 0, 3)?;
    Ok(ile_op_ptr(44, &[16, tc & 0xffff_ffff, -1i32 as i64 as u64, tc >> 32])?.cast_const())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_split_else(
    sx: *const CSiftAggExistsSplit,
) -> *const c_void {
    ile_pg_entry!(ptr::null(), { split_else_impl(sx) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_split_values(
    sx: *const CSiftAggExistsSplit,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        // SAFETY: `sx` is valid.
        let cx = unsafe { (*sx).cx };
        let whens = u64_ptr::<c_void>(pg_op(17, ptr_u64(cx), 0, 1)?);
        let mut out: *mut c_void = ptr::null_mut();
        for i in 0..list_len(whens)? {
            let res = pg_op(17, ptr_u64(list_nth(whens, i)?), 0, 5)?;
            out = ile_op_ptr(44, &[8, ptr_u64(out), res])?;
        }
        let el = split_else_impl(sx)?;
        ile_op_ptr(44, &[8, ptr_u64(out), ptr_u64(el)])
    })
}

fn no_subplans(n: *mut c_void) -> Result<*mut c_void, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    tree_mutate(n, false, 0, |cur| {
        if node_tag(cur)? == TAG_SUBPLAN {
            return Ok(MutAction::Replace(ile_op_ptr(44, &[17, 0, 0])?));
        }
        Ok(MutAction::Recurse)
    })
}

fn raises_beside_exists(n: *mut c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if node_tag(n)? == TAG_AGGREF || !ile_op_bool(44, &[3, ptr_u64(n)])? {
        return node_may_raise_impl(no_subplans(n)?);
    }
    for ch in pg_children(ptr_u64(n), 0, 0, false)? {
        if raises_beside_exists(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn case_subplans(n: *const c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if matches!(node_tag(n)?, TAG_CASE_EXPR | TAG_COALESCE) {
        return Ok(pg_op(8, ptr_u64(n), 0, 2)? != 0);
    }
    for ch in pg_children(ptr_u64(n), 0, 0, false)? {
        if case_subplans(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn case_late(n: *const c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if node_tag(n)? != TAG_AGGREF {
        for ch in pg_children(ptr_u64(n), 0, 0, false)? {
            if case_late(u64_ptr(ch))? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let args = pg_op(16, ptr_u64(n), 0, 1)?;
    if pg_op(16, ptr_u64(n), 0, 2)? != 0 {
        return Ok(pg_op(8, args, 0, 2)? != 0);
    }
    let mut late = false;
    for i in 0..list_len(u64_ptr(args))? {
        let ex = u64_ptr::<c_void>(pg_op(18, ptr_u64(list_nth(u64_ptr(args), i)?), 0, 0)?);
        match node_tag(ex)? {
            TAG_CASE_EXPR => {
                late |= pg_op(8, pg_op(17, ptr_u64(ex), 0, 0)?, 0, 2)? != 0
                    || pg_op(8, pg_op(17, ptr_u64(ex), 0, 2)?, 0, 2)? != 0;
                let whens = u64_ptr::<c_void>(pg_op(17, ptr_u64(ex), 0, 1)?);
                for j in 0..list_len(whens)? {
                    let w = list_nth(whens, j)?;
                    late |= (j > 0 && pg_op(8, pg_op(17, ptr_u64(w), 0, 4)?, 0, 2)? != 0)
                        || pg_op(8, pg_op(17, ptr_u64(w), 0, 5)?, 0, 2)? != 0;
                }
            }
            TAG_COALESCE => {
                let cargs = u64_ptr::<c_void>(pg_op(26, ptr_u64(ex), 0, 0)?);
                for j in 1..list_len(cargs)? {
                    late |= pg_op(8, ptr_u64(list_nth(cargs, j)?), 0, 2)? != 0;
                }
            }
            _ => {
                late |= case_subplans(ex)?;
            }
        }
    }
    Ok(late)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_filters_late(
    filters: *const c_void,
    exprs: *mut c_void,
) -> bool {
    ile_pg_entry!(true, {
        Ok(pg_op(8, ptr_u64(filters), 0, 2)? != 0
            && (raises_beside_exists(exprs)? || case_late(exprs)?))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_join(
    root: *mut c_void,
    sh: *mut CSiftAggJoinShape,
    ri: *mut c_void,
) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `sh` is valid.
        let mut trial = unsafe { *sh };
        trial.resid = super::pg_leaf::list_copy(trial.resid)?;
        let gq = ile_op_ptr(222, &[1, ptr_u64(root), ptr_u64(trial.fact), ptr_u64(ri)])?;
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
        let outer_relids = ile_op_raw(19, &[ptr_u64(ri)])?[4];
        let outer_empty = ile_op_bool(38, &[outer_relids, 8])?;
        if !ok || (!outer_empty && trial.nd != trial.nmain) {
            return Ok(false);
        }
        if !outer_empty {
            trial.sub_qual = ri;
        }
        // SAFETY: `sh` is writable.
        unsafe { *sh = trial };
        Ok(true)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_subplan(clause: *const c_void) -> *const c_void {
    ile_pg_entry!(ptr::null(), { exists_subplan_impl(clause) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exists_join_clause(
    root: *mut c_void,
    sh: *const CSiftAggJoinShape,
    ri: *const c_void,
) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `sh` is valid.
        let s = unsafe { &*sh };
        let ci = ile_op(227, &[10, ptr_u64(sh)])? as i64 as i32;
        let d = (ci >= 0
            && s.dim[ci as usize].mode as i32 == sift_ht::exists_plan::EX_J_RIGHT_EQUI)
            .then(|| &s.dim[ci as usize]);
        let gq = ile_op_ptr(222, &[1, ptr_u64(root), ptr_u64(s.fact), ptr_u64(ri)])?;
        let has_sp = !exists_subplan_impl(gq)?.is_null();
        let riw = ile_op_raw(19, &[ptr_u64(ri)])?;
        let ri2 = ile_op_raw(45, &[13, ptr_u64(ri)])?;
        let pushed = (riw[6] & 4) != 0;
        let is_clone = (riw[6] & 8) != 0;
        let outer_empty = ile_op_bool(38, &[riw[4], 8])?;
        let closing = if let Some(dim) = d {
            ile_op_bool(40, &[riw[4], 3, ptr_u64(dim.rels)])?
                && ile_op_bool(38, &[ri2[1], 7, ptr_u64(dim.under)])?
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
