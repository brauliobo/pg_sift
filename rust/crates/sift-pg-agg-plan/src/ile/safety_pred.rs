//! Rust implementation of `agg_exec_inset_safety.c` (`sort_raises`, `safety_rls`,
//! `safety_expr`, `safety`, `node_trivially_safe`, `indexed_expr`, `lut_subplan_ok`,
//! `initplan_ok`, and the `RaiseHost`/`TreeHost` implementation replacing
//! `sift_agg_safety_*` C callbacks).

use super::native;
use crate::abi::consts::RTE_RELATION;
use crate::ile::leaf;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_agg_exec::shared::fields;

use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, FIRST_NORMAL_OID};
use sift_col_am::agg_heavy::may_raise::{Call, RaiseWalk, WalkFlags};
use sift_col_am::agg_heavy::tree::{OuterRefs, Seek, contains};
use sift_host::SiftError;

use crate::hooks::{pg_children_iter, pg_op};
use crate::ile_pg_entry;

use super::bounds::int_const_in_impl;
use super::call_raises::{
    hashed_test_may_raise_impl, inner_quals_impl, sublink_accumulates_arrays_impl,
};
use super::safety_host::IleSafetyHost;
use crate::ile::pg::MutAction;
use crate::ile::pg::TAG_AGGREF;
use crate::ile::pg::TAG_FUNCEXPR;
use crate::ile::pg::TAG_OPEXPR;
use crate::ile::pg::TAG_PARAM;
use crate::ile::pg::TAG_PLACEHOLDER_VAR;
use crate::ile::pg::TAG_RESTRICTINFO;
use crate::ile::pg::TAG_SUBLINK;
use crate::ile::pg::TAG_SUBPLAN;
use crate::ile::pg::TAG_VAR;
use crate::ile::pg::TAG_WINFUNC;
use crate::ile::pg::children_of;
use crate::ile::pg::copy_object;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::tree_mutate;
use crate::ile::pg::u64_ptr;

const BTEQUALIMAGE_PROC: u64 = 4;
use crate::plan::consts::AGG_CMP_NE;
use crate::plan::consts::ANY_SUBLINK_ID as ANY_SUBLINK;
use crate::plan::consts::EXPR_SUBLINK;
const INNER_VAR_SPECIAL_LO: u32 = 65000;

const SAFETY_PRED_TAG_GROUPINGFUNC: i32 = 23;

const RAISE_OUTER_CTES: u32 = 1;
const RAISE_UNRUN: u32 = 2;
const RAISE_UNPLANNED: u32 = 4;
const RAISE_VIRTUAL_TOP: u32 = 8;
const RAISE_IGNORE_BC_TRUNC: u32 = 16;
const RAISE_ROOT_QUALS: u32 = 32;

use super::safety::*;
use crate::abi::consts::{AGGKIND_NORMAL, ARRAY_SUBLINK, PARAM_EXEC, PARAM_EXTERN};

