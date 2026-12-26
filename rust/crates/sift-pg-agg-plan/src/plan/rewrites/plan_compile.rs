//! Rust implementation of core aggregate planning (`plan_core`), replacing
//! `src/host_pg/agg_plan_pl_plan.c`.

#![cfg(feature = "host-pg")]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::agg::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_C_DATUM, SAGG_C_NONE, SAGG_COUNT,
    SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_MAX, SAGG_MIN,
    SAGG_STDDEV_POP, SAGG_STRING_AGG, SAGG_SUM, SAGG_VAR_SAMP,
};
use sift_abi::pg::{DATEOID, INT4OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_vec::cte_plan_ops::plan_core::{
    affine_key_prepare, native_agg_post_check, xdim_key_is_map_key,
};

use crate::hooks::sift_datebin_init;
use crate::hooks::sift_dkey_datum_type;
use crate::plan::ir::shape_refuse::{
    SiftDateBin, SiftDateBinShape, SiftInterval16, sift_shape_datebin,
};
use sift_abi::ffi::CSiftInterval16;
use sift_pg_agg_abi::agg::{CSiftAggBin, CSiftAggCall, SIFT_AGG_MAX_DCOLS, SIFT_AGG_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::core_tseries_win::CSiftDateBin;

use crate::hooks::{sift_agg_col_order_ok, sift_agg_gen_compile};
use crate::ile::safety_pred::{
    agg_node_may_raise, agg_planned_expr_may_raise, agg_planned_virtual_expr_may_raise,
};
use crate::ile::util::sift_node_hash;
use crate::plan::abi::rewrite::{
    AGG_REFUSE_AGGREGATE, CAggPlan, CSiftAggCompileSnap, CSiftAggFunc, CSiftAggRel,
    CSiftAggResolver, PVC_INCLUDE_AGGREGATES, PVC_RECURSE_PLACEHOLDERS, SAGG_J_INNER_EQUI,
    SAGG_SRC_ELEM, SIFT_AGG_SCALE_DATUM, SVD_PG_EXPR, TAG_AGGREF, TAG_CASE_EXPR, TAG_CONST,
    TAG_FUNC_EXPR, TAG_GROUPING_FUNC, TAG_NULL_TEST, TAG_RELABEL, TAG_ROW_EXPR, TAG_VAR,
    agg_arg_cmp_type, agg_class, agg_col_class, agg_ext_piped, agg_kind_distinct, agg_kind_valued,
    agg_refused_at, zero_col,
};
use crate::plan::bridge::ast_helpers::{base_type_oid, coll_det, mapped_distinct_cells_impl};
use crate::plan::bridge::pg_ops::{
    bms_is_empty, bms_is_member, copy_object, expr_type_mod_coll, lappend, list_len, list_make1,
    list_member_int, list_nth, list_to_vec, palloc, pg_equal, tag_of, tlist_add,
};
use crate::plan::bridge::rewrite_host::{p2u, try_fn, u2p};
use crate::plan::consts::{
    AGG_REFUSE_KEY, PG_CATALOG_NAMESPACE, SAGG_E_EACH, SAGG_E_EACH_TEXT, SVD_NUM_EXPR,
};
use crate::plan::cte::exports::{
    sift_agg_derived_col, sift_agg_gen_raises, sift_agg_pg_derived_col, sift_agg_plan_column,
    sift_agg_plan_json_vars, sift_agg_plan_rows_notnull, sift_agg_read_numeric_path,
    sift_agg_read_of,
};
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::pb::exports::part2::sift_agg_score_col;
use crate::plan::pb::exports::{
    sift_agg_agg_kind, sift_agg_agg_kind_with_constant, sift_agg_const_grouping_ok,
    sift_agg_cut_find, sift_agg_kind_takes, sift_agg_kind_takes_col,
};
use crate::plan::qual::exports::sift_agg_json_group;
use crate::plan::rewrites::offset_sums::{
    affine_of_impl, count_counts_rows_impl, count_present_vars_impl, date_trunc_bin_impl,
    distinct_key_of_row_impl,
};
use crate::plan::s1::exports::{sift_agg_filter_fold, sift_vn_bind_agg, sift_vn_filter_to_case};
use crate::plan::star::plan::sift_agg_compile_restore;
use crate::plan::tail::key_push::compile_filter_impl;
use crate::plan::tail::rows_out::placeholder_values_impl;
use crate::plan::unnest::plan::sift_agg_unnest_filter_as_case;

pub fn plan_rel_impl(p: *const CAggPlan) -> Result<CSiftAggRel, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    let relid = (node_get(48, p2u(ap.rel), 0)[0] & 0xFFFF) as u32;
    let notnull = try_fn(21, sift_agg_plan_rows_notnull as *mut c_void, &[p2u(p)])?[0];
    let int_casts = if !ap.ops.is_null() {
        let jbits = node_get(54, p2u(ap.ops), 1)[2];
        let has_j = node_get(54, p2u(ap.ops), 0)[2] != 0;
        has_j && ((jbits >> 2) & 1) != 0 && (ap.members || (jbits & 1) != 0)
    } else {
        false
    };
    Ok(CSiftAggRel {
        relid,
        reloid: ap.relid,
        index: ap.index,
        colrel: ap.colrel,
        table: if ap.is_table {
            &raw const ap.sch
        } else {
            ptr::null()
        },
        ops: ap.ops,
        notnull: u2p(notnull),
        numeric_paths: false,
        int_casts,
    })
}

pub fn scan_tlist_has(p: *const CAggPlan, e: u64) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let tl = unsafe { p2u((*p).scan_tlist) };
    if tl == 0 {
        return Ok(false);
    }
    let eh = try_fn(62, sift_node_hash as *mut c_void, &[e])?[0];
    for te in list_to_vec(tl)? {
        let cand = node_get(28, te, 0)[0];
        if try_fn(62, sift_node_hash as *mut c_void, &[cand])?[0] == eh && pg_equal(cand, e)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn add_scan_var(p: *mut CAggPlan, e: u64) -> Result<(), SiftError> {
    if scan_tlist_has(p, e)? {
        return Ok(());
    }
    // SAFETY: `p` is valid.
    let ap = unsafe { &mut *p };
    let mut tl = p2u(ap.scan_tlist);
    tlist_add(&mut tl, copy_object(e)?, 0, false)?;
    ap.scan_tlist = u2p(tl);
    Ok(())
}

fn spec_room(p: *mut CAggPlan, func: bool) -> Result<(), SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &mut *p };
    let (cap, n) = if func {
        (&mut ap.cap_funcs, ap.spec.nfuncs)
    } else {
        (&mut ap.cap_aggs, ap.spec.naggs)
    };
    if n < *cap {
        return Ok(());
    }
    *cap = (*cap * 2).max(8);
    if func {
        let bytes = (*cap as usize) * core::mem::size_of::<CSiftAggFunc>();
        ap.spec.func = u2p(if ap.spec.func.is_null() {
            palloc(bytes)?
        } else {
            pg_try(19, &[4, p2u(ap.spec.func), bytes as u64])?[0]
        });
    } else {
        let bytes = (*cap as usize) * core::mem::size_of::<CSiftAggCall>();
        ap.spec.agg = u2p(if ap.spec.agg.is_null() {
            palloc(bytes)?
        } else {
            pg_try(19, &[4, p2u(ap.spec.agg), bytes as u64])?[0]
        });
    }
    Ok(())
}

