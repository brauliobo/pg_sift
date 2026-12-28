//! Rust implementation of core aggregate planning (`plan_core`), replacing
//! `src/host_pg/agg_plan_pl_plan.c`.

#![cfg(feature = "host-pg")]

use crate::ile::safety_pred;
use crate::ile::util;
use crate::plan::cte::cols_api;
use crate::plan::cte::leaf;
use crate::plan::host::fields;
use crate::plan::host::invoke;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::throwing;
use core::ffi::c_void;
use core::ffi::{CStr, c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::agg::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_C_DATUM, SAGG_C_NONE, SAGG_COUNT,
    SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_MAX, SAGG_MIN,
    SAGG_STDDEV_POP, SAGG_STRING_AGG, SAGG_SUM, SAGG_VAR_SAMP,
};
use sift_abi::pg::{DATEOID, INT4OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_vec::cte_plan::plan::{AffineKeyPrepareArgs, affine_key_prepare};
use sift_vec::cte_plan::plan::{NativeAggPostCheckArgs, native_agg_post_check};
use sift_vec::cte_plan::plan::{XdimKeyIsMapKeyArgs, xdim_key_is_map_key};

use crate::hooks::sift_datebin_init;
use crate::hooks::sift_dkey_datum_type;
use crate::plan::host::inlines::sift_agg_ext_piped;
use crate::plan::ir::shape_refuse::{
    SiftDateBin, SiftDateBinShape, SiftInterval16, sift_shape_datebin,
};
use sift_abi::ffi::CSiftInterval16;
use sift_pg_agg_abi::agg::{CSiftAggBin, CSiftAggCall, SIFT_AGG_MAX_DCOLS, SIFT_AGG_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::core_tseries_win::CSiftDateBin;

use crate::hooks::{sift_agg_col_order_ok, sift_agg_gen_compile};
use crate::plan::abi::rewrite::{
    AGG_REFUSE_AGGREGATE, CAggPlan, CSiftAggCompileSnap, CSiftAggFunc, CSiftAggRel,
    CSiftAggResolver, PVC_INCLUDE_AGGREGATES, PVC_RECURSE_PLACEHOLDERS,
    REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_CASE_EXPR as TAG_CASE_EXPR,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_RELABEL as TAG_RELABEL,
    REWRITE_TAG_ROW_EXPR as TAG_ROW_EXPR, REWRITE_TAG_VAR as TAG_VAR, SAGG_J_INNER_EQUI,
    SAGG_SRC_ELEM, SIFT_AGG_SCALE_DATUM, SVD_PG_EXPR, TAG_FUNC_EXPR, TAG_GROUPING_FUNC,
    TAG_NULL_TEST, agg_arg_cmp_type, agg_class, agg_col_class, agg_kind_distinct, agg_kind_valued,
    agg_refused_at, zero_col,
};
use crate::plan::bridge::ast_helpers::{base_type_oid, coll_det, mapped_distinct_cells_impl};
use crate::plan::bridge::pg::bms_is_empty;
use crate::plan::bridge::pg::bms_is_member;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::expr_type_mod_coll;
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_make1;
use crate::plan::bridge::pg::list_member_int;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::palloc;
use crate::plan::bridge::pg::pg_equal;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::pg::tlist_add;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::{
    AGG_REFUSE_KEY, PG_CATALOG_NAMESPACE, SAGG_E_EACH, SAGG_E_EACH_TEXT, SVD_NUM_EXPR,
};
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::pb::exports::card::sift_agg_score_col;
use crate::plan::pb::exports::{
    sift_agg_agg_kind, sift_agg_agg_kind_with_constant, sift_agg_kind_takes,
    sift_agg_kind_takes_col,
};
use crate::plan::qual::exports::sift_agg_json_group;
use crate::plan::rewrites::offset_sums::{
    affine_of_impl, count_counts_rows_impl, count_present_vars_impl, date_trunc_bin_impl,
    distinct_key_of_row_impl,
};
use crate::plan::s1::exports::{sift_agg_filter_fold, sift_vn_bind_agg, sift_vn_filter_to_case};
use crate::plan::tail::key_push::compile_filter_impl;
use crate::plan::tail::rows_out::placeholder_values_impl;
use crate::plan::unnest::plan::sift_agg_unnest_filter_as_case;

pub fn plan_rel_impl(p: *const CAggPlan) -> Result<CSiftAggRel, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    let relid = (nodes::relation(ap.rel.cast())[0] & 0xFFFF) as u32;
    let notnull = cols_api::plan_rows_notnull_rs(p.cast_mut().cast())?;
    let int_casts = if !ap.ops.is_null() {
        let jbits = nodes::features(ap.ops.cast())[2];
        let has_j = nodes::store_ops(ap.ops.cast())[2] != 0;
        has_j && ((jbits >> 2) & 1) != 0 && (ap.members || (jbits & 1) != 0)
    } else {
        false
    };
    Ok(CSiftAggRel {
        relid,
        reloid: ap.relid,
        index: ap.index.cast(),
        colrel: ap.colrel,
        table: if ap.is_table {
            &raw const ap.sch
        } else {
            ptr::null()
        },
        ops: ap.ops,
        notnull: notnull.cast_const().cast(),
        numeric_paths: false,
        int_casts,
    })
}

pub fn scan_tlist_has(p: *const CAggPlan, e: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let tl = unsafe { (*p).scan_tlist };
    if tl.is_null() {
        return Ok(false);
    }
    let eh = util::node_hash_impl(e)?;
    for &te in crate::plan::host::client::ptr_list_slice(tl) {
        let cand = read::tle_expr(te as usize as *mut sift_abi::PgNode).cast::<c_void>();
        if cand == e.cast()
            || (util::node_hash_impl(cand.cast_const().cast())? == eh && pg_equal(cand.cast(), e)?)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn add_scan_var(p: *mut CAggPlan, e: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    if scan_tlist_has(p, e)? {
        return Ok(());
    }
    // SAFETY: `p` is valid.
    let ap = unsafe { &mut *p };
    let mut tl = ap.scan_tlist;
    tlist_add(&mut tl, copy_object(e)?, ptr::null_mut(), false)?;
    ap.scan_tlist = tl;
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
        ap.spec.func = if ap.spec.func.is_null() {
            palloc(bytes)?.cast()
        } else {
            (crate::plan::host::pg::resize(ap.spec.func.cast(), bytes as u64)?).cast()
        };
    } else {
        let bytes = (*cap as usize) * core::mem::size_of::<CSiftAggCall>();
        ap.spec.agg = (if ap.spec.agg.is_null() {
            palloc(bytes)?
        } else {
            crate::plan::host::pg::resize(ap.spec.agg.cast::<c_void>().cast(), bytes as u64)?
        })
        .cast();
    }
    Ok(())
}

fn compile_distinct_row(
    p: *mut CAggPlan,
    row: *mut sift_abi::PgNode,
    g: &mut CSiftAggCall,
) -> Result<bool, SiftError> {
    let args = nodes::arguments(row)[0] as usize as *mut sift_abi::PgNode;
    if args.is_null() || list_len(args) as usize > SIFT_AGG_MAX_DCOLS {
        return Ok(false);
    }
    let mut n = 0usize;
    for &e in leaf::p_list_slice(args) {
        let col = if n == 0 {
            &mut g.arg
        } else {
            &mut g.xcol[n - 1]
        };
        if !cols_api::plan_column_rs(
            p.cast(),
            e as usize as *mut sift_abi::PgNode,
            true,
            ptr::from_mut(col).cast(),
        )? || invoke::bool_u32_u32(
            sift_agg_kind_takes as *mut sift_abi::PgNode,
            u64::from(SAGG_COUNT_DISTINCT),
            u64::from(col.typid),
        )? == 0
            || invoke::bool_u32_u32_bool(
                sift_agg_col_order_ok as *mut sift_abi::PgNode,
                u64::from(col.typid),
                u64::from(expr_type_mod_coll(e as usize as *mut sift_abi::PgNode)?.2),
                0,
            )? == 0
        {
            return Ok(false);
        }
        n += 1;
    }
    g.nxcols = (n - 1) as c_int;
    Ok(true)
}

fn var_is_map_key(p: *const CAggPlan, kv: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    let v0 = nodes::var(kv);
    let v1 = nodes::var_source(kv);
    if (v0[2] as u32) != 0 || !bms_is_empty(v1[1]) {
        return Ok(false);
    }
    let varno = v0[0] as u32;
    let varattno = v0[1] as i64 as i32;
    if varno == (nodes::relation(ap.elem_rel.cast())[0] & 0xFFFF) as u32 && varattno == 1 {
        return Ok(true);
    }
    // SAFETY: `xseed` is valid.
    let x = unsafe { &*ap.xseed };
    let n_dims = x.ndims.min(list_len(ap.dim_rels.cast()));
    for d in 0..n_dims {
        let xd = &x.dim[d as usize];
        let drel = list_nth(ap.dim_rels.cast(), d)?.cast::<c_void>();
        let dm = xd.mode == SAGG_J_INNER_EQUI
            && bms_is_member(varno as i32, read::relopt_relids(drel).cast())?;
        for k in 0..xd.nkeys as usize {
            if xdim_key_is_map_key(XdimKeyIsMapKeyArgs {
                dim_matches: dm,
                is_src_elem: xd.fsrc[k] == SAGG_SRC_ELEM,
                fslot: xd.fslot[k],
                kx: xd.kx[k],
                kres: xd.kres[k],
                null_safe_bit: (xd.null_safe >> k) & 1,
                ftype: xd.ftype[k],
                ktype: xd.ktype[k],
                kcol: i32::from(xd.kcol[k]),
                varattno,
                kvarno: xd.kvarno[k],
                varno,
            }) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn distinct_counts_rows(
    p: *const CAggPlan,
    unfiltered: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    if !ap.series_rel.is_null()
        || ap.ext_on_keeps_fact
        || ap.xseed.is_null()
        || (unsafe { (*ap.xseed).ndims } > 0 && !ap.ext_no_fanout)
        || !distinct_key_of_row_impl(unfiltered, ap.rel.cast())?
    {
        return Ok(false);
    }
    let mut arg =
        (read::tle_expr(list_nth((read::agg_args(unfiltered)).cast(), 0)?.cast::<c_void>()))
            .cast::<c_void>();
    while tag_of(arg.cast()) == TAG_RELABEL {
        arg = (nodes::relabel(arg.cast())[0] as usize as *mut sift_abi::PgNode).cast();
    }
    if !bms_is_empty(crate::plan::host::client::fd_get(
        arg.cast_const().cast(),
        fields::FD_VAR_VARNULLINGRELS,
    )) {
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
    let root = ap.root.cast::<c_void>();
    let parse = read::planner_parse(root).cast::<c_void>();
    let tl = read::query_target_list(parse).cast::<c_void>();
    let gsets = leaf::p_list_slice(read::query_grouping_sets(parse).cast::<c_void>().cast());
    for &sgc in leaf::p_list_slice(read::planner_groups(root).cast::<c_void>().cast()) {
        let e = throwing::sort_expression(sgc, tl.cast())?;
        let mut inner = e;
        while !inner.is_null() && tag_of(inner) == TAG_RELABEL {
            inner = nodes::relabel(inner)[0] as usize as *mut sift_abi::PgNode;
        }
        let sg = nodes::sort_group(sgc);
        let in_all = gsets
            .iter()
            .all(|&s| list_member_int(s, sg[0] as i32).unwrap_or(false));
        if !inner.is_null()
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
    unfiltered: *mut sift_abi::PgNode,
    g: &mut CSiftAggCall,
) -> Result<bool, SiftError> {
    if invoke::bool_ptr_ptr(
        sift_agg_agg_kind_with_constant as *mut sift_abi::PgNode,
        unfiltered,
        ptr::from_mut(g).cast(),
    )? != 0
    {
        return Ok(true);
    }
    if invoke::bool_ptr_ptr(
        sift_agg_agg_kind as *mut sift_abi::PgNode,
        unfiltered,
        (&raw mut g.kind).cast(),
    )? == 0
    {
        return Ok(false);
    }
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    if (g.kind == SAGG_COUNT || g.kind == SAGG_COUNT_DISTINCT)
        && (count_counts_rows_impl(ap.root.cast(), unfiltered)?
            || (g.kind == SAGG_COUNT_DISTINCT && distinct_counts_rows(p, unfiltered)?))
    {
        g.kind = SAGG_COUNT_STAR;
    } else if g.kind == SAGG_COUNT_DISTINCT
        && !ap.elem_rel.is_null()
        && !ap.ext_on_keeps_fact
        && distinct_key_of_row_impl(unfiltered, ap.rel.cast())?
        && !mapped_distinct_cells_impl(p)?
    {
        let a0_e =
            read::tle_expr(list_nth((read::agg_args(unfiltered)).cast(), 0)?.cast::<c_void>())
                .cast::<c_void>();
        let bt = base_type_oid(expr_type_mod_coll(a0_e.cast())?.0)?;
        if invoke::bool_u32_u32(
            sift_agg_kind_takes as *mut sift_abi::PgNode,
            u64::from(SAGG_COUNT_ROWS),
            u64::from(bt),
        )? != 0
        {
            g.kind = SAGG_COUNT_ROWS;
        }
    }
    Ok(true)
}

fn distinct_case_as_filter(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let a0 = nodes::aggregate(a);
    let a1 = nodes::aggregate_options(a);
    if a0[3] != 0
        || a1[1] == 0
        || list_len(a0[2] as usize as *mut sift_abi::PgNode) != 1
        || a1[2] != 0
    {
        return Ok(a);
    }
    let ce =
        (read::tle_expr(list_nth(a0[2] as usize as *mut sift_abi::PgNode, 0)?.cast::<c_void>()))
            .cast::<c_void>();
    if tag_of(ce.cast()) != TAG_CASE_EXPR {
        return Ok(a);
    }
    let c0 = nodes::case_expr(ce.cast());
    if c0[0] != 0 || list_len(c0[1] as usize as *mut sift_abi::PgNode) != 1 {
        return Ok(a);
    }
    if c0[2] != 0
        && (tag_of(c0[2] as usize as *mut sift_abi::PgNode) != TAG_CONST
            || ((nodes::constant(c0[2] as usize as *mut sift_abi::PgNode)[2] >> 32) & 1) == 0)
    {
        return Ok(a);
    }
    let cw = nodes::case_when(list_nth(c0[1] as usize as *mut sift_abi::PgNode, 0)?.cast());
    let nt = throwing::strip_relabel(cw[0] as usize as *mut sift_abi::PgNode)?;
    if nt.is_null() || tag_of(nt) != TAG_NULL_TEST {
        return Ok(a);
    }
    let n0 = nodes::null_test(nt);
    if n0[2] != 0 || n0[0] != 1 {
        return Ok(a);
    }
    let out = copy_object(a)? as usize as *mut sift_abi::PgNode;
    set::agg_filter(out, copy_object(cw[0] as usize as *mut sift_abi::PgNode)?);
    let te = list_nth((read::agg_args(out)).cast(), 0)?.cast::<c_void>();
    set::target_expr(
        te.cast(),
        copy_object(cw[1] as usize as *mut sift_abi::PgNode)?,
    );
    Ok(out)
}

pub fn compile_agg_native_impl(
    p: *mut CAggPlan,
    agg: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let mut snap: CSiftAggCompileSnap = unsafe { MaybeUninit::zeroed().assume_init() };
    let _ = invoke::compile_snapshot(p.cast(), (&raw mut snap).cast())?;
    let fc = invoke::ptr_ptr_ptr(
        sift_agg_unnest_filter_as_case as *mut sift_abi::PgNode,
        p.cast(),
        agg,
    )?;
    let a = distinct_case_as_filter(fc)?;
    let a0 = nodes::aggregate(a);
    let mut g: CSiftAggCall = unsafe { MaybeUninit::zeroed().assume_init() };
    g.restype = (a0[0] >> 32) as u32;
    let unfiltered = copy_object(a)? as usize as *mut sift_abi::PgNode;
    set::agg_filter(unfiltered, 0);
    let (ph_ok, new_args) = placeholder_values_impl(p, a0[2])?;
    set::agg_args(unfiltered, new_args as usize as *mut sift_abi::PgNode);
    if !ph_ok || !agg_kind_of(p, unfiltered, &mut g)? {
        return Ok(false);
    }
    if a0[3] != 0 {
        match compile_filter_impl(p, a0[3])? {
            Some(fcl) => g.fclause = fcl,
            None => {
                let folded = invoke::ptr_ptr(sift_agg_filter_fold as *mut sift_abi::PgNode, a)?;
                crate::plan::star::plan::star_compile_restore(
                    p.cast(),
                    (&raw const snap).cast_mut().cast(),
                )?;
                return Ok(!folded.is_null() && compile_agg_native_impl(p, folded)?);
            }
        }
    }
    let u_args = read::agg_args(unfiltered).cast::<c_void>();
    if g.kind == SAGG_COUNT_DISTINCT && list_len(u_args.cast()) == 1 {
        let e0 = (read::tle_expr(list_nth(u_args.cast(), 0)?.cast::<c_void>())).cast::<c_void>();
        if tag_of(e0.cast()) == TAG_ROW_EXPR {
            if !compile_distinct_row(p, e0.cast(), &mut g)? {
                crate::plan::star::plan::star_compile_restore(
                    p.cast(),
                    (&raw const snap).cast_mut().cast(),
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
        let mut arg = if list_len(u_args.cast()) > 0 {
            let e0 = read::tle_expr(list_nth(u_args.cast(), 0)?.cast::<c_void>()).cast::<c_void>();
            cols_api::plan_json_vars_or_test_rs(p.cast(), (e0) as usize as u64, true, false)?
                as usize as *mut sift_abi::PgNode
        } else {
            ptr::null_mut::<sift_abi::PgNode>().cast()
        };
        // SAFETY: `p` is valid.
        let ap = unsafe { &mut *p };
        let prev_fc = ap.in_filter_case;
        if g.kind == SAGG_COUNT {
            let pvs = count_present_vars_impl(ap.root.cast(), unfiltered)?;
            for &y in leaf::p_list_slice(pvs) {
                arg = y as usize as *mut sift_abi::PgNode;
                if cols_api::read_of_rs(p.cast(), arg, true, (&raw mut g.arg).cast())? {
                    break;
                }
            }
        }
        let score = !two
            && !string_agg
            && !agg_kind_distinct(g.kind)
            && invoke::bool_ptr_ptr_ptr(
                sift_agg_score_col as *mut sift_abi::PgNode,
                p.cast(),
                arg,
                (&raw mut g.arg).cast(),
            )? != 0;
        let arg_raises = if !ap.root.is_null() {
            safety_pred::planned_expr_may_raise_impl(ap.root, arg)?
        } else {
            safety_pred::node_may_raise_impl(arg)?
        };
        let derived_ok = !two
            && !agg_kind_valued(g.kind)
            && !(g.fclause != 0 && sift_agg_ext_piped(ap.xseed.cast()) && arg_raises);
        ap.in_filter_case = a != agg;
        let check_pavg = ap.check_path_avg;
        let arg_ok = list_len(u_args.cast()) == if two || string_agg { 2 } else { 1 }
            && (score
                || ((cols_api::read_of_rs(p.cast(), arg, !two, (&raw mut g.arg).cast())?
                    || cols_api::read_numeric_path_rs(
                        p.cast(),
                        arg as usize as u64,
                        (&raw mut g.arg).cast(),
                    )?
                    || (derived_ok
                        && (cols_api::derived_col_rs(
                            p.cast(),
                            arg,
                            false,
                            (&raw mut g.arg).cast(),
                        )? || cols_api::pg_derived_col_rs(
                            p.cast(),
                            arg,
                            false,
                            (&raw mut g.arg).cast(),
                        )?)))
                    && invoke::bool_ptr_bool(
                        sift_agg_kind_takes_col as *mut sift_abi::PgNode,
                        (&raw const g).cast_mut().cast(),
                        u64::from(check_pavg),
                    )? != 0))
            && !(agg_col_class(&g.arg) == SAGG_C_DATUM
                && !(g.kind == SAGG_COUNT_DISTINCT && sift_dkey_datum_type(g.arg.typid)));
        unsafe { (*p).in_filter_case = prev_fc };
        let arg2_ok = if arg_ok && two {
            let e1 = read::tle_expr(list_nth(u_args.cast(), 1)?.cast::<c_void>()).cast::<c_void>();
            cols_api::plan_column_rs(p.cast(), e1.cast(), false, (&raw mut g.arg2).cast())?
                && agg_arg_cmp_type(g.arg2.typid)
        } else {
            true
        };
        let coll_ok = if arg_ok && !string_agg {
            let e0 = read::tle_expr(list_nth(u_args.cast(), 0)?.cast::<c_void>()).cast::<c_void>();
            let coll = expr_type_mod_coll(e0.cast())?.2;
            invoke::bool_u32_u32_bool(
                sift_agg_col_order_ok as *mut sift_abi::PgNode,
                u64::from(g.arg.typid),
                u64::from(coll),
                u64::from(g.kind == SAGG_MIN || g.kind == SAGG_MAX),
            )? != 0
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
        let (ok, set_datum_scale) = native_agg_post_check(NativeAggPostCheckArgs {
            arg_ok,
            class_is_none: arg_ok && agg_class(g.arg.typid) == SAGG_C_NONE,
            derive_is_pg_expr: d_pg,
            derive_is_num_expr: d_num,
            is_moment_kind: (SAGG_STDDEV_POP..=SAGG_VAR_SAMP).contains(&g.kind),
            is_sum_avg_count: matches!(g.kind, SAGG_SUM | SAGG_AVG | SAGG_COUNT),
            two,
            arg2_ok,
            string_agg,
            coll_order_ok: coll_ok,
        });
        if !ok {
            crate::plan::star::plan::star_compile_restore(
                p.cast(),
                (&raw const snap).cast_mut().cast(),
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

fn compile_agg_gen(p: *mut CAggPlan, a: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let mut g: CSiftAggCall = unsafe { MaybeUninit::zeroed().assume_init() };
    let unfiltered = copy_object(a)? as usize as *mut sift_abi::PgNode;
    set::agg_filter(unfiltered, 0);
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    let piped_clash = sift_agg_ext_piped(ap.xseed.cast())
        && cols_api::gen_raises_rs(list_make1(a)?)?
        && (ap.derive_raises
            || (!ap.xseed.is_null()
                && !unsafe { (*ap.xseed).jexpr.is_null() }
                && safety_pred::planned_virtual_opt_impl(
                    ap.root,
                    unsafe { (*ap.xseed).jexpr.cast() },
                    false,
                )?)
            || cols_api::gen_raises_rs(ap.spec.gen_written.cast())?);
    if piped_clash {
        return Ok(false);
    }
    let a0 = nodes::aggregate(a);
    let (ok1, na) = placeholder_values_impl(p, a0[2])?;
    if !ok1 {
        return Ok(false);
    }
    set::agg_args(unfiltered, na as usize as *mut sift_abi::PgNode);
    let da = nodes::aggregate_position(a)[0];
    let (ok2, nda) = placeholder_values_impl(p, da)?;
    if !ok2 {
        return Ok(false);
    }
    set::direct_args(unfiltered, nda);
    let ref_p = invoke::ptr_ptr_ptr_ptr(
        sift_agg_gen_compile as *mut sift_abi::PgNode,
        p.cast(),
        unfiltered,
        (&raw mut g).cast(),
    )?;
    if ref_p.is_null() {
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
        ap.spec.genref = (lappend(ap.spec.genref.cast(), (ref_p) as usize as u64)?).cast();
        ap.spec.gen_written = (lappend(ap.spec.gen_written.cast(), a as usize as u64)?).cast();
        *ap.spec.agg.add(ap.spec.naggs as usize) = g;
        ap.spec.naggs += 1;
    }
    Ok(true)
}

pub fn key_index_of(p: *const CAggPlan, sref: u32) -> Result<i32, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    let gc = nodes::planner(ap.root.cast())[2] as usize as *mut sift_abi::PgNode;
    for (i, &sgc) in leaf::p_list_slice(gc).iter().enumerate() {
        if nodes::sort_group(sgc)[0] as u32 == sref {
            // SAFETY: `key_bit` has one entry per groupClause item.
            return Ok(unsafe { *ap.key_bit.add(i) });
        }
    }
    Ok(-1)
}

fn compile_grouping(p: *mut CAggPlan, gf: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let g0 = nodes::grouping_function(gf);
    let refs = list_to_vec(g0[0] as usize as *mut sift_abi::PgList)?;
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

pub fn compile_aggs(
    p: *mut CAggPlan,
    e: *mut sift_abi::PgNode,
    order: i32,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        (*p).jexpr_order = order;
        let vs = throwing::var_clause(
            e,
            (PVC_INCLUDE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS) as u64,
        )?;
        for &n in leaf::p_list_slice(vs) {
            let mut n = n as usize as *mut sift_abi::PgNode;
            let t = tag_of(n);
            if t != TAG_AGGREF && t != TAG_GROUPING_FUNC {
                continue;
            }
            if t == TAG_AGGREF {
                let cuts = (*p).cuts;
                n = crate::plan::pb::misc::cut_find_rs(cuts.cast(), n)?;
            }
            if scan_tlist_has(p, n)? {
                if t == TAG_GROUPING_FUNC
                    && !crate::plan::pb::rules_cte::const_grouping_ok_rs(p.cast(), n)?
                {
                    return Ok(agg_refused_at(&mut *p, AGG_REFUSE_KEY, n.cast()));
                }
                continue;
            }
            if t == TAG_AGGREF {
                let root = (*p).root.cast::<c_void>();
                let nonempty = !root.is_null() && {
                    let parse = read::planner_parse(root).cast::<c_void>();
                    let q1 = nodes::grouping(parse.cast());
                    q1[0] != 0 && q1[1] == 0
                };
                let norm = invoke::ptr_ptr_bool(
                    sift_vn_bind_agg as *mut sift_abi::PgNode,
                    n,
                    u64::from(nonempty),
                )?;
                let (c0, c1) = if !norm.is_null() {
                    (norm, n)
                } else {
                    (
                        n,
                        invoke::ptr_ptr(sift_vn_filter_to_case as *mut sift_abi::PgNode, n)?,
                    )
                };
                if !compile_agg_native_impl(p, c0)?
                    && (c1.is_null() || !compile_agg_native_impl(p, c1)?)
                    && !compile_agg_gen(p, n)?
                {
                    return Ok(agg_refused_at(&mut *p, AGG_REFUSE_AGGREGATE, n.cast()));
                }
            } else if !compile_grouping(p, n)? {
                return Ok(agg_refused_at(&mut *p, AGG_REFUSE_KEY, n.cast()));
            }
            add_scan_var(p, n)?;
        }
        Ok(true)
    }
}

fn compile_bin(
    p: *mut CAggPlan,
    e: *mut sift_abi::PgNode,
    k: *mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let rs_fn = invoke::column_resolver()? as usize as *mut sift_abi::PgNode;
    let rs = CSiftAggResolver {
        column: rs_fn.cast_const().cast(),
        ctx: p.cast(),
        arith_ok: false,
        elem_relid: 0,
    };
    let (ok_dt, trunc_us, date_source) =
        date_trunc_bin_impl((&raw const rs).cast_mut().cast(), e, k)?;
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
    let f = nodes::function(e);
    let fi = catalog::function_info(f[0])?;
    if fi.1 as u32 != PG_CATALOG_NAMESPACE || list_len(f[3] as usize as *mut sift_abi::PgNode) != 3
    {
        return Ok(false);
    }
    if fi.0 == 0 || unsafe { CStr::from_ptr(u2p::<c_char>(fi.0)) }.to_bytes() != b"date_bin" {
        return Ok(false);
    }
    let stride = list_nth(f[3] as usize as *mut sift_abi::PgNode, 0)?.cast::<c_void>();
    let origin = list_nth(f[3] as usize as *mut sift_abi::PgNode, 2)?.cast::<c_void>();
    let mut shape = SiftDateBinShape::default();
    shape.stride_const = tag_of(stride.cast()) == TAG_CONST;
    shape.origin_const = tag_of(origin.cast()) == TAG_CONST;
    if shape.stride_const && shape.origin_const {
        let sk = nodes::constant(stride.cast());
        let ok_c = nodes::constant(origin.cast());
        shape.stride_null = ((sk[2] >> 32) & 1) != 0;
        shape.origin_null = ((ok_c[2] >> 32) & 1) != 0;
        if !shape.stride_null {
            let iv = nodes::interval(stride.cast());
            shape.stride = SiftInterval16 {
                time: iv[3] as i64,
                day: iv[2] as i64 as i32,
                month: iv[1] as i64 as i32,
            };
        }
        shape.origin = if shape.origin_null { 0 } else { ok_c[3] as i64 };
        let arg1 = list_nth(f[3] as usize as *mut sift_abi::PgNode, 1)?.cast::<c_void>();
        let col_ok = cols_api::plan_column_rs(p.cast(), arg1.cast(), false, k.cast())?;
        let kt = unsafe { (*k).typid };
        shape.source_ok =
            col_ok && (kt == TIMESTAMPOID || kt == TIMESTAMPTZOID) && ok_c[0] as u32 == kt;
    }
    let mut bin = SiftDateBin::default();
    let verdict = unsafe { sift_shape_datebin(&raw const shape, &raw mut bin) };
    // SSV_OK=0, SSV_DATEBIN_MONTHS=5, SSV_DATEBIN_STRIDE=6, SSV_DATEBIN_ORIGIN=7
    if !matches!(verdict, 0 | 5 | 6 | 7) {
        return Ok(false);
    }
    let (stride_us, origin, status) = if verdict == 6 {
        let mut cbin = CSiftDateBin::default();
        let stride = CSiftInterval16 {
            time: shape.stride.time,
            day: shape.stride.day,
            month: shape.stride.month,
        };
        sift_datebin_init(&mut cbin, &stride, shape.origin);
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
    let gsets = read::query_grouping_sets(
        nodes::planner(ap.root.cast())[0] as usize as *mut sift_abi::PgNode,
    )
    .cast::<c_void>();
    let base_ok = !v.is_null()
        && ap.spec.nkeys > 0
        && gsets.is_null()
        && cols_api::plan_column_rs(p.cast(), v, false, (&raw mut base).cast())?;
    let (k0_att, k0_der, k0_typ) = if ap.spec.nkeys > 0 {
        let k0 = unsafe { *ap.spec.key };
        (k0.attno, k0.derive, k0.typid)
    } else {
        (0, 0, 0)
    };
    let (ok, lo, hi) = affine_key_prepare(AffineKeyPrepareArgs {
        has_var: !v.is_null(),
        nkeys: ap.spec.nkeys,
        has_sets: !gsets.is_null(),
        base_ok,
        base_attno: base.attno,
        key0_attno: k0_att,
        key0_derive: k0_der,
        key0_typid: k0_typ,
        typid,
        is_int4: typid == INT4OID,
        already_affine: ap.spec.affine,
        aff_lo: ap.spec.aff_lo,
        aff_hi: ap.spec.aff_hi,
    });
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
    source: *mut sift_abi::PgNode,
    k: *mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let mut value = source;
    while tag_of(value) == TAG_RELABEL {
        let rl = nodes::relabel(value);
        let (at, atm, _) = expr_type_mod_coll(rl[0] as usize as *mut sift_abi::PgNode)?;
        if rl[1] as u32 != at || (rl[2] as i64 as i32) != atm {
            break;
        }
        value = rl[0] as usize as *mut sift_abi::PgNode;
    }
    let e = cols_api::plan_json_vars_or_test_rs(p.cast(), value as usize as u64, true, false)?
        as usize as *mut sift_abi::PgNode;
    if invoke::bool_ptr_ptr_ptr(
        sift_agg_score_col as *mut sift_abi::PgNode,
        p.cast(),
        e,
        k.cast(),
    )? != 0
    {
        return Ok(true);
    }
    let rel = plan_rel_impl(p)?;
    let no_xseed = unsafe { (*p).xseed.is_null() };
    let ok = (no_xseed
        && invoke::bool_ptr_ptr_ptr(
            sift_agg_json_group as *mut sift_abi::PgNode,
            (&raw const rel).cast_mut().cast(),
            e,
            k.cast(),
        )? != 0)
        || cols_api::read_of_rs(p.cast(), e, false, k.cast())?
        || compile_bin(p, e, k)?
        || cols_api::derived_col_rs(p.cast(), e, true, k.cast())?
        || cols_api::pg_derived_col_rs(p.cast(), e, true, k.cast())?
        || (base_type_oid(expr_type_mod_coll(e)?.0)? == NUMERICOID
            && cols_api::plan_column_rs(p.cast(), e, true, k.cast())?);
    if ok {
        let cs = if value != source { source } else { e };
        unsafe { (*k).collid = expr_type_mod_coll(cs)?.2 };
        return Ok(true);
    }
    Ok(false)
}