pub unsafe extern "C" fn initplan_of(
    root: *mut sift_abi::HostPlannerInfo,
    prm: *const c_void,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), { initplan_of_impl(root, prm) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_type_equal_image(typid: u32, coll: u32) -> bool {
    ile_pg_entry!(false, { type_equal_image_impl(typid, coll) })
}

pub(crate) fn type_equal_image_impl(typid: u32, coll: u32) -> Result<bool, SiftError> {
    let w = native::type_cache_raw(u64::from(typid))?;
    if w[0] == 0 {
        return Ok(false);
    }
    let proc = leaf::family_proc(w[0], w[1], w[1], BTEQUALIMAGE_PROC)?;
    Ok(proc != 0 && native::predicate_bool(proc, u64::from(coll), w[1])?)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_op_strategy(opno: u32, typid: u32) -> c_int {
    ile_pg_entry!(0, {
        let opf = native::type_cache_raw(u64::from(typid))?[0];
        let neg = pg_op(25, u64::from(opno), 0, 13)?;
        if opf == 0 {
            return Ok(0);
        }
        if native::family_contains_bool(u64::from(opno), opf)? {
            return Ok(pg_op(25, u64::from(opno), opf, 14)? as c_int);
        }
        if neg != 0 && pg_op(25, neg, opf, 14)? as i32 == BTEQUAL_STRATEGY_NUMBER {
            Ok(AGG_CMP_NE)
        } else {
            Ok(0)
        }
    })
}

fn contains_seek(n: *const c_void, seek: Seek) -> Result<bool, SiftError> {
    contains(&IleSafetyHost, ptr_u64(n), seek)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_node_has_extern_param(n: *const c_void) -> bool {
    ile_pg_entry!(false, { node_has_extern_param_impl(n) })
}

pub(crate) fn node_has_extern_param_impl(n: *const c_void) -> Result<bool, SiftError> {
    contains_seek(
        n,
        Seek::ParamOfKind {
            kind: PARAM_EXTERN,
            into_queries: false,
        },
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_query_has_extern_param(n: *const c_void) -> bool {
    ile_pg_entry!(false, { query_has_extern_param_impl(n) })
}

pub(crate) fn query_has_extern_param_impl(n: *const c_void) -> Result<bool, SiftError> {
    contains_seek(
        n,
        Seek::ParamOfKind {
            kind: PARAM_EXTERN,
            into_queries: true,
        },
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_node_has_exec_param(n: *const c_void) -> bool {
    ile_pg_entry!(false, { node_has_exec_param_impl(n) })
}

pub(crate) fn node_has_exec_param_impl(n: *const c_void) -> Result<bool, SiftError> {
    contains_seek(
        n,
        Seek::ParamOfKind {
            kind: PARAM_EXEC,
            into_queries: false,
        },
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_node_alone(n: *mut c_void) -> bool {
    ile_pg_entry!(false, {
        Ok(pg_op(8, ptr_u64(n), 0, 0)? == 0
            && pg_op(8, ptr_u64(n), 0, 2)? == 0
            && !contains_seek(
                n,
                Seek::ParamOfKind {
                    kind: PARAM_EXEC,
                    into_queries: false,
                },
            )?)
    })
}

pub fn has_any_param_impl(n: *const c_void) -> Result<bool, SiftError> {
    contains_seek(n, Seek::AnyParam)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_node_has_param(n: *const c_void) -> bool {
    ile_pg_entry!(false, { has_any_param_impl(n) })
}

pub(crate) fn node_nonstrict_impl(n: *mut c_void) -> Result<bool, SiftError> {
    Ok(native::expression_bool(ptr_u64(n), 3, 0)? || contains_seek(n, Seek::HiddenNonStrict)?)
}

pub unsafe extern "C" fn agg_node_nonstrict(n: *mut c_void) -> bool {
    ile_pg_entry!(true, { node_nonstrict_impl(n) })
}

pub(crate) fn node_null_on_null_impl(n: *mut c_void) -> Result<bool, SiftError> {
    Ok(contains_seek(n, Seek::LocalVar)? && !node_nonstrict_impl(n)?)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_node_null_on_null(n: *mut c_void) -> bool {
    ile_pg_entry!(false, { node_null_on_null_impl(n) })
}

pub fn index_complete_impl(ii: *const c_void) -> Result<bool, SiftError> {
    let w = fields::index(ptr_u64(ii));
    Ok(w[0] == 0 && (w[1] == 0 || w[2] != 0))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_index_complete(ii: *const c_void) -> bool {
    ile_pg_entry!(false, { index_complete_impl(ii) })
}

pub(crate) fn index_col_impl(ii: *const c_void, a: i16) -> i32 {
    if a <= 0 {
        return -1;
    }
    let w = fields::index(ptr_u64(ii));
    let ncols = w[3] as usize;
    // SAFETY: `IndexOptInfo.indexkeys` holds `ncolumns` `int` entries.
    let keys = unsafe { crate::ile::pg::index_opt_keys(w[4], ncols) };
    for (i, &k) in keys.iter().enumerate() {
        if k == i32::from(a) {
            return i as i32;
        }
    }
    -1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_index_col(ii: *const sift_abi::HostIndexOptInfo, a: i16) -> c_int {
    index_col_impl(ii.cast(), a)
}

fn outer_refs_impl(
    root: *mut sift_abi::HostPlannerInfo,
    depth: c_int,
    node: *const c_void,
    is_query: bool,
) -> Result<bool, SiftError> {
    let mut refs = OuterRefs {
        root: ptr_u64(root),
        depth: depth.max(0) as u32,
    };
    if is_query {
        refs.in_query(&IleSafetyHost, ptr_u64(node))
    } else {
        refs.in_node(&IleSafetyHost, ptr_u64(node))
    }
}

pub fn outer_refs_node_impl(n: *const c_void, d: c_int) -> Result<bool, SiftError> {
    outer_refs_impl(ptr::null_mut(), d, n, false)
}

pub unsafe extern "C" fn agg_node_has_outer_ref(n: *const c_void, d: c_int) -> bool {
    ile_pg_entry!(false, { outer_refs_node_impl(n, d) })
}

pub unsafe extern "C" fn agg_query_has_outer_refs(q: *const c_void) -> bool {
    ile_pg_entry!(false, { outer_refs_impl(ptr::null_mut(), 0, q, true) })
}

pub unsafe extern "C" fn agg_planned_query_has_outer_refs(
    root: *mut sift_abi::HostPlannerInfo,
) -> bool {
    ile_pg_entry!(false, {
        let parse = u64_ptr::<c_void>(fields::planner(ptr_u64(root))[1]);
        outer_refs_impl(root, 0, parse, true)
    })
}

pub fn query_one_row_impl(q: *const c_void) -> Result<bool, SiftError> {
    let fl = pg_op(21, ptr_u64(q), 0, 9)?;
    let has_aggs = ((fl >> 3) & 1) != 0;
    let has_win = ((fl >> 2) & 1) != 0;
    let has_srfs = ((fl >> 7) & 1) != 0;
    let has_setop = ((fl >> 9) & 1) != 0;
    let has_gsets = ((fl >> 10) & 1) != 0;
    let has_loff = ((fl >> 13) & 1) != 0;
    let has_hav = ((fl >> 14) & 1) != 0;
    Ok(has_aggs
        && pg_op(21, ptr_u64(q), 0, 7)? == 0
        && !has_gsets
        && !has_hav
        && !has_srfs
        && !has_setop
        && !has_win
        && pg_op(21, ptr_u64(q), 0, 8)? == 0
        && !has_loff)
}

pub unsafe fn agg_query_one_row(q: *const c_void) -> bool {
    ile_pg_entry!(false, { query_one_row_impl(q) })
}

pub fn limit_raises_impl(l: *mut c_void) -> Result<bool, SiftError> {
    Ok(!l.is_null() && !int_const_in_impl(l, 0, i64::MAX, true)?)
}

pub unsafe fn agg_limit_raises(l: *mut c_void) -> bool {
    ile_pg_entry!(true, { limit_raises_impl(l) })
}

/* ---- 4. indexed_expr, node_trivially_safe, and may-raise entrypoints ---- */

struct TRead {
    varno: u32,
    lup: u32,
    other: bool,
}

fn tread_walk(n: *const c_void, t: &mut TRead) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    match node_tag(n)? {
        TAG_VAR => {
            let vv = pg_op(10, ptr_u64(n), 0, 0)?;
            let vno = (vv & 0xffff) as u32;
            let vatt = ((vv >> 16) & 0xffff) as i16;
            let vlup = ((vv >> 32) & 0xffff) as u32;
            t.other |= vatt <= 0
                || vno >= INNER_VAR_SPECIAL_LO
                || (t.varno != 0 && (vno != t.varno || vlup != t.lup));
            t.varno = vno;
            t.lup = vlup;
            return Ok(t.other);
        }
        TAG_AGGREF
        | TAG_WINFUNC
        | SAFETY_PRED_TAG_GROUPINGFUNC
        | TAG_SUBLINK
        | TAG_SUBPLAN
        | TAG_PLACEHOLDER_VAR
        | TAG_PARAM => {
            t.other = true;
            return Ok(true);
        }
        _ => {}
    }
    for ch in children_of(n, 0, 0)? {
        if tread_walk(u64_ptr(ch), t)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn nulled_walk(n: *const c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if node_tag(n)? == TAG_VAR {
        return Ok((pg_op(10, ptr_u64(n), 0, 0)? >> 48) == 0);
    }
    for ch in children_of(n, 0, 0)? {
        if nulled_walk(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn indexed_expr_impl(
    n: *mut c_void,
    queries: &[u64],
    virtual_top: bool,
) -> Result<bool, SiftError> {
    let tag = node_tag(n)?;
    if tag != TAG_FUNCEXPR && tag != TAG_OPEXPR {
        return Ok(false);
    }
    let mut t = TRead {
        varno: 0,
        lup: 0,
        other: false,
    };
    if tread_walk(n, &mut t)? || t.varno == 0 || (t.lup as usize) >= queries.len() {
        return Ok(false);
    }
    if virtual_top && (t.lup as usize) == queries.len() - 1 {
        return Ok(false);
    }
    if nulled_walk(n)?
        && (native::expression_bool(ptr_u64(n), 3, 0)? || contains_seek(n, Seek::HiddenNonStrict)?)
    {
        return Ok(false);
    }
    let q = queries[queries.len() - 1 - (t.lup as usize)];
    let rt = u64_ptr::<c_void>(pg_op(21, q, 0, 0)?);
    if t.varno as i32 > list_len(rt)? {
        return Ok(false);
    }
    let rte = list_nth(rt, (t.varno as i32) - 1)?;
    let rw = fields::rte(ptr_u64(rte));
    if rw[0] != u64::from(RTE_RELATION) {
        return Ok(false);
    }
    let e = tree_mutate(n, false, 0, |cur| {
        if node_tag(cur)? == TAG_VAR {
            let cp = copy_object(cur)?;
            leaf::localize_var(cp)?;
            return Ok(MutAction::Replace(cp));
        }
        Ok(MutAction::Recurse)
    })?;
    native::indexes_bool(rw[1], (rw[2] >> 2) & 1, e as *mut _)
}

#[inline]
const fn opfunc_trivially_safe(fid: u32) -> bool {
    matches!(
        fid,
        60 | 63 | 64 | 65 | 66 | 84 | 144..=151 | 293..=298 | 467..=472
            | 1086..=1091 | 2052..=2057
    )
}

fn node_trivially_safe(n: *const c_void) -> Result<bool, SiftError> {
    use crate::plan::host::client::{node_tags, ptr_list_slice, read};
    if n.is_null() {
        return Ok(true);
    }
    let u = ptr_u64(n);
    match node_tags(n, false).1 {
        // NK_VAR(6), NK_CONST(7)
        6 | 7 => Ok(true),
        // NK_PARAM(8)
        8 => Ok(read::param_kind(u) as u32 == PARAM_EXTERN),
        // NK_TE(19)
        19 => node_trivially_safe(u64_ptr(read::tle_expr(u))),
        // NK_BOOL(12)
        12 => node_trivially_safe(u64_ptr(read::bool_args(u))),
        // NK_OP(9)
        9 => {
            let opno = read::op_no(u) as u32;
            let opfid = read::op_funcid(u) as u32;
            Ok(opno < FIRST_NORMAL_OID
                && opfunc_trivially_safe(opfid)
                && node_trivially_safe(u64_ptr(read::op_args(u)))?)
        }
        // NK_AGGREF(17)
        17 => {
            let fnoid = read::agg_fnoid(u) as u32;
            if read::agg_filter(u) != 0
                || read::agg_distinct(u) != 0
                || read::agg_order(u) != 0
                || read::agg_kind(u) != u64::from(AGGKIND_NORMAL)
                || read::agg_variadic(u) != 0
            {
                return Ok(false);
            }
            if read::agg_star(u) != 0 || matches!(fnoid, 2147 | 2803 | 1841 | 1840) {
                return node_trivially_safe(u64_ptr(read::agg_args(u)));
            }
            Ok(false)
        }
        // NK_LIST(20)
        20 => {
            for &item in ptr_list_slice(n.cast()) {
                if !node_trivially_safe(u64_ptr(item))? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => {
            if node_tag(n)? == TAG_RESTRICTINFO {
                let w = fields::restriction(u);
                return Ok(w[1] == 0 && node_trivially_safe(u64_ptr(w[2]))?);
            }
            Ok(false)
        }
    }
}

pub fn list_to_u64s(l: *const sift_abi::PgList) -> Result<Vec<u64>, SiftError> {
    Ok(crate::plan::host::client::ptr_list_vec(l))
}

fn run_raises(
    inits: *mut c_void,
    planned: *mut c_void,
    glob: *mut c_void,
    quals: *mut c_void,
    queries: Vec<u64>,
    quiet_ctes: Vec<u64>,
    base_queries: usize,
    flags: u32,
    node: *const c_void,
) -> Result<bool, SiftError> {
    if node_trivially_safe(node)? {
        return Ok(false);
    }
    let mut walk = RaiseWalk {
        root: 0,
        inits: ptr_u64(inits),
        planned: ptr_u64(planned),
        glob: ptr_u64(glob),
        quals: ptr_u64(quals),
        base_queries,
        queries,
        quiet_ctes,
        flags: WalkFlags {
            outer_ctes: (flags & RAISE_OUTER_CTES) != 0,
            unrun: (flags & RAISE_UNRUN) != 0,
            unplanned: (flags & RAISE_UNPLANNED) != 0,
            virtual_top: (flags & RAISE_VIRTUAL_TOP) != 0,
            ignore_bc_trunc: (flags & RAISE_IGNORE_BC_TRUNC) != 0,
            top_quals: (flags & RAISE_ROOT_QUALS) != 0,
        },
        ..RaiseWalk::default()
    };
    walk.raises(&IleSafetyHost, ptr_u64(node))
}

pub fn query_expr_may_raise_impl(q: *mut c_void, n: *mut c_void) -> Result<bool, SiftError> {
    let jt = u64_ptr::<c_void>(fields::query(ptr_u64(q))[3]);
    let iq = inner_quals_impl(jt)?;
    run_raises(
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        iq,
        vec![ptr_u64(q)],
        Vec::new(),
        1,
        0,
        n,
    )
}

pub unsafe extern "C" fn agg_query_expr_may_raise(q: *mut c_void, n: *mut c_void) -> bool {
    ile_pg_entry!(true, { query_expr_may_raise_impl(q, n) })
}

pub fn query_qual_may_raise_impl(q: *mut c_void, n: *mut c_void) -> Result<bool, SiftError> {
    run_raises(
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        vec![ptr_u64(q)],
        Vec::new(),
        0,
        0,
        n,
    )
}

pub unsafe fn agg_query_qual_may_raise(q: *mut c_void, n: *mut c_void) -> bool {
    ile_pg_entry!(true, { query_qual_may_raise_impl(q, n) })
}

pub unsafe fn agg_cte_body_expr_may_raise_stack(
    ptf: *const sift_abi::PgList,
    body: *mut c_void,
    n: *mut c_void,
    qc: *const sift_abi::PgList,
    uq: bool,
) -> bool {
    ile_pg_entry!(true, {
        cte_body_expr_may_raise_stack_impl(ptf, body, n, qc, uq)
    })
}

pub(crate) fn cte_body_expr_may_raise_stack_impl(
    ptf: *const sift_abi::PgList,
    body: *mut c_void,
    n: *mut c_void,
    qc: *const sift_abi::PgList,
    uq: bool,
) -> Result<bool, SiftError> {
    let iq = !n.is_null() && node_tag(n)? == 17;
    let mut qs = list_to_u64s(ptf)?;
    if !iq && !body.is_null() {
        qs.push(ptr_u64(body));
    }
    let quals = if uq && !iq && !body.is_null() {
        let jt = u64_ptr::<c_void>(fields::query(ptr_u64(body))[3]);
        inner_quals_impl(jt)?
    } else {
        ptr::null_mut()
    };
    let bq = qs.len() + usize::from(iq);
    run_raises(
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        quals,
        qs,
        list_to_u64s(qc)?,
        bq,
        0,
        n,
    )
}

pub fn planned_expr_may_raise_after_impl(
    root: *mut sift_abi::HostPlannerInfo,
    n: *mut c_void,
    q: *mut c_void,
) -> Result<bool, SiftError> {
    let rw = fields::planner(ptr_u64(root));
    run_raises(
        root.cast(),
        root.cast(),
        u64_ptr(rw[2]),
        q,
        vec![rw[1]],
        Vec::new(),
        1,
        0,
        n,
    )
}

pub unsafe extern "C" fn agg_planned_expr_may_raise_after(
    root: *mut sift_abi::HostPlannerInfo,
    n: *mut c_void,
    q: *mut c_void,
) -> bool {
    ile_pg_entry!(true, { planned_expr_may_raise_after_impl(root, n, q) })
}

pub fn planned_expr_may_raise_impl(
    root: *mut sift_abi::HostPlannerInfo,
    n: *mut c_void,
) -> Result<bool, SiftError> {
    let parse = fields::planner(ptr_u64(root))[1];
    let q = u64_ptr::<c_void>(pg_op(21, parse, 0, 3)?);
    planned_expr_may_raise_after_impl(root, n, q)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_planned_expr_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
    n: *mut c_void,
) -> bool {
    ile_pg_entry!(true, { planned_expr_may_raise_impl(root, n) })
}

pub unsafe extern "C" fn agg_planned_virtual_expr_may_raise_after(
    root: *mut sift_abi::HostPlannerInfo,
    n: *mut c_void,
    q: *mut c_void,
) -> bool {
    ile_pg_entry!(true, {
        let (qs, glob) = if root.is_null() {
            (Vec::new(), ptr::null_mut())
        } else {
            let rw = fields::planner(ptr_u64(root));
            (vec![rw[1]], u64_ptr(rw[2]))
        };
        run_raises(
            root.cast(),
            root.cast(),
            glob,
            q,
            qs,
            Vec::new(),
            1,
            RAISE_VIRTUAL_TOP,
            n,
        )
    })
}

pub(crate) fn planned_virtual_opt_impl(
    root: *mut sift_abi::HostPlannerInfo,
    n: *mut c_void,
    ib: bool,
) -> Result<bool, SiftError> {
    let (qs, glob) = if root.is_null() {
        (Vec::new(), ptr::null_mut())
    } else {
        let rw = fields::planner(ptr_u64(root));
        (vec![rw[1]], u64_ptr(rw[2]))
    };
    let fl = RAISE_VIRTUAL_TOP | if ib { RAISE_IGNORE_BC_TRUNC } else { 0 };
    run_raises(
        root.cast(),
        root.cast(),
        glob,
        ptr::null_mut(),
        qs,
        Vec::new(),
        0,
        fl,
        n,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_planned_virtual_expr_may_raise_opt(
    root: *mut sift_abi::HostPlannerInfo,
    n: *mut c_void,
    ib: bool,
) -> bool {
    ile_pg_entry!(true, { planned_virtual_opt_impl(root, n, ib) })
}

pub unsafe extern "C" fn agg_planned_virtual_expr_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
    n: *mut c_void,
) -> bool {
    ile_pg_entry!(true, { planned_virtual_opt_impl(root, n, false) })
}

pub unsafe extern "C" fn agg_query_dropped_may_raise(q: *mut c_void, n: *mut c_void) -> bool {
    ile_pg_entry!(true, {
        run_raises(
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            vec![ptr_u64(q)],
            Vec::new(),
            0,
            RAISE_UNRUN | RAISE_UNPLANNED,
            n,
        )
    })
}

pub unsafe fn agg_planned_dim_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
    n: *mut c_void,
) -> bool {
    ile_pg_entry!(true, { planned_dim_may_raise_impl(root, n) })
}

pub(crate) fn planned_dim_may_raise_impl(
    root: *mut sift_abi::HostPlannerInfo,
    n: *mut c_void,
) -> Result<bool, SiftError> {
    let rw = fields::planner(ptr_u64(root));
    run_raises(
        root.cast(),
        root.cast(),
        u64_ptr(rw[2]),
        ptr::null_mut(),
        vec![rw[1]],
        Vec::new(),
        0,
        RAISE_UNRUN,
        n,
    )
}

pub fn planned_query_may_raise_impl(
    root: *mut sift_abi::HostPlannerInfo,
) -> Result<bool, SiftError> {
    let rw = fields::planner(ptr_u64(root));
    run_raises(
        root.cast(),
        root.cast(),
        u64_ptr(rw[2]),
        ptr::null_mut(),
        Vec::new(),
        Vec::new(),
        1,
        RAISE_UNRUN | RAISE_ROOT_QUALS,
        u64_ptr(rw[1]),
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_planned_query_may_raise(root: *mut sift_abi::HostPlannerInfo) -> bool {
    ile_pg_entry!(true, { planned_query_may_raise_impl(root) })
}

fn aggs_rwalk(n: *mut c_void, q: *mut c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if node_tag(n)? == TAG_AGGREF {
        return query_expr_may_raise_impl(q, n);
    }
    for ch in pg_children_iter(ptr_u64(n), 0, 0, true)? {
        if aggs_rwalk(u64_ptr(ch), q)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub unsafe extern "C" fn agg_query_aggs_may_raise(q: *mut c_void) -> bool {
    ile_pg_entry!(true, {
        let tl = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 1)?);
        let hq = u64_ptr::<c_void>(fields::query(ptr_u64(q))[5]);
        Ok(aggs_rwalk(tl, q)? || aggs_rwalk(hq, q)?)
    })
}

pub fn node_may_raise_impl(n: *mut c_void) -> Result<bool, SiftError> {
    run_raises(
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        Vec::new(),
        Vec::new(),
        0,
        0,
        n,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_node_may_raise(n: *mut c_void) -> bool {
    ile_pg_entry!(true, { node_may_raise_impl(n) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_unplanned_node_may_raise(n: *mut c_void) -> bool {
    ile_pg_entry!(true, {
        run_raises(
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            Vec::new(),
            Vec::new(),
            0,
            RAISE_UNPLANNED,
            n,
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_node_quiet(n: *mut c_void) -> bool {
    ile_pg_entry!(false, {
        Ok(pg_op(8, ptr_u64(n), 0, 0)? == 0
            && pg_op(8, ptr_u64(n), 0, 2)? == 0
            && !node_may_raise_impl(n)?)
    })
}

pub unsafe extern "C" fn agg_cte_query_may_raise_except(
    n: *mut c_void,
    qc: *const sift_abi::PgList,
) -> bool {
    ile_pg_entry!(true, {
        run_raises(
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            Vec::new(),
            list_to_u64s(qc)?,
            0,
            RAISE_OUTER_CTES,
            n,
        )
    })
}

pub unsafe extern "C" fn agg_cte_query_may_raise(n: *mut c_void) -> bool {
    ile_pg_entry!(true, {
        run_raises(
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            Vec::new(),
            Vec::new(),
            0,
            RAISE_OUTER_CTES,
            n,
        )
    })
}

pub fn planned_support_call_may_raise_impl(
    root: *mut sift_abi::HostPlannerInfo,
    fid: u32,
    args: *mut c_void,
    ty: u32,
    ic: u32,
) -> Result<bool, SiftError> {
    let rw = fields::planner(ptr_u64(root));
    let mut walk = RaiseWalk {
        glob: rw[2],
        planned: ptr_u64(root),
        queries: vec![rw[1]],
        ..RaiseWalk::default()
    };
    let call = Call {
        fid,
        args: ptr_u64(args),
        result: ty,
        input_collation: ic,
        ..Call::default()
    };
    walk.support_raises(&IleSafetyHost, call)
}

pub unsafe extern "C" fn agg_planned_support_call_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
    fid: u32,
    args: *mut c_void,
    ty: u32,
    ic: u32,
) -> bool {
    ile_pg_entry!(true, {
        planned_support_call_may_raise_impl(root, fid, args, ty, ic)
    })
}

fn sp_runs_at_start(
    root: *mut sift_abi::HostPlannerInfo,
    sp: *mut c_void,
) -> Result<bool, SiftError> {
    let glob = fields::planner(ptr_u64(root))[2];
    let subroots = u64_ptr::<c_void>(fields::global(glob)[0]);
    let plan_id = fields::subplan(ptr_u64(sp))[0] as i32;
    if plan_id < 1 || plan_id > list_len(subroots)? {
        return Ok(false);
    }
    let sub = list_nth(subroots, plan_id - 1)?;
    let sparse = fields::planner(ptr_u64(sub))[1];
    let qfl = fields::query(sparse)[7];
    if (qfl & 8) != 0 || pg_op(8, sparse, 0, 0)? != 0 {
        return Ok(false);
    }
    RaiseWalk::runs_quietly_at_start(&IleSafetyHost, ptr_u64(root), ptr_u64(sub), glob)
}

pub unsafe extern "C" fn lut_subplan_ok(
    root: *mut sift_abi::HostPlannerInfo,
    sp: *mut c_void,
) -> bool {
    ile_pg_entry!(false, {
        let w = fields::subplan(ptr_u64(sp));
        Ok(w[1] as u32 == ANY_SUBLINK
            && w[3] != 0
            && w[4] != 0
            && w[5] == 0
            && w[6] == 0
            && w[7] == 0
            && sp_runs_at_start(root, sp)?
            && !hashed_test_may_raise_impl(root, sp)?)
    })
}

pub fn initplan_ok_impl(
    root: *mut sift_abi::HostPlannerInfo,
    prm: *mut c_void,
) -> Result<bool, SiftError> {
    let sp = initplan_of_impl(root, prm)?;
    if sp.is_null() {
        return Ok(false);
    }
    let w = fields::subplan(ptr_u64(sp));
    if w[5] != 0 || w[6] != 0 || !sp_runs_at_start(root, sp)? {
        return Ok(false);
    }
    let kind = w[1] as u32;
    if kind == ARRAY_SUBLINK {
        return Ok(!sublink_accumulates_arrays_impl(kind, w[2] as u32)?);
    }
    if kind == EXPR_SUBLINK {
        let glob = fields::planner(ptr_u64(root))[2];
        let subroots = u64_ptr::<c_void>(fields::global(glob)[0]);
        let sub = list_nth(subroots, (w[0] as i32) - 1)?;
        let sparse = u64_ptr::<c_void>(fields::planner(ptr_u64(sub))[1]);
        return super::keys_src::query_one_row_at_most_impl(sparse);
    }
    Ok(false)
}

pub unsafe extern "C" fn initplan_ok(
    root: *mut sift_abi::HostPlannerInfo,
    prm: *mut c_void,
) -> bool {
    ile_pg_entry!(false, { initplan_ok_impl(root, prm) })
}