fn compile_distinct_row(
    p: *mut CAggPlan,
    row: u64,
    g: &mut CSiftAggCall,
) -> Result<bool, SiftError> {
    let args = node_get(35, row, 0)[0];
    if args == 0 || list_len(args) as usize > SIFT_AGG_MAX_DCOLS {
        return Ok(false);
    }
    let mut n = 0usize;
    for e in list_to_vec(args)? {
        let col = if n == 0 {
            &mut g.arg
        } else {
            &mut g.xcol[n - 1]
        };
        if try_fn(
            4,
            sift_agg_plan_column as *mut c_void,
            &[p2u(p), e, 1, p2u(col)],
        )?[0]
            == 0
            || try_fn(
                6,
                sift_agg_kind_takes as *mut c_void,
                &[u64::from(SAGG_COUNT_DISTINCT), u64::from(col.typid)],
            )?[0]
                == 0
            || try_fn(
                13,
                sift_agg_col_order_ok as *mut c_void,
                &[u64::from(col.typid), u64::from(expr_type_mod_coll(e)?.2), 0],
            )?[0]
                == 0
        {
            return Ok(false);
        }
        n += 1;
    }
    g.nxcols = (n - 1) as c_int;
    Ok(true)
}

fn var_is_map_key(p: *const CAggPlan, kv: u64) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    let v0 = node_get(11, kv, 0);
    let v1 = node_get(11, kv, 1);
    if (v0[2] as u32) != 0 || !bms_is_empty(v1[1]) {
        return Ok(false);
    }
    let varno = v0[0] as u32;
    let varattno = v0[1] as i64 as i32;
    if varno == (node_get(48, p2u(ap.elem_rel), 0)[0] & 0xFFFF) as u32 && varattno == 1 {
        return Ok(true);
    }
    // SAFETY: `xseed` is valid.
    let x = unsafe { &*ap.xseed };
    let n_dims = x.ndims.min(list_len(p2u(ap.dim_rels)));
    for d in 0..n_dims {
        let xd = &x.dim[d as usize];
        let drel = list_nth(p2u(ap.dim_rels), d)?;
        let dm =
            xd.mode == SAGG_J_INNER_EQUI && bms_is_member(varno as i32, node_get(48, drel, 0)[1])?;
        for k in 0..xd.nkeys as usize {
            if xdim_key_is_map_key(
                dm,
                xd.fsrc[k] == SAGG_SRC_ELEM,
                xd.fslot[k],
                xd.kx[k],
                xd.kres[k],
                (xd.null_safe >> k) & 1,
                xd.ftype[k],
                xd.ktype[k],
                i32::from(xd.kcol[k]),
                varattno,
                xd.kvarno[k],
                varno,
            ) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn distinct_counts_rows(p: *const CAggPlan, unfiltered: u64) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    if !ap.series_rel.is_null()
        || ap.ext_on_keeps_fact
        || ap.xseed.is_null()
        || (unsafe { (*ap.xseed).ndims } > 0 && !ap.ext_no_fanout)
        || !distinct_key_of_row_impl(unfiltered, p2u(ap.rel))?
    {
        return Ok(false);
    }
    let mut arg = node_get(28, list_nth(node_get(20, unfiltered, 0)[2], 0)?, 0)[0];
    while tag_of(arg) == TAG_RELABEL {
        arg = node_get(32, arg, 0)[0];
    }
    if !bms_is_empty(node_get(11, arg, 1)[1]) {
        return Ok(false);
    }
    // SAFETY: `xseed` is non-null.
    let x = unsafe { &*ap.xseed };
    if !x.unnest && ap.elem_rel.is_null() {
        return Ok(true);
    }
    if ap.elem_rel.is_null()
        || !x.unnest
        || (x.elem.r#fn != SAGG_E_EACH && x.elem.r#fn != SAGG_E_EACH_TEXT)
    {
        return Ok(false);
    }
    let root = p2u(ap.root);
    let parse = node_get(47, root, 0)[0];
    let tl = node_get(1, parse, 0)[3];
    let gsets = list_to_vec(node_get(1, parse, 1)[1])?;
    for sgc in list_to_vec(node_get(47, root, 0)[2])? {
        let e = pg_try(57, &[sgc, tl, 0, 0])?[0];
        let mut inner = e;
        while inner != 0 && tag_of(inner) == TAG_RELABEL {
            inner = node_get(32, inner, 0)[0];
        }
        let sg = node_get(29, sgc, 0);
        let in_all = gsets
            .iter()
            .all(|&s| list_member_int(s, sg[0] as i32).unwrap_or(false));
        if inner != 0
            && tag_of(inner) == TAG_VAR
            && var_is_map_key(p, inner)?
            && in_all
            && sg[1] != 0
            && coll_det(expr_type_mod_coll(e)?.2)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn agg_kind_of(
    p: *const CAggPlan,
    unfiltered: u64,
    g: &mut CSiftAggCall,
) -> Result<bool, SiftError> {
    if try_fn(
        1,
        sift_agg_agg_kind_with_constant as *mut c_void,
        &[unfiltered, p2u(g)],
    )?[0]
        != 0
    {
        return Ok(true);
    }
    if try_fn(
        1,
        sift_agg_agg_kind as *mut c_void,
        &[unfiltered, p2u(&raw mut g.kind)],
    )?[0]
        == 0
    {
        return Ok(false);
    }
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    if (g.kind == SAGG_COUNT || g.kind == SAGG_COUNT_DISTINCT)
        && (count_counts_rows_impl(p2u(ap.root), unfiltered)?
            || (g.kind == SAGG_COUNT_DISTINCT && distinct_counts_rows(p, unfiltered)?))
    {
        g.kind = SAGG_COUNT_STAR;
    } else if g.kind == SAGG_COUNT_DISTINCT
        && !ap.elem_rel.is_null()
        && !ap.ext_on_keeps_fact
        && distinct_key_of_row_impl(unfiltered, p2u(ap.rel))?
        && !mapped_distinct_cells_impl(p)?
    {
        let a0_e = node_get(28, list_nth(node_get(20, unfiltered, 0)[2], 0)?, 0)[0];
        let bt = base_type_oid(expr_type_mod_coll(a0_e)?.0)?;
        if try_fn(
            6,
            sift_agg_kind_takes as *mut c_void,
            &[u64::from(SAGG_COUNT_ROWS), u64::from(bt)],
        )?[0]
            != 0
        {
            g.kind = SAGG_COUNT_ROWS;
        }
    }
    Ok(true)
}

fn distinct_case_as_filter(a: u64) -> Result<u64, SiftError> {
    let a0 = node_get(20, a, 0);
    let a1 = node_get(20, a, 1);
    if a0[3] != 0 || a1[1] == 0 || list_len(a0[2]) != 1 || a1[2] != 0 {
        return Ok(a);
    }
    let ce = node_get(28, list_nth(a0[2], 0)?, 0)[0];
    if tag_of(ce) != TAG_CASE_EXPR {
        return Ok(a);
    }
    let c0 = node_get(33, ce, 0);
    if c0[0] != 0 || list_len(c0[1]) != 1 {
        return Ok(a);
    }
    if c0[2] != 0 && (tag_of(c0[2]) != TAG_CONST || ((node_get(13, c0[2], 0)[2] >> 32) & 1) == 0) {
        return Ok(a);
    }
    let cw = node_get(34, list_nth(c0[1], 0)?, 0);
    let nt = pg_try(41, &[cw[0], 0, 5])?[0];
    if nt == 0 || tag_of(nt) != TAG_NULL_TEST {
        return Ok(a);
    }
    let n0 = node_get(18, nt, 0);
    if n0[2] != 0 || n0[0] != 1 {
        return Ok(a);
    }
    let out = copy_object(a)?;
    node_set(18, out, 0, copy_object(cw[0])?, 0);
    let te = list_nth(node_get(20, out, 0)[2], 0)?;
    node_set(22, te, 0, copy_object(cw[1])?, 0);
    Ok(out)
}

pub fn compile_agg_native_impl(p: *mut CAggPlan, agg: u64) -> Result<bool, SiftError> {
    let mut snap: CSiftAggCompileSnap = unsafe { MaybeUninit::zeroed().assume_init() };
    let _ = try_fn(92, ptr::null_mut(), &[p2u(p), p2u(&raw mut snap)])?;
    let fc = try_fn(
        22,
        sift_agg_unnest_filter_as_case as *mut c_void,
        &[p2u(p), agg],
    )?[0];
    let a = distinct_case_as_filter(fc)?;
    let a0 = node_get(20, a, 0);
    let mut g: CSiftAggCall = unsafe { MaybeUninit::zeroed().assume_init() };
    g.restype = (a0[0] >> 32) as u32;
    let unfiltered = copy_object(a)?;
    node_set(18, unfiltered, 0, 0, 0);
    let (ph_ok, new_args) = placeholder_values_impl(p, a0[2])?;
    node_set(18, unfiltered, 1, new_args, 0);
    if !ph_ok || !agg_kind_of(p, unfiltered, &mut g)? {
        return Ok(false);
    }
    if a0[3] != 0 {
        match compile_filter_impl(p, a0[3])? {
            Some(fcl) => g.fclause = fcl,
            None => {
                let folded = try_fn(21, sift_agg_filter_fold as *mut c_void, &[a])?[0];
                let _ = try_fn(
                    32,
                    sift_agg_compile_restore as *mut c_void,
                    &[p2u(p), p2u(&raw const snap)],
                )?;
                return Ok(folded != 0 && compile_agg_native_impl(p, folded)?);
            }
        }
    }
    let u_args = node_get(20, unfiltered, 0)[2];
    if g.kind == SAGG_COUNT_DISTINCT && list_len(u_args) == 1 {
        let e0 = node_get(28, list_nth(u_args, 0)?, 0)[0];
        if tag_of(e0) == TAG_ROW_EXPR {
            if !compile_distinct_row(p, e0, &mut g)? {
                let _ = try_fn(
                    32,
                    sift_agg_compile_restore as *mut c_void,
                    &[p2u(p), p2u(&raw const snap)],
                )?;
                return Ok(false);
            }
            spec_room(p, false)?;
            // SAFETY: `spec.agg` has room.
            unsafe {
                let ap = &mut *p;
                *ap.spec.agg.add(ap.spec.naggs as usize) = g;
                ap.spec.naggs += 1;
            }
            return Ok(true);
        }
    }
    if g.kind != SAGG_COUNT_STAR {
        let two = g.kind == SAGG_ARG_MAX || g.kind == SAGG_ARG_MIN;
        let string_agg = g.kind == SAGG_STRING_AGG;
        let mut arg = if list_len(u_args) > 0 {
            let e0 = node_get(28, list_nth(u_args, 0)?, 0)[0];
            try_fn(24, sift_agg_plan_json_vars as *mut c_void, &[p2u(p), e0, 1])?[0]
        } else {
            0
        };
        // SAFETY: `p` is valid.
        let ap = unsafe { &mut *p };
        let prev_fc = ap.in_filter_case;
        if g.kind == SAGG_COUNT {
            let pvs = count_present_vars_impl(p2u(ap.root), unfiltered)?;
            for y in list_to_vec(pvs)? {
                arg = y;
                if try_fn(
                    4,
                    sift_agg_read_of as *mut c_void,
                    &[p2u(p), arg, 1, p2u(&raw mut g.arg)],
                )?[0]
                    != 0
                {
                    break;
                }
            }
        }
        let score = !two
            && !string_agg
            && !agg_kind_distinct(g.kind)
            && try_fn(
                3,
                sift_agg_score_col as *mut c_void,
                &[p2u(p), arg, p2u(&raw mut g.arg)],
            )?[0]
                != 0;
        let arg_raises = if !ap.root.is_null() {
            try_fn(
                1,
                agg_planned_expr_may_raise as *mut c_void,
                &[p2u(ap.root), arg],
            )?[0]
                != 0
        } else {
            try_fn(0, agg_node_may_raise as *mut c_void, &[arg])?[0] != 0
        };
        let derived_ok = !two
            && !agg_kind_valued(g.kind)
            && !(g.fclause != 0 && agg_ext_piped(ap.xseed) && arg_raises);
        ap.in_filter_case = a != agg;
        let check_pavg = ap.check_path_avg;
        let arg_ok = list_len(u_args) == if two || string_agg { 2 } else { 1 }
            && (score
                || ((try_fn(
                    4,
                    sift_agg_read_of as *mut c_void,
                    &[p2u(p), arg, u64::from(!two), p2u(&raw mut g.arg)],
                )?[0]
                    != 0
                    || try_fn(
                        3,
                        sift_agg_read_numeric_path as *mut c_void,
                        &[p2u(p), arg, p2u(&raw mut g.arg)],
                    )?[0]
                        != 0
                    || (derived_ok
                        && (try_fn(
                            4,
                            sift_agg_derived_col as *mut c_void,
                            &[p2u(p), arg, 0, p2u(&raw mut g.arg)],
                        )?[0]
                            != 0
                            || try_fn(
                                4,
                                sift_agg_pg_derived_col as *mut c_void,
                                &[p2u(p), arg, 0, p2u(&raw mut g.arg)],
                            )?[0]
                                != 0)))
                    && try_fn(
                        12,
                        sift_agg_kind_takes_col as *mut c_void,
                        &[p2u(&raw const g), u64::from(check_pavg)],
                    )?[0]
                        != 0))
            && !(agg_col_class(&g.arg) == SAGG_C_DATUM
                && !(g.kind == SAGG_COUNT_DISTINCT && sift_dkey_datum_type(g.arg.typid)));
        unsafe { (*p).in_filter_case = prev_fc };
        let arg2_ok = if arg_ok && two {
            let e1 = node_get(28, list_nth(u_args, 1)?, 0)[0];
            try_fn(
                4,
                sift_agg_plan_column as *mut c_void,
                &[p2u(p), e1, 0, p2u(&raw mut g.arg2)],
            )?[0]
                != 0
                && agg_arg_cmp_type(g.arg2.typid)
        } else {
            true
        };
        let coll_ok = if arg_ok && !string_agg {
            let e0 = node_get(28, list_nth(u_args, 0)?, 0)[0];
            let coll = expr_type_mod_coll(e0)?.2;
            try_fn(
                13,
                sift_agg_col_order_ok as *mut c_void,
                &[
                    u64::from(g.arg.typid),
                    u64::from(coll),
                    u64::from(g.kind == SAGG_MIN || g.kind == SAGG_MAX),
                ],
            )?[0]
                != 0
        } else {
            true
        };
        // SAFETY: `p` is valid.
        let ap = unsafe { &*p };
        let d_pg = arg_ok
            && g.arg.derive > 0
            && ap.spec.derive[(g.arg.derive - 1) as usize].kind == SVD_PG_EXPR;
        let d_num = arg_ok
            && g.arg.derive > 0
            && ap.spec.derive[(g.arg.derive - 1) as usize].kind == SVD_NUM_EXPR;
        let (ok, set_datum_scale) = native_agg_post_check(
            arg_ok,
            arg_ok && agg_class(g.arg.typid) == SAGG_C_NONE,
            d_pg,
            d_num,
            (SAGG_STDDEV_POP..=SAGG_VAR_SAMP).contains(&g.kind),
            matches!(g.kind, SAGG_SUM | SAGG_AVG | SAGG_COUNT),
            two,
            arg2_ok,
            string_agg,
            coll_ok,
        );
        if !ok {
            let _ = try_fn(
                32,
                sift_agg_compile_restore as *mut c_void,
                &[p2u(p), p2u(&raw const snap)],
            )?;
            return Ok(false);
        }
        if set_datum_scale {
            g.arg.scale = SIFT_AGG_SCALE_DATUM;
        }
    }
    spec_room(p, false)?;
    // SAFETY: `spec.agg` has room.
    unsafe {
        let ap = &mut *p;
        *ap.spec.agg.add(ap.spec.naggs as usize) = g;
        ap.spec.naggs += 1;
    }
    Ok(true)
}

fn compile_agg_gen(p: *mut CAggPlan, a: u64) -> Result<bool, SiftError> {
    let mut g: CSiftAggCall = unsafe { MaybeUninit::zeroed().assume_init() };
    let unfiltered = copy_object(a)?;
    node_set(18, unfiltered, 0, 0, 0);
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    let piped_clash = agg_ext_piped(ap.xseed)
        && try_fn(0, sift_agg_gen_raises as *mut c_void, &[list_make1(a)?])?[0] != 0
        && (ap.derive_raises
            || (!ap.xseed.is_null()
                && !unsafe { (*ap.xseed).jexpr.is_null() }
                && try_fn(
                    1,
                    agg_planned_virtual_expr_may_raise as *mut c_void,
                    &[p2u(ap.root), unsafe { p2u((*ap.xseed).jexpr) }],
                )?[0]
                    != 0)
            || try_fn(
                0,
                sift_agg_gen_raises as *mut c_void,
                &[p2u(ap.spec.gen_written)],
            )?[0]
                != 0);
    if piped_clash {
        return Ok(false);
    }
    let a0 = node_get(20, a, 0);
    let (ok1, na) = placeholder_values_impl(p, a0[2])?;
    if !ok1 {
        return Ok(false);
    }
    node_set(18, unfiltered, 1, na, 0);
    let da = node_get(20, a, 2)[0];
    let (ok2, nda) = placeholder_values_impl(p, da)?;
    if !ok2 {
        return Ok(false);
    }
    node_set(18, unfiltered, 8, nda, 0);
    let ref_p = try_fn(
        25,
        sift_agg_gen_compile as *mut c_void,
        &[p2u(p), unfiltered, p2u(&raw mut g)],
    )?[0];
    if ref_p == 0 {
        return Ok(false);
    }
    if a0[3] != 0 {
        match compile_filter_impl(p, a0[3])? {
            Some(fc) => g.fclause = fc,
            None => return Ok(false),
        }
    }
    spec_room(p, false)?;
    // SAFETY: `p` is valid and `spec.agg` has room.
    unsafe {
        let ap = &mut *p;
        ap.spec.genref = u2p(lappend(p2u(ap.spec.genref), ref_p)?);
        ap.spec.gen_written = u2p(lappend(p2u(ap.spec.gen_written), a)?);
        *ap.spec.agg.add(ap.spec.naggs as usize) = g;
        ap.spec.naggs += 1;
    }
    Ok(true)
}

pub fn key_index_of(p: *const CAggPlan, sref: u32) -> Result<i32, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    let gc = node_get(47, p2u(ap.root), 0)[2];
    for (i, sgc) in list_to_vec(gc)?.into_iter().enumerate() {
        if node_get(29, sgc, 0)[0] as u32 == sref {
            // SAFETY: `key_bit` has one entry per groupClause item.
            return Ok(unsafe { *ap.key_bit.add(i) });
        }
    }
    Ok(-1)
}

fn compile_grouping(p: *mut CAggPlan, gf: u64) -> Result<bool, SiftError> {
    let g0 = node_get(45, gf, 0);
    let refs = list_to_vec(g0[0])?;
    if refs.len() > SIFT_AGG_MAX_KEYS || g0[1] != 0 {
        return Ok(false);
    }
    let mut f = CSiftAggFunc {
        nargs: refs.len() as c_int,
        key: [0; SIFT_AGG_MAX_KEYS],
    };
    for (i, &r) in refs.iter().enumerate() {
        let k = key_index_of(p, r as u32)?;
        if k < 0 {
            return Ok(false);
        }
        f.key[i] = k;
    }
    spec_room(p, true)?;
    spec_room(p, false)?;
    // SAFETY: `spec.func` and `spec.agg` have room.
    unsafe {
        let ap = &mut *p;
        let fi = ap.spec.nfuncs;
        *ap.spec.func.cast::<CSiftAggFunc>().add(fi as usize) = f;
        ap.spec.nfuncs += 1;
        let mut call: CSiftAggCall = MaybeUninit::zeroed().assume_init();
        call.kind = SAGG_GROUPING;
        call.arg.attno = fi;
        call.restype = INT4OID;
        *ap.spec.agg.add(ap.spec.naggs as usize) = call;
        ap.spec.naggs += 1;
    }
    Ok(true)
}

pub fn compile_aggs(p: *mut CAggPlan, e: u64, order: i32) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    unsafe { (*p).jexpr_order = order };
    let vs = pg_try(
        51,
        &[
            e,
            (PVC_INCLUDE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS) as u64,
            0,
            0,
        ],
    )?[0];
    for mut n in list_to_vec(vs)? {
        let t = tag_of(n);
        if t != TAG_AGGREF && t != TAG_GROUPING_FUNC {
            continue;
        }
        if t == TAG_AGGREF {
            let cuts = unsafe { p2u((*p).cuts) };
            n = try_fn(22, sift_agg_cut_find as *mut c_void, &[cuts, n])?[0];
        }
        if scan_tlist_has(p, n)? {
            if t == TAG_GROUPING_FUNC
                && try_fn(1, sift_agg_const_grouping_ok as *mut c_void, &[p2u(p), n])?[0] == 0
            {
                return Ok(agg_refused_at(unsafe { &mut *p }, AGG_REFUSE_KEY, u2p(n)));
            }
            continue;
        }
        if t == TAG_AGGREF {
            let root = unsafe { p2u((*p).root) };
            let nonempty = root != 0 && {
                let parse = node_get(47, root, 0)[0];
                let q1 = node_get(1, parse, 1);
                q1[0] != 0 && q1[1] == 0
            };
            let norm = try_fn(
                23,
                sift_vn_bind_agg as *mut c_void,
                &[n, u64::from(nonempty)],
            )?[0];
            let (c0, c1) = if norm != 0 {
                (norm, n)
            } else {
                (
                    n,
                    try_fn(21, sift_vn_filter_to_case as *mut c_void, &[n])?[0],
                )
            };
            if !compile_agg_native_impl(p, c0)?
                && (c1 == 0 || !compile_agg_native_impl(p, c1)?)
                && !compile_agg_gen(p, n)?
            {
                return Ok(agg_refused_at(
                    unsafe { &mut *p },
                    AGG_REFUSE_AGGREGATE,
                    u2p(n),
                ));
            }
        } else if !compile_grouping(p, n)? {
            return Ok(agg_refused_at(unsafe { &mut *p }, AGG_REFUSE_KEY, u2p(n)));
        }
        add_scan_var(p, n)?;
    }
    Ok(true)
}

fn compile_bin(p: *mut CAggPlan, e: u64, k: *mut CSiftAggCol) -> Result<bool, SiftError> {
    let rs_fn = try_fn(98, ptr::null_mut(), &[])?[0];
    let rs = CSiftAggResolver {
        column: u2p(rs_fn),
        ctx: p.cast(),
        arith_ok: false,
        elem_relid: 0,
    };
    let (ok_dt, trunc_us, date_source) = date_trunc_bin_impl(p2u(&raw const rs), e, k)?;
    if ok_dt {
        // SAFETY: `p` is valid.
        let ap = unsafe { &mut *p };
        let idx = ap.spec.nbins as usize;
        ap.spec.bin[idx] = CSiftAggBin {
            key: ap.spec.nkeys,
            stride_us: trunc_us,
            origin: 0,
            date_source,
            out_date: expr_type_mod_coll(e)?.0 == DATEOID,
            status: 0,
        };
        ap.spec.nbins += 1;
        return Ok(true);
    }
    if tag_of(e) != TAG_FUNC_EXPR {
        return Ok(false);
    }
    let f = node_get(15, e, 0);
    let fi = pg_try(69, &[f[0]])?;
    if fi[1] as u32 != PG_CATALOG_NAMESPACE || list_len(f[3]) != 3 {
        return Ok(false);
    }
    if fi[0] == 0 || unsafe { CStr::from_ptr(u2p::<c_char>(fi[0])) }.to_bytes() != b"date_bin" {
        return Ok(false);
    }
    let stride = list_nth(f[3], 0)?;
    let origin = list_nth(f[3], 2)?;
    let mut shape: SiftDateBinShape = unsafe { MaybeUninit::zeroed().assume_init() };
    shape.stride_const = tag_of(stride) == TAG_CONST;
    shape.origin_const = tag_of(origin) == TAG_CONST;
    if shape.stride_const && shape.origin_const {
        let sk = node_get(13, stride, 0);
        let ok_c = node_get(13, origin, 0);
        shape.stride_null = ((sk[2] >> 32) & 1) != 0;
        shape.origin_null = ((ok_c[2] >> 32) & 1) != 0;
        if !shape.stride_null {
            let iv = node_get(41, stride, 0);
            shape.stride = SiftInterval16 {
                time: iv[3] as i64,
                day: iv[2] as i64 as i32,
                month: iv[1] as i64 as i32,
            };
        }
        shape.origin = if shape.origin_null { 0 } else { ok_c[3] as i64 };
        let arg1 = list_nth(f[3], 1)?;
        let col_ok = try_fn(
            4,
            sift_agg_plan_column as *mut c_void,
            &[p2u(p), arg1, 0, p2u(k)],
        )?[0]
            != 0;
        let kt = unsafe { (*k).typid };
        shape.source_ok =
            col_ok && (kt == TIMESTAMPOID || kt == TIMESTAMPTZOID) && ok_c[0] as u32 == kt;
    }
    let mut bin: SiftDateBin = unsafe { MaybeUninit::zeroed().assume_init() };
    let verdict = unsafe { sift_shape_datebin(&raw const shape, &raw mut bin) };
    // SSV_OK=0, SSV_DATEBIN_MONTHS=5, SSV_DATEBIN_STRIDE=6, SSV_DATEBIN_ORIGIN=7
    if !matches!(verdict, 0 | 5 | 6 | 7) {
        return Ok(false);
    }
    let (stride_us, origin, status) = if verdict == 6 {
        let mut cbin: CSiftDateBin = unsafe { MaybeUninit::zeroed().assume_init() };
        let stride = CSiftInterval16 {
            time: shape.stride.time,
            day: shape.stride.day,
            month: shape.stride.month,
        };
        unsafe { sift_datebin_init(&raw mut cbin, &raw const stride, shape.origin) };
        (cbin.stride_us, cbin.origin, cbin.stride_status)
    } else {
        (bin.stride_us, bin.origin, bin.stride_status as u32)
    };
    // SAFETY: `p` is valid.
    let ap = unsafe { &mut *p };
    let idx = ap.spec.nbins as usize;
    ap.spec.bin[idx] = CSiftAggBin {
        key: ap.spec.nkeys,
        stride_us,
        origin,
        date_source: false,
        out_date: false,
        status,
    };
    ap.spec.nbins += 1;
    Ok(true)
}

pub fn affine_key(p: *mut CAggPlan, e: u64) -> Result<bool, SiftError> {
    let (v, delta, typid) = affine_of_impl(e)?;
    let mut base = zero_col();
    // SAFETY: `p` is valid.
    let ap = unsafe { &mut *p };
    let gsets = node_get(1, node_get(47, p2u(ap.root), 0)[0], 1)[1];
    let base_ok = v != 0
        && ap.spec.nkeys > 0
        && gsets == 0
        && try_fn(
            4,
            sift_agg_plan_column as *mut c_void,
            &[p2u(p), v, 0, p2u(&raw mut base)],
        )?[0]
            != 0;
    let (k0_att, k0_der, k0_typ) = if ap.spec.nkeys > 0 {
        let k0 = unsafe { *ap.spec.key };
        (k0.attno, k0.derive, k0.typid)
    } else {
        (0, 0, 0)
    };
    let (ok, lo, hi) = affine_key_prepare(
        v != 0,
        ap.spec.nkeys,
        gsets != 0,
        base_ok,
        base.attno,
        k0_att,
        k0_der,
        k0_typ,
        typid,
        typid == INT4OID,
        ap.spec.affine,
        ap.spec.aff_lo,
        ap.spec.aff_hi,
    );
    if !ok {
        return Ok(false);
    }
    ap.spec.aff_lo = lo;
    ap.spec.aff_hi = hi;
    if !ap.spec.affine {
        ap.spec.affine = true;
        ap.spec.aff_type = typid;
    }
    let (nlo, nhi) = sift_planner::plan_rewrites::rewrite::affine_range(
        typid,
        delta,
        ap.spec.aff_lo,
        ap.spec.aff_hi,
    );
    ap.spec.aff_lo = nlo;
    ap.spec.aff_hi = nhi;
    Ok(true)
}

pub fn compile_sort_key_impl(
    p: *mut CAggPlan,
    source: u64,
    k: *mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let mut value = source;
    while tag_of(value) == TAG_RELABEL {
        let rl = node_get(32, value, 0);
        let (at, atm, _) = expr_type_mod_coll(rl[0])?;
        if rl[1] as u32 != at || (rl[2] as i64 as i32) != atm {
            break;
        }
        value = rl[0];
    }
    let e = try_fn(
        24,
        sift_agg_plan_json_vars as *mut c_void,
        &[p2u(p), value, 1],
    )?[0];
    if try_fn(3, sift_agg_score_col as *mut c_void, &[p2u(p), e, p2u(k)])?[0] != 0 {
        return Ok(true);
    }
    let rel = plan_rel_impl(p)?;
    let no_xseed = unsafe { (*p).xseed.is_null() };
    let ok = (no_xseed
        && try_fn(
            3,
            sift_agg_json_group as *mut c_void,
            &[p2u(&raw const rel), e, p2u(k)],
        )?[0]
            != 0)
        || try_fn(4, sift_agg_read_of as *mut c_void, &[p2u(p), e, 0, p2u(k)])?[0] != 0
        || compile_bin(p, e, k)?
        || try_fn(
            4,
            sift_agg_derived_col as *mut c_void,
            &[p2u(p), e, 1, p2u(k)],
        )?[0]
            != 0
        || try_fn(
            4,
            sift_agg_pg_derived_col as *mut c_void,
            &[p2u(p), e, 1, p2u(k)],
        )?[0]
            != 0
        || (base_type_oid(expr_type_mod_coll(e)?.0)? == NUMERICOID
            && try_fn(
                4,
                sift_agg_plan_column as *mut c_void,
                &[p2u(p), e, 1, p2u(k)],
            )?[0]
                != 0);
    if ok {
        let cs = if value != source { source } else { e };
        unsafe { (*k).collid = expr_type_mod_coll(cs)?.2 };
        return Ok(true);
    }
    Ok(false)
}
