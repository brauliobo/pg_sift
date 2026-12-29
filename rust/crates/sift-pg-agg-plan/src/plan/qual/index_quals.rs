#![cfg(feature = "host-pg")]
use crate::hooks::{sift_col_numeric_key_fits, xtime_pair};
use crate::hooks::{sift_store_table_operand_exact, xtime_bound};
use crate::ile::periodic_text::{sift_agg_text_clause, sift_agg_text_match};
use crate::ile::safety_pred::initplan_ok;
use crate::plan::abi::rewrite::{
    BOOLEAN_EQUAL_OP, CAggPlan, COL_STRAT_LIKE, COL_STRAT_NOT_LIKE, DATEVAL_NOBEGIN, DT_NOBEGIN,
    PVC_RECURSE_PLACEHOLDERS, RELOPT_BASEREL, REWRITE_TAG_ALT_SUBPLAN as TAG_ALT_SUBPLAN,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_PARAM as TAG_PARAM, REWRITE_TAG_SAOP as TAG_SAOP,
    REWRITE_TAG_SUBPLAN as TAG_SUBPLAN, REWRITE_TAG_VAR as TAG_VAR, SIFT_AGG_BQ_RELID,
    SIFT_AGG_JHELD_VATT, SIFT_BQ_HEAP, SIFT_BQ_SCAN, TAG_FUNC_EXPR, TAG_NULL_TEST, TAG_OPER_EXPR,
    agg_class, agg_vatt_is_json, col_def_is_present, zero_col,
};
use crate::plan::bridge::ast_helpers::base_type_oid;
use crate::plan::bridge::pg::{
    bms_equal, bms_is_empty, copy_object, expr_kids, expr_replace_kids, expr_type_mod_coll,
    lappend, list_concat, list_len, list_make1, list_make2, list_member_int, list_nth, list_to_vec,
    make_bool_const, make_const, make_opclause, make_var, tag_of,
};
use crate::plan::bridge::rewrite::u2p;
use crate::plan::bridge::shells_spill::sift_agg_unnest_length_vars;
use crate::plan::consts::{AGG_REFUSE_WHERE, INDEX_VAR};
use crate::plan::cte::cols_api;
use crate::plan::fuse::show::sift_agg_json_length_qual;
use crate::plan::host::client::read;
use crate::plan::host::fields;
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use crate::plan::pb::exports::card::{sift_agg_compile_text, sift_agg_text_qual};
use crate::plan::pb::exports::join::{
    sift_agg_marker_joins, sift_agg_marker_take, sift_agg_tests_contains_quals,
};
use crate::plan::pb::exports::sift_agg_tid_qual;
use crate::plan::qual::exports::{
    sift_agg_contains_quals, sift_agg_json_doc_att, sift_agg_json_qual, sift_agg_json_text_qual,
    sift_agg_qual_like_exact, sift_agg_qual_private_strategy, sift_agg_rel_leaves,
};
use crate::plan::qual::filter::index_qual_impl;
use crate::plan::qual::predicate_map::sift_agg_numeric_typmod_scale;
use crate::plan::rewrites::plan_compile::plan_rel_impl;
use crate::plan::s1::exports::sift_agg_pgexpr_vars;
use crate::plan::tail::key_push::{implied_qual_impl, tests_bool_qual_impl};
use crate::plan::unnest::exists::plan::sift_agg_unnest_test_ri;
use crate::plan::unnest::plan::sift_agg_quals_in_order;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::pg::{
    BOOLOID, BTLESS_STRATEGY_NUMBER, DATEOID, INT8OID, JSONBOID, NUMERICOID, TIMESTAMPOID, VARHDRSZ,
};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::SiftColDef;
fn stable_op_rs(n: *mut PgNode) -> Result<bool, SiftError> {
    let t = tag_of(n);
    if t == TAG_CONST || t == TAG_PARAM {
        return Ok(false);
    }
    Ok(throwing::has_vars(n)? == 0
        && throwing::volatile(n)? == 0
        && throwing::subplans(n)? == 0
        && throwing::returns_set(n)? == 0
        && !crate::ile::safety_pred::node_has_extern_param_impl(n)?)
}
pub fn idx_var_rs(e: *mut PgNode, col: i32) -> Result<u64, SiftError> {
    let att = if tag_of(e) == TAG_VAR {
        let va = read::var_attno(e) as i64 as i32;
        if agg_vatt_is_json(va) { va } else { col + 1 }
    } else {
        col + 1
    };
    let (et, tm, cl) = expr_type_mod_coll(e)?;
    make_var(INDEX_VAR, att as i16, base_type_oid(et)?, tm, cl, 0)
}
pub fn present_leaf_rs(p: *const CAggPlan, att: i32) -> Result<i32, SiftError> {
    unsafe {
        let ap = &*p;
        let sch = if !ap.colrel.is_null() {
            nodes::column_relation(ap.colrel.cast_mut().cast())[0] as usize as *mut PgNode
        } else {
            let rel = plan_rel_impl(p)?;
            invoke::ptr_ptr(
                sift_agg_rel_leaves as *mut PgNode,
                (&raw const rel).cast_mut().cast(),
            )?
        };
        if sch.is_null() {
            return Ok(-1);
        }
        let si = nodes::schema(sch);
        let ncols = si[0] as usize;
        if ncols == 0 || si[2] == 0 {
            return Ok(-1);
        }
        let cols = slice::from_raw_parts(u2p::<SiftColDef>(si[2]), ncols);
        for (c, d) in cols.iter().enumerate() {
            if i32::from(d.attno) == att && col_def_is_present(d) {
                return Ok(c as i32);
            }
        }
        Ok(-1)
    }
}
fn doc_pres_of(p: *const CAggPlan, nt: u64) -> Result<Option<(i32, i32)>, SiftError> {
    unsafe {
        let ap = &*p;
        if ap.is_table || ap.colrel.is_null() || ap.ops.is_null() {
            return Ok(None);
        }
        let ops0 = nodes::store_ops(ap.ops.cast());
        if ops0[2] == 0 {
            return Ok(None);
        }
        let jbits = nodes::features(ap.ops.cast())[2];
        let exact_vals = (jbits & 1) != 0;
        let doc_pres = ((jbits >> 1) & 1) != 0;
        let is_unnest = !ap.xseed.is_null() && (*ap.xseed).unnest;
        let nt0 = nodes::null_test(nt as usize as *mut PgNode);
        if !doc_pres
            || (!exact_vals && is_unnest)
            || nt0[2] != 0
            || tag_of(nt0[1] as usize as *mut PgNode) != TAG_VAR
        {
            return Ok(None);
        }
        let v0 = nodes::var(nt0[1] as usize as *mut PgNode);
        if (v0[2] >> 32) as u32 == JSONBOID {
            let rel = plan_rel_impl(p)?;
            let mut att: c_int = 0;
            if invoke::bool_ptr_ptr_ptr(
                sift_agg_json_doc_att as *mut PgNode,
                (&raw const rel).cast_mut().cast(),
                nt0[1] as usize as *mut PgNode,
                (&raw mut att).cast(),
            )? != 0
            {
                let leaf = present_leaf_rs(p, att)?;
                if leaf >= 0 {
                    return Ok(Some((att, leaf)));
                }
            }
            return Ok(None);
        }
        let va = v0[1] as i64 as i32;
        let leaf = va - SIFT_AGG_JHELD_VATT;
        let sch = nodes::column_relation(ap.colrel.cast_mut().cast())[0] as usize as *mut PgNode;
        let si = nodes::schema(sch);
        let ncols = si[0] as i32;
        if va < SIFT_AGG_JHELD_VATT || leaf >= ncols {
            return Ok(None);
        }
        let d = &*u2p::<SiftColDef>(si[2]).add(leaf as usize);
        if !col_def_is_present(d) {
            return Ok(None);
        }
        Ok(Some((i32::from(d.attno), leaf)))
    }
}
fn chosen_alts_mut(n: *mut PgNode, rows: f64) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    if tag_of(n) != TAG_ALT_SUBPLAN {
        let kids = expr_kids(n, true)?;
        let mut nkids = Vec::with_capacity(kids.len());
        for k in kids {
            nkids.push(chosen_alts_mut(k as usize as *mut PgNode, rows)?);
        }
        return expr_replace_kids(n, &nkids);
    }
    let mut best = ptr::null_mut::<PgNode>();
    let mut best_cost = f64::INFINITY;
    for sp in list_to_vec(nodes::alternative_plans(n)[0].cast())? {
        let st = f64::from_bits(nodes::subplan_inputs(sp)[3]);
        let pc = f64::from_bits(nodes::subplan_cost(sp as usize as *mut PgNode)[0]);
        let c = st + rows * pc;
        if best.is_null() || c < best_cost {
            best = (sp as usize as *mut PgNode).cast();
            best_cost = c;
        }
    }
    copy_object(best.cast())
}
fn unsafe_initplan_walk(n: *mut PgNode, root: *mut PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let t = tag_of(n);
    if t == TAG_SUBPLAN {
        return unsafe_initplan_walk(
            nodes::subplan_inputs(n as usize as u64)[1] as usize as *mut PgNode,
            root,
        );
    }
    if t == TAG_PARAM {
        let pm = nodes::parameter(n);
        if pm[0] == 1 {
            let pid = pm[1] as i64 as i32;
            let mut r = root;
            while !r.is_null() {
                for sp in list_to_vec(nodes::planner_params(r.cast())[2] as usize as *mut PgList)? {
                    if list_member_int(nodes::subplan_inputs(sp)[2], pid)? {
                        return Ok(invoke::bool_ptr_ptr(initplan_ok as *mut PgNode, r, n)? == 0);
                    }
                }
                r = read::planner_parent(r).cast();
            }
            let mut r = read::planner_parent(root);
            while !r.is_null() {
                for it in list_to_vec(nodes::planner_params(r.cast())[3] as usize as *mut PgList)? {
                    if nodes::planner_param(it as usize as *mut PgNode)[0] as i32 == pid {
                        return Ok(false);
                    }
                }
                r = read::planner_parent(r);
            }
            return Ok(true);
        }
    }
    for k in expr_kids(n, false)? {
        if unsafe_initplan_walk(k as usize as *mut PgNode, root)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn ql_ext_tail(
    op: u32,
    p_ptr: *mut CAggPlan,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    out: &mut [u64; 4],
) -> Result<(), SiftError> {
    match op {
        914 => {
            let ap = unsafe { &*p_ptr };
            if c == 0 {
                let iq_len = list_len(ap.spec.indexqual.cast()) + list_len(ap.spec.jsonqual.cast());
                let vq_len = list_len(ap.spec.vqual.cast());
                out[1] = u64::from(iq_len as u32) | (u64::from(vq_len as u32) << 32);
                out[2] = list_len(ap.batch_quals.cast()) as u32 as u64;
                out[3] = u64::from(list_len(ap.text_quals.cast()) as u32)
                    | (u64::from(ap.spec.tid_range) << 32);
                let cl = nodes::restriction(b)[0] as usize as *mut PgNode;
                let pc = (nodes::restriction(b)[1] & 1) != 0;
                let indpred = if !ap.index.is_null() {
                    nodes::index(ap.index.cast())[3] as usize as *mut PgNode
                } else {
                    ptr::null_mut::<PgNode>().cast()
                };
                if invoke::bool_ptr_ptr(
                    sift_agg_unnest_test_ri as *mut PgNode,
                    a as usize as *mut PgNode,
                    b as usize as *mut PgNode,
                )? != 0
                    || (!indpred.is_null() && catalog::implied(list_make1(cl)?, indpred)? != 0)
                {
                    out[0] = 1;
                } else if unsafe {
                    sift_agg_marker_take(
                        (a as usize as *mut PgNode).cast(),
                        (b as usize as *mut PgNode).cast(),
                    )
                }? {
                    out[0] = 2;
                } else if !pc
                    && (unsafe {
                        sift_agg_tid_qual(
                            (a as usize as *mut PgNode).cast(),
                            (b as usize as *mut PgNode).cast(),
                        )
                    }? || unsafe {
                        sift_agg_text_qual(
                            (a as usize as *mut PgNode).cast(),
                            (b as usize as *mut PgNode).cast(),
                        )
                    }?)
                {
                    out[0] = 3;
                }
            } else if c == 1 {
                let (ib, imp, vb, bb, bqs) =
                    (in_i32[0], in_i32[1], in_i32[2], in_i32[3], in_i32[4]);
                let tb = b as u32 as i32;
                let va = list_len(ap.spec.vqual.cast());
                let sc = list_len(ap.batch_quals.cast()) <= bb
                    && (list_len(ap.spec.indexqual.cast()) + list_len(ap.spec.jsonqual.cast())
                        - imp
                        > ib
                        || list_len(ap.text_quals.cast()) > tb
                        || ((b >> 32) == 0 && ap.spec.tid_range));
                let mut mn = if sc { SIFT_BQ_SCAN } else { SIFT_BQ_HEAP };
                let mut mx = mn;
                for k in vb..va {
                    let sk = if bqs >= 0 && va == vb + 1 {
                        bqs
                    } else {
                        let vq = list_nth(ap.spec.vqual.cast(), k)?.cast::<c_void>();
                        invoke::clause_stage(a as usize as *mut PgNode, vq.cast())? as i64 as i32
                    };
                    mn = if sc {
                        SIFT_BQ_SCAN
                    } else if k == vb {
                        sk
                    } else {
                        mn.min(sk)
                    };
                    mx = if k == vb && !sc { sk } else { mx.max(sk) };
                }
                out[0] = mn as u32 as u64;
                out[1] = mx as u32 as u64;
            } else {
                let rf = nodes::restriction(b);
                let pc = (rf[1] & 1) != 0;
                let rs = !pc
                    && crate::ile::safety_pred::planned_expr_may_raise_after_impl(
                        ap.root,
                        rf[0] as *mut _,
                        ptr::null_mut(),
                    )?;
                let ct = tag_of(rf[0] as usize as *mut PgNode);
                let ar = if ct == TAG_OPER_EXPR {
                    read::op_args(rf[0] as usize as *mut PgNode).cast::<c_void>()
                } else if ct == TAG_FUNC_EXPR {
                    read::func_args(rf[0] as usize as *mut PgNode).cast::<c_void>()
                } else {
                    ptr::null_mut()
                };
                let mut hd = false;
                let vq_len = list_len(ap.spec.vqual.cast());
                if vq_len > c - 2 {
                    for x in list_to_vec(ar.cast())? {
                        if tag_of(x as usize as *mut PgNode) == TAG_VAR
                            && (nodes::var(x as usize as *mut PgNode)[2] >> 32) as u32 == JSONBOID
                        {
                            hd = true;
                        }
                    }
                }
                out[0] = u64::from(rs) | ((vq_len as u64) << 32);
                out[1] = if hd { rf[0] } else { 0 };
            }
        }
        915 => {
            let ap = unsafe { &mut *p_ptr };
            if c < 0 {
                ap.why = AGG_REFUSE_WHERE;
                ap.why_at = u2p(nodes::restriction(b)[0]);
            } else {
                ap.spec.vqual_ordered = c != 0;
                ap.spec.vqual_prune_n = in_i32[0];
                let mut ok = true;
                if ap.spec.vqual_ordered {
                    if b != 0 {
                        ap.why = AGG_REFUSE_WHERE;
                        ap.why_at = u2p(b);
                        ok = false;
                    } else {
                        for q in list_to_vec(ap.spec.vqual.cast())? {
                            if invoke::plan_ok(
                                a as usize as *mut PgNode,
                                q as usize as *mut PgNode,
                                ap.root.cast(),
                            )? == 0
                            {
                                ap.why = AGG_REFUSE_WHERE;
                                ap.why_at = u2p(q);
                                ok = false;
                                break;
                            }
                        }
                    }
                }
                if ok
                    && in_i32[1] >= 0
                    && !ap.spec.vqual_ordered
                    && !ap.spec.vqual.is_null()
                    && invoke::stable_vector(a as usize as *mut PgNode, ap.spec.vqual.cast())? == 0
                {
                    ap.why = AGG_REFUSE_WHERE;
                    ok = false;
                }
                if ok {
                    let mut vars: *mut PgNode = ptr::null_mut();
                    let fits = invoke::bool_ptr_u32_int_ptr(
                        sift_agg_pgexpr_vars as *mut PgNode,
                        ap.spec.vqual.cast(),
                        u64::from(SIFT_AGG_BQ_RELID),
                        0,
                        (&raw mut vars).cast(),
                    )? != 0;
                    let _ = crate::plan::host::pg::free_deep(vars)?;
                    if !fits {
                        ap.why = AGG_REFUSE_WHERE;
                        ok = false;
                    }
                }
                if ok {
                    let _ = invoke::void_ptr(
                        sift_agg_marker_joins as *mut PgNode,
                        a as usize as *mut PgNode,
                    )?;
                    ok = unsafe { sift_agg_compile_text((a as usize as *mut PgNode).cast()) }?
                        && !(ap.spec.tid_range && !ap.text.is_null());
                }
                out[0] = u64::from(ok);
            }
        }
        916 => {
            let ap = unsafe { &mut *p_ptr };
            match c {
                0 => {
                    let hz = !ap.ops.is_null() && nodes::store_ops(ap.ops.cast())[0] != 0;
                    let pc = (nodes::restriction(b)[1] & 1) != 0;
                    *out = [
                        (ap.root) as usize as u64,
                        (ap.rel) as usize as u64,
                        u64::from(pc) | (u64::from(hz) << 1),
                        0,
                    ];
                }
                1 => out[0] = (tests_bool_qual_impl(p_ptr, b)?) as usize as u64,
                2 => {
                    let qt = tag_of(b as usize as *mut PgNode);
                    let arg = if qt == TAG_NULL_TEST {
                        read::null_arg(b as usize as *mut PgNode)
                    } else if qt == TAG_OPER_EXPR {
                        list_nth((read::op_args(b as usize as *mut PgNode)).cast(), 0)?
                            .cast::<c_void>()
                    } else if qt == TAG_SAOP {
                        list_nth(
                            nodes::comparison(b as usize as *mut PgNode)[2] as usize as *mut PgNode,
                            0,
                        )?
                        .cast::<c_void>()
                    } else {
                        ptr::null_mut()
                    };
                    if !ap.index.is_null() && !arg.is_null() && tag_of(arg.cast()) == TAG_VAR {
                        let va = read::var_attno(arg) as i64 as i32;
                        let nk = ((nodes::index(ap.index.cast())[1] >> 16) & 0xFFFF) as i32;
                        if va >= 1 && va <= nk {
                            ap.key_quals = lappend(ap.key_quals.cast(), in_u64[0])?.cast();
                        }
                    }
                    ap.spec.indexqual =
                        (list_concat(ap.spec.indexqual.cast(), in_u64[1] as usize as *mut PgNode)?)
                            .cast();
                }
                3 | 4 => {
                    let is_u = !ap.xseed.is_null() && unsafe { (*ap.xseed).unnest };
                    let hd = ap.is_table
                        && is_u
                        && throwing::subplans(b as usize as *mut PgNode)? == 0
                        && !crate::ile::safety_pred::has_any_param_impl(b as *mut _)?;
                    let tjson =
                        !ap.ops.is_null() && ((nodes::features(ap.ops.cast())[0] >> 2) & 1) != 0;
                    let skip = c == 4
                        || hd
                        || (ap.is_table && !tjson)
                        || crate::plan::cte::cols::plan_unnest_keys_rs(a as usize as *mut PgNode)?;
                    if !skip {
                        let rel = plan_rel_impl(p_ptr)?;
                        out[0] = (invoke::ptr_ptr_ptr(
                            sift_agg_json_qual as *mut PgNode,
                            (&raw const rel).cast_mut().cast(),
                            b as usize as *mut PgNode,
                        )?) as usize as u64;
                    }
                    out[1] = u64::from(hd);
                }
                5 => ap.spec.jsonqual = lappend(ap.spec.jsonqual.cast(), b)?.cast(),
                6 => {
                    out[0] = u64::from(unsafe {
                        sift_agg_text_clause(ap.rel.cast(), (b as usize as *mut PgNode).cast())
                    }?)
                }
                7 => ap.batch_quals = lappend(ap.batch_quals.cast(), b)?.cast(),
                8 => ap.heap_rows = true,
                9 => {
                    let mut rest = 0u64;
                    out[0] = (unsafe {
                        sift_agg_tests_contains_quals(
                            (a as usize as *mut PgNode).cast(),
                            (b as usize as *mut PgNode).cast(),
                            (&raw mut rest).cast(),
                        )
                    }?
                    .cast::<PgNode>()) as usize as u64;
                    out[1] = rest;
                }
                10 => {
                    let rel = plan_rel_impl(p_ptr)?;
                    let ts = invoke::ptr_ptr_ptr(
                        sift_agg_contains_quals as *mut PgNode,
                        (&raw const rel).cast_mut().cast(),
                        b as usize as *mut PgNode,
                    )?;
                    out[0] = (ts) as usize as u64;
                    if ts.is_null() {
                        out[1] = cols_api::plan_json_vars_or_test_rs(
                            a as usize as *mut PgNode,
                            b,
                            true,
                            true,
                        )?;
                    }
                }
                11 => {
                    ap.spec.indexqual =
                        (list_concat(ap.spec.indexqual.cast(), b as usize as *mut PgNode)?).cast()
                }
                12 => ap.spec.indexqual = lappend(ap.spec.indexqual.cast(), b)?.cast(),
                _ => {}
            }
        }
        917 => {
            let ap = unsafe { &mut *p_ptr };
            if ap.batch_ok {
                let rows = f64::from_bits(nodes::relation_cost(ap.rel.cast())[1]).max(1.0);
                let jt =
                    cols_api::plan_json_vars_or_test_rs(a as usize as *mut PgNode, b, true, true)?;
                let dn = cols_api::doc_nulls_as_presence_rs(a as usize as *mut PgNode, jt)? as usize
                    as *mut PgNode;
                let ul = invoke::ptr_ptr_ptr(
                    sift_agg_unnest_length_vars as *mut PgNode,
                    a as usize as *mut PgNode,
                    dn,
                )?;
                let cl = chosen_alts_mut(ul, rows)? as usize as *mut PgNode;
                let relid = nodes::relation(ap.rel.cast())[0] & 0xFFFF;
                let _ = throwing::change_vars(cl, relid)?;
                let mut jb = false;
                if !ap.xseed.is_null() && unsafe { (*ap.xseed).unnest } {
                    let vs = throwing::var_clause(cl, PVC_RECURSE_PLACEHOLDERS as u64)?;
                    for v in list_to_vec(vs.cast())? {
                        jb |= (nodes::var(v as usize as *mut PgNode)[2] >> 32) as u32 == JSONBOID;
                    }
                }
                if !jb {
                    let st2 = invoke::plan_stage(a as usize as *mut PgNode, cl, ap.root.cast())?
                        as i64 as i32;
                    if st2 >= 0 {
                        let mut imp = 0i32;
                        ap.spec.vqual =
                            (lappend(ap.spec.vqual.cast(), (cl) as usize as u64)?).cast();
                        let hz = !ap.ops.is_null() && nodes::store_ops(ap.ops.cast())[0] != 0;
                        if c != 0 && hz {
                            let rel = plan_rel_impl(p_ptr)?;
                            let im = implied_qual_impl(ap.root.cast(), b)?;
                            let iq = if im != 0 {
                                index_qual_impl(p_ptr, im)?
                            } else {
                                ptr::null_mut::<PgNode>().cast()
                            };
                            let uk = crate::plan::cte::cols::plan_unnest_keys_rs(
                                a as usize as *mut PgNode,
                            )?;
                            let ln = if uk {
                                ptr::null_mut::<PgNode>()
                            } else {
                                (invoke::ptr_ptr_ptr(
                                    sift_agg_json_length_qual as *mut PgNode,
                                    (&raw const rel).cast_mut().cast(),
                                    b as usize as *mut PgNode,
                                )?)
                                .cast()
                            };
                            if !iq.is_null() {
                                ap.spec.indexqual =
                                    (lappend(ap.spec.indexqual.cast(), (iq) as usize as u64)?)
                                        .cast();
                                imp += 1;
                            }
                            if !ln.is_null() {
                                ap.spec.jsonqual =
                                    (lappend(ap.spec.jsonqual.cast(), (ln) as usize as u64)?)
                                        .cast();
                                imp += 1;
                            }
                        }
                        *out = [1, st2 as u32 as u64, imp as u32 as u64, 0];
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}
pub fn ql_ext_dispatch(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    _io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let p_ptr = u2p::<CAggPlan>(a);
    match op {
        900 => {
            if c == 1 {
                out[0] = u64::from(cols_api::plan_opfamily_rs(
                    a as usize as *mut PgNode,
                    b as i32,
                ));
            } else {
                let ap = unsafe { &*p_ptr };
                let amsearch =
                    ap.index.is_null() || ((nodes::index(ap.index.cast())[1] >> 36) & 1) != 0;
                let is_u = !ap.xseed.is_null() && unsafe { (*ap.xseed).unnest };
                let exact_v = !ap.ops.is_null() && (nodes::features(ap.ops.cast())[2] & 1) != 0;
                out[0] = u64::from(ap.is_table)
                    | (u64::from(ap.in_filter) << 1)
                    | (u64::from(amsearch) << 2)
                    | (u64::from(is_u) << 3)
                    | (u64::from(exact_v) << 4);
                out[1] = nodes::relation(ap.rel.cast())[0] & 0xFFFF;
                out[2] = ap.sch.natts as u64;
            }
        }
        901 => match c {
            0 => {
                let t = tag_of(b as usize as *mut PgNode);
                out[0] = u64::from(
                    t == TAG_CONST || t == TAG_PARAM || stable_op_rs(b as usize as *mut PgNode)?,
                );
            }
            2 => {
                out[0] = u64::from(
                    tag_of(b as usize as *mut PgNode) == TAG_PARAM
                        && nodes::parameter(b as usize as *mut PgNode)[0] == 0,
                )
            }
            3 => out[0] = u64::from(tag_of(b as usize as *mut PgNode) == TAG_PARAM),
            _ => {
                let inf = unsafe { (*p_ptr).in_filter };
                let sb = stable_op_rs(b as usize as *mut PgNode)?;
                let t = tag_of(b as usize as *mut PgNode);
                let ok = if t == TAG_PARAM {
                    let pk = nodes::parameter(b as usize as *mut PgNode)[0];
                    pk == 0 || (!inf && pk == 1)
                } else if sb {
                    !inf
                } else {
                    t == TAG_CONST
                        && ((nodes::constant(b as usize as *mut PgNode)[2] >> 32) & 1) == 0
                };
                out[0] = u64::from(ok);
                out[1] = u64::from(sb);
            }
        },
        902 => {
            let mut col = zero_col();
            let inf = unsafe { (*p_ptr).in_filter };
            let ok = (cols_api::plan_column_rs(
                a as usize as *mut PgNode,
                b as usize as *mut PgNode,
                c != 0,
                (&raw mut col).cast(),
            )? && (col.jmember == 0 || inf))
                || (inf
                    && expr_type_mod_coll(b as usize as *mut PgNode)?.0 == BOOLOID
                    && cols_api::plan_expr_column_rs(
                        a as usize as *mut PgNode,
                        b,
                        (&raw mut col).cast(),
                    )?);
            out[0] = u64::from(ok);
            out[1] = u64::from(col.attno as u32) | (u64::from(col.typid) << 32);
            out[2] = u64::from(col.scale as u32) | (u64::from(col.jleaf as u32) << 32);
        }
        903 => {
            if in_u64.len() == 1 {
                out[0] = invoke::bool_u32_int_ptr_bool(
                    sift_store_table_operand_exact as *mut PgNode,
                    b,
                    c as i64 as u64,
                    a as usize as *mut PgNode,
                    in_u64[0],
                )?;
            } else {
                let (opno, fam, ct, sc, cn, on) = (
                    in_u64[0] as u32,
                    in_u64[1] as u32,
                    in_u64[2] as u32,
                    in_u64[3] as i32,
                    in_u64[4] as usize as *mut PgNode,
                    in_u64[5] as usize as *mut PgNode,
                );
                let tm = expr_type_mod_coll(cn)?.1;
                let ps = if fam != 0 {
                    catalog::operator_strategy(u64::from(opno), u64::from(fam), 0)?.0 as i32
                } else {
                    0
                };
                let pr = if fam != 0 {
                    invoke::int_u32_u32(
                        sift_agg_qual_private_strategy as *mut PgNode,
                        u64::from(opno),
                        u64::from(fam),
                    )? as i64 as i32
                } else {
                    0
                };
                let eff = if ps != 0 { ps } else { pr };
                let on_const_nn =
                    tag_of(on) == TAG_CONST && ((nodes::constant(on)[2] >> 32) & 1) == 0;
                let lk = (eff == COL_STRAT_LIKE || eff == COL_STRAT_NOT_LIKE)
                    && agg_class(ct) == SAGG_C_TEXT
                    && on_const_nn
                    && invoke::bool_ptr(sift_agg_qual_like_exact as *mut PgNode, on)? != 0;
                let nf =
                    ct == NUMERICOID && tm >= VARHDRSZ && sift_agg_numeric_typmod_scale(tm) == sc;
                let nk = ct == NUMERICOID
                    && on_const_nn
                    && sift_col_numeric_key_fits(sc, read::const_value(on) as usize);
                let icoll = if tag_of(b as usize as *mut PgNode) == TAG_OPER_EXPR {
                    nodes::operator(b as usize as *mut PgNode)[2] >> 32
                } else {
                    0
                };
                out[0] = u64::from(ps as u32) | (u64::from(pr as u32) << 32);
                out[1] = icoll | (u64::from(lk) << 32);
                out[2] = u64::from(nf) | (u64::from(nk) << 1);
            }
        }
        904 => {
            let q = copy_object(a as usize as *mut PgNode)?;
            let (ct, fam) = (in_u64[3] as u32, in_u64[4] as u32);
            let mut args = if in_u64[5] != 0 {
                list_make2(b, in_u64[0])?.cast::<PgList>()
            } else {
                read::op_args(q as usize as *mut PgNode)
            };
            let iv = idx_var_rs(b as usize as *mut PgNode, in_u64[2] as i32 - 1)? as usize
                as *mut PgNode;
            crate::plan::host::client::list_replace(args, 0, iv);
            set::operator_args(q, args.cast(), in_u64[1]);
            set::operator_function(q, catalog::operator_info(in_u64[1])?[0]);
            let a1 = list_nth((args).cast(), 1)?.cast::<c_void>();
            if tag_of(a1.cast()) == TAG_CONST && ((nodes::constant(a1.cast())[2] >> 32) & 1) == 0 {
                let kc = nodes::constant(a1.cast());
                let rt = base_type_oid(kc[0] as u32)?;
                if (ct == DATEOID && rt == TIMESTAMPOID) || (ct == TIMESTAMPOID && rt == DATEOID) {
                    let mut st2: c_int = c;
                    let mut v = 0i64;
                    let rc = invoke::int_u32_u32_datum_ptr_ptr(
                        xtime_bound as *mut PgNode,
                        u64::from(ct),
                        u64::from(rt),
                        kc[3],
                        (&raw mut st2).cast(),
                        (&raw mut v).cast(),
                    )? as i64 as i32;
                    if rc == 3 {
                        st2 = BTLESS_STRATEGY_NUMBER;
                        v = if ct == DATEOID {
                            DATEVAL_NOBEGIN
                        } else {
                            DT_NOBEGIN
                        };
                    }
                    if rc == 1 || rc == 3 {
                        let op2 = catalog::family_member(
                            u64::from(fam),
                            u64::from(ct),
                            u64::from(ct),
                            st2 as i64 as u64,
                        )? as u32;
                        if op2 != 0 {
                            set::operator_args(q, args.cast(), u64::from(op2));
                            set::operator_function(q, catalog::operator_info(u64::from(op2))?[0]);
                            let nc = if ct == DATEOID {
                                make_const(DATEOID, -1, 0, 4, v as i32 as i64 as u64, false, true)?
                            } else {
                                make_const(TIMESTAMPOID, -1, 0, 8, v as u64, false, true)?
                            };
                            crate::plan::host::client::list_replace(args, 1, nc as *mut _);
                        }
                    }
                }
            }
            let _ = &mut args;
            out[0] = q;
        }
        905 => match c {
            -1 => out[0] = u64::from(tag_of(a as usize as *mut PgNode) == TAG_SAOP),
            -2 => out[0] = u64::from(xtime_pair(a as u32, b as u32)),
            0 => {
                let s = nodes::comparison(a as usize as *mut PgNode);
                out = [s[3], s[0], s[1], s[2]];
            }
            _ => {
                let q = copy_object(a as usize as *mut PgNode)?;
                let args = nodes::comparison(q as usize as *mut PgNode)[2] as usize as *mut PgList;
                let iv = idx_var_rs(b as usize as *mut PgNode, c - 1)? as usize as *mut PgNode;
                crate::plan::host::client::list_replace(args, 0, iv);
                out[0] = q;
            }
        },
        906 => out[0] = u64::from(doc_pres_of(p_ptr, b)?.is_some()),
        907 => {
            if c == -1 {
                if let Some((att, leaf)) = doc_pres_of(p_ptr, b)? {
                    let q = copy_object(b as usize as *mut PgNode)?;
                    let ap = unsafe { &*p_ptr };
                    let relid = (nodes::relation(ap.rel.cast())[0] & 0xFFFF) as u32;
                    let pr = make_var(
                        relid,
                        (SIFT_AGG_JHELD_VATT + leaf) as i16,
                        INT8OID,
                        -1,
                        0,
                        0,
                    )? as usize as *mut PgNode;
                    let mut col = zero_col();
                    if !ap.in_filter
                        || cols_api::plan_column_rs(
                            a as usize as *mut PgNode,
                            pr,
                            false,
                            (&raw mut col).cast(),
                        )?
                    {
                        let arg = if ap.in_filter {
                            idx_var_rs(pr, att - 1)?
                        } else {
                            make_var(INDEX_VAR, att as i16, JSONBOID, -1, 0, 0)?
                        };
                        set::null_arg(q as usize as *mut PgNode, arg);
                        out[0] = q;
                    }
                }
            } else {
                let q = copy_object(a as usize as *mut PgNode)?;
                set::null_arg(
                    q as usize as *mut PgNode,
                    idx_var_rs(b as usize as *mut PgNode, c - 1)?,
                );
                out[0] = q;
            }
        }
        908 => {
            let ap = unsafe { &*p_ptr };
            let is_u = !ap.xseed.is_null() && unsafe { (*ap.xseed).unnest };
            if is_u && !ap.is_table {
                let rel = plan_rel_impl(p_ptr)?;
                out[0] = (invoke::ptr_ptr_ptr(
                    sift_agg_json_text_qual as *mut PgNode,
                    (&raw const rel).cast_mut().cast(),
                    b as usize as *mut PgNode,
                )?) as usize as u64;
            }
        }
        909 => {
            out[0] = make_opclause(
                BOOLEAN_EQUAL_OP,
                BOOLOID,
                a,
                make_bool_const(b != 0, false)?,
                0,
            )?;
        }
        911 => {
            if c == 2 {
                out[0] = u64::from(crate::ile::safety_pred::planned_expr_may_raise_after_impl(
                    a as *mut _,
                    b as *mut _,
                    ptr::null_mut(),
                )?);
            } else {
                let ri = nodes::restriction(a);
                out[0] = if c == 0 { ri[0] } else { ri[1] & 1 };
                out[1] = ri[1] >> 8;
                out[2] = if c == 0 {
                    crate::plan::host::client::fd_get(
                        b as usize as *mut PgNode,
                        fields::FD_RELOPTINFO_BASERESTRICTINFO,
                    )
                } else {
                    ri[0]
                };
            }
        }
        912 => {
            let root = unsafe { (*p_ptr).root.cast::<c_void>() };
            out[0] = u64::from(unsafe_initplan_walk(
                nodes::restriction(b)[0] as usize as *mut PgNode,
                root.cast(),
            )?);
        }
        913 => {
            let ap = unsafe { &mut *p_ptr };
            let root = ap.root.cast::<c_void>();
            let rel = ap.rel;
            let r0 = nodes::relation(rel.cast());
            let relid = r0[0] & 0xFFFF;
            let reloptkind = (r0[0] >> 16) & 0xFF;
            let mut gt = !ap.xseed.is_null() && (nodes::planner_global(root.cast())[1] & 1) != 0;
            let (mut cl, mut fq) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
            for ri in list_to_vec(r0[3] as usize as *mut PgList)? {
                let rf = nodes::restriction(ri);
                let pc = (rf[1] & 1) != 0;
                gt |= pc;
                cl = lappend(cl.cast(), rf[0])?.cast();
                if !pc
                    && bms_is_empty(rf[2])
                    && bms_equal(rf[3], r0[1])?
                    && invoke::bool_ptr_ptr(
                        sift_agg_unnest_test_ri as *mut PgNode,
                        a as usize as *mut PgNode,
                        ri as usize as *mut PgNode,
                    )? == 0
                {
                    fq = (lappend(fq.cast(), copy_object(rf[0] as usize as *mut PgNode)?)?).cast();
                }
            }
            let _ = throwing::change_vars(fq.cast(), relid)?;
            ap.spec.fact_quals = fq.cast();
            ap.spec.marker = ptr::null_mut();
            ap.spec.vqual_ordered = false;
            ap.spec.vqual_prune_n = 0;
            ap.batch_quals = ptr::null_mut();
            if gt
                && crate::ile::safety_pred::planned_expr_may_raise_after_impl(
                    root.cast(),
                    cl.cast(),
                    ptr::null_mut(),
                )?
            {
                ap.why = AGG_REFUSE_WHERE;
            } else {
                let ord = invoke::ptr_ptr_ptr(
                    sift_agg_quals_in_order as *mut PgNode,
                    root.cast(),
                    r0[3] as usize as *mut PgNode,
                )?;
                let (mut tx, mut rs) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
                for ri in list_to_vec(ord.cast())? {
                    let mut br = 0u64;
                    let pc = (nodes::restriction(ri)[1] & 1) != 0;
                    if !pc
                        && reloptkind == u64::from(RELOPT_BASEREL)
                        && !invoke::ptr_ptr_ptr_ptr(
                            sift_agg_text_match as *mut PgNode,
                            rel.cast(),
                            ri as usize as *mut PgNode,
                            (&raw mut br).cast(),
                        )?
                        .is_null()
                    {
                        tx = lappend(tx.cast(), ri)?.cast();
                    } else {
                        rs = lappend(rs.cast(), ri)?.cast();
                    }
                }
                out[0] = 1;
                out[1] = (list_concat(tx.cast(), rs.cast())?) as usize as u64;
            }
        }
        914..=917 => ql_ext_tail(op, p_ptr, a, b, c, in_u64, in_i32, &mut out)?,
        _ => {}
    }
    Ok(out)
}
