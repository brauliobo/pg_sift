//! Rust implementation of `qual` (`ql_ext_cb`, `fast_plain_btree_quals`,
//! `sift_agg_doc_present_var`, `sift_agg_index_complete`, `sift_agg_index_qual`,
//! `sift_agg_conjuncts`, `sift_agg_guarded_qual`, `sift_agg_compile_quals`),
//! replacing `src/host_pg/agg_plan_pl_qual.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::invoke;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::pg::{
    BOOLOID, BTLESS_STRATEGY_NUMBER, DATEOID, INT8OID, JSONBOID, NUMERICOID, TIMESTAMPOID, VARHDRSZ,
};
use sift_host::SiftError;

use crate::hooks::sift_col_numeric_key_fits;
use crate::hooks::xtime_pair;
use crate::plan::qual::predicate_map::sift_agg_numeric_typmod_scale;
use sift_pg_base::abi::sift_types::SiftColDef;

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
use crate::plan::bridge::pg::bms_equal;
use crate::plan::bridge::pg::bms_is_empty;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::expr_kids;
use crate::plan::bridge::pg::expr_replace_kids;
use crate::plan::bridge::pg::expr_type_mod_coll;
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::list_concat;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_make1;
use crate::plan::bridge::pg::list_make2;
use crate::plan::bridge::pg::list_member_int;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::make_bool_const;
use crate::plan::bridge::pg::make_const;
use crate::plan::bridge::pg::make_opclause;
use crate::plan::bridge::pg::make_var;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::bridge::shells_spill::sift_agg_unnest_length_vars;
use crate::plan::consts::{AGG_REFUSE_WHERE, INDEX_VAR};
use crate::plan::fuse::show::sift_agg_json_length_qual;
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::pb::exports::card::sift_agg_compile_text;
use crate::plan::pb::exports::card::sift_agg_text_qual;
use crate::plan::pb::exports::join::sift_agg_marker_joins;
use crate::plan::pb::exports::join::sift_agg_marker_take;
use crate::plan::pb::exports::join::sift_agg_tests_contains_quals;
use crate::plan::pb::exports::sift_agg_tid_qual;
use crate::plan::qual::exports::{
    sift_agg_contains_quals, sift_agg_json_doc_att, sift_agg_json_qual, sift_agg_json_text_qual,
    sift_agg_qual_like_exact, sift_agg_qual_private_strategy, sift_agg_rel_leaves,
};
use crate::plan::qual::filter::index_qual_impl;
use crate::plan::rewrites::plan_compile::plan_rel_impl;
use crate::plan::s1::exports::sift_agg_pgexpr_vars;
use crate::plan::tail::key_push::{implied_qual_impl, tests_bool_qual_impl};
use crate::plan::unnest::exists::plan::sift_agg_unnest_test_ri;
use crate::plan::unnest::plan::sift_agg_quals_in_order;

fn stable_op_rs(n: u64) -> Result<bool, SiftError> {
    let t = tag_of(n);
    if t == TAG_CONST || t == TAG_PARAM {
        return Ok(false);
    }
    Ok(pg_try(55, &[n, 9, 0])?[0] == 0
        && pg_try(55, &[n, 0, 0])?[0] == 0
        && pg_try(55, &[n, 8, 0])?[0] == 0
        && pg_try(55, &[n, 6, 0])?[0] == 0
        && !crate::ile::safety_pred::node_has_extern_param_impl(n as *mut _)?)
}

pub fn idx_var_rs(e: u64, col: i32) -> Result<u64, SiftError> {
    let att = if tag_of(e) == TAG_VAR {
        let va = node_get(11, e, 0)[1] as i64 as i32;
        if agg_vatt_is_json(va) { va } else { col + 1 }
    } else {
        col + 1
    };
    let (et, tm, cl) = expr_type_mod_coll(e)?;
    make_var(INDEX_VAR, att as i16, base_type_oid(et)?, tm, cl, 0)
}

pub fn present_leaf_rs(p: *const CAggPlan, att: i32) -> Result<i32, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let ap = &*p;
        let sch = if !ap.colrel.is_null() {
            node_get(54, p2u(ap.colrel), 3)[0]
        } else {
            let rel = plan_rel_impl(p)?;
            invoke::call!(sift_agg_rel_leaves, ptr_ptr, p2u(&raw const rel))?
        };
        if sch == 0 {
            return Ok(-1);
        }
        let si = node_get(54, sch, 2);
        let ncols = si[0] as usize;
        if ncols == 0 || si[2] == 0 {
            return Ok(-1);
        }
        let cols = core::slice::from_raw_parts(u2p::<SiftColDef>(si[2]), ncols);
        for (c, d) in cols.iter().enumerate() {
            if i32::from(d.attno) == att && col_def_is_present(d) {
                return Ok(c as i32);
            }
        }
        Ok(-1)
    }
}

fn doc_pres_of(p: *const CAggPlan, nt: u64) -> Result<Option<(i32, i32)>, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let ap = &*p;
        if ap.is_table || ap.colrel.is_null() || ap.ops.is_null() {
            return Ok(None);
        }
        let ops0 = node_get(54, p2u(ap.ops), 0);
        if ops0[2] == 0 {
            return Ok(None);
        }
        let jbits = node_get(54, p2u(ap.ops), 1)[2];
        let exact_vals = (jbits & 1) != 0;
        let doc_pres = ((jbits >> 1) & 1) != 0;
        let is_unnest = !ap.xseed.is_null() && (*ap.xseed).unnest;
        let nt0 = node_get(18, nt, 0);
        if !doc_pres || (!exact_vals && is_unnest) || nt0[2] != 0 || tag_of(nt0[1]) != TAG_VAR {
            return Ok(None);
        }
        let v0 = node_get(11, nt0[1], 0);
        if (v0[2] >> 32) as u32 == JSONBOID {
            let rel = plan_rel_impl(p)?;
            let mut att: c_int = 0;
            if invoke::call!(
                sift_agg_json_doc_att,
                bool_ptr_ptr_ptr,
                p2u(&raw const rel),
                nt0[1],
                p2u(&raw mut att)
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
        let sch = node_get(54, p2u(ap.colrel), 3)[0];
        let si = node_get(54, sch, 2);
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

fn chosen_alts_mut(n: u64, rows: f64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    if tag_of(n) != TAG_ALT_SUBPLAN {
        let kids = expr_kids(n, true)?;
        let mut nkids = Vec::with_capacity(kids.len());
        for k in kids {
            nkids.push(chosen_alts_mut(k, rows)?);
        }
        return expr_replace_kids(n, &nkids);
    }
    let mut best = 0u64;
    let mut best_cost = f64::INFINITY;
    for sp in list_to_vec(node_get(45, n, 4)[0])? {
        let st = f64::from_bits(node_get(42, sp, 1)[3]);
        let pc = f64::from_bits(node_get(42, sp, 2)[0]);
        let c = st + rows * pc;
        if best == 0 || c < best_cost {
            best = sp;
            best_cost = c;
        }
    }
    copy_object(best)
}

fn unsafe_initplan_walk(n: u64, root: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag_of(n);
    if t == TAG_SUBPLAN {
        return unsafe_initplan_walk(node_get(42, n, 1)[1], root);
    }
    if t == TAG_PARAM {
        let pm = node_get(31, n, 0);
        if pm[0] == 1 {
            let pid = pm[1] as i64 as i32;
            let mut r = root;
            while r != 0 {
                for sp in list_to_vec(node_get(47, r, 3)[2])? {
                    if list_member_int(node_get(42, sp, 1)[2], pid)? {
                        return Ok(invoke::call!(initplan_ok, bool_ptr_ptr, r, n)? == 0);
                    }
                }
                r = node_get(47, r, 0)[1];
            }
            let mut r = node_get(47, root, 0)[1];
            while r != 0 {
                for it in list_to_vec(node_get(47, r, 3)[3])? {
                    if node_get(45, it, 5)[0] as i32 == pid {
                        return Ok(false);
                    }
                }
                r = node_get(47, r, 0)[1];
            }
            return Ok(true);
        }
    }
    for k in expr_kids(n, false)? {
        if unsafe_initplan_walk(k, root)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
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
                out[0] = u64::from(crate::plan::cte::cols_api::plan_opfamily_rs(a, b as i32));
            } else {
                // SAFETY: `p_ptr` is a valid `CAggPlan`.
                let ap = unsafe { &*p_ptr };
                let amsearch =
                    ap.index.is_null() || ((node_get(50, p2u(ap.index), 0)[1] >> 36) & 1) != 0;
                let is_u = !ap.xseed.is_null() && unsafe { (*ap.xseed).unnest };
                let exact_v = !ap.ops.is_null() && (node_get(54, p2u(ap.ops), 1)[2] & 1) != 0;
                out[0] = u64::from(ap.is_table)
                    | (u64::from(ap.in_filter) << 1)
                    | (u64::from(amsearch) << 2)
                    | (u64::from(is_u) << 3)
                    | (u64::from(exact_v) << 4);
                out[1] = node_get(48, p2u(ap.rel), 0)[0] & 0xFFFF;
                out[2] = ap.sch.natts as u64;
            }
        }
        901 => match c {
            0 => {
                let t = tag_of(b);
                out[0] = u64::from(t == TAG_CONST || t == TAG_PARAM || stable_op_rs(b)?);
            }
            2 => out[0] = u64::from(tag_of(b) == TAG_PARAM && node_get(31, b, 0)[0] == 0),
            3 => out[0] = u64::from(tag_of(b) == TAG_PARAM),
            _ => {
                // SAFETY: `p_ptr` is valid.
                let inf = unsafe { (*p_ptr).in_filter };
                let sb = stable_op_rs(b)?;
                let t = tag_of(b);
                let ok = if t == TAG_PARAM {
                    let pk = node_get(31, b, 0)[0];
                    pk == 0 || (!inf && pk == 1)
                } else if sb {
                    !inf
                } else {
                    t == TAG_CONST && ((node_get(13, b, 0)[2] >> 32) & 1) == 0
                };
                out[0] = u64::from(ok);
                out[1] = u64::from(sb);
            }
        },
        902 => {
            let mut col = zero_col();
            // SAFETY: `p_ptr` is valid.
            let inf = unsafe { (*p_ptr).in_filter };
            let ok = (crate::plan::cte::cols_api::plan_column_rs(a, b, c != 0, p2u(&raw mut col))?
                && (col.jmember == 0 || inf))
                || (inf
                    && expr_type_mod_coll(b)?.0 == BOOLOID
                    && crate::plan::cte::cols_api::plan_expr_column_rs(a, b, p2u(&raw mut col))?);
            out[0] = u64::from(ok);
            out[1] = u64::from(col.attno as u32) | (u64::from(col.typid) << 32);
            out[2] = u64::from(col.scale as u32) | (u64::from(col.jleaf as u32) << 32);
        }
        903 => {
            if in_u64.len() == 1 {
                out[0] = invoke::call!(
                    sift_store_table_operand_exact,
                    bool_u32_int_ptr_bool,
                    b,
                    c as i64 as u64,
                    a,
                    in_u64[0]
                )?;
            } else {
                let (opno, fam, ct, sc, cn, on) = (
                    in_u64[0] as u32,
                    in_u64[1] as u32,
                    in_u64[2] as u32,
                    in_u64[3] as i32,
                    in_u64[4],
                    in_u64[5],
                );
                let tm = expr_type_mod_coll(cn)?.1;
                let ps = if fam != 0 {
                    pg_try(72, &[u64::from(opno), u64::from(fam), 0])?[0] as i32
                } else {
                    0
                };
                let pr = if fam != 0 {
                    invoke::call!(
                        sift_agg_qual_private_strategy,
                        int_u32_u32,
                        u64::from(opno),
                        u64::from(fam)
                    )? as i64 as i32
                } else {
                    0
                };
                let eff = if ps != 0 { ps } else { pr };
                let on_const_nn =
                    tag_of(on) == TAG_CONST && ((node_get(13, on, 0)[2] >> 32) & 1) == 0;
                let lk = (eff == COL_STRAT_LIKE || eff == COL_STRAT_NOT_LIKE)
                    && agg_class(ct) == SAGG_C_TEXT
                    && on_const_nn
                    && invoke::call!(sift_agg_qual_like_exact, bool_ptr, on)? != 0;
                let nf =
                    ct == NUMERICOID && tm >= VARHDRSZ && sift_agg_numeric_typmod_scale(tm) == sc;
                let nk = ct == NUMERICOID
                    && on_const_nn
                    && sift_col_numeric_key_fits(sc, node_get(13, on, 0)[3] as usize);
                let icoll = if tag_of(b) == TAG_OPER_EXPR {
                    node_get(14, b, 0)[2] >> 32
                } else {
                    0
                };
                out[0] = u64::from(ps as u32) | (u64::from(pr as u32) << 32);
                out[1] = icoll | (u64::from(lk) << 32);
                out[2] = u64::from(nf) | (u64::from(nk) << 1);
            }
        }
        904 => {
            let q = copy_object(a)?;
            let (ct, fam) = (in_u64[3] as u32, in_u64[4] as u32);
            let mut args = if in_u64[5] != 0 {
                list_make2(b, in_u64[0])?
            } else {
                node_get(14, q, 0)[3]
            };
            let iv = idx_var_rs(b, in_u64[2] as i32 - 1)?;
            crate::plan::host::client::list_replace(args as *mut _, 0, iv as *mut _);
            node_set(22, q, 5, args, in_u64[1]);
            node_set(22, q, 6, pg_try(70, &[in_u64[1]])?[0], 0);
            let a1 = list_nth(args, 1)?;
            if tag_of(a1) == TAG_CONST && ((node_get(13, a1, 0)[2] >> 32) & 1) == 0 {
                let kc = node_get(13, a1, 0);
                let rt = base_type_oid(kc[0] as u32)?;
                if (ct == DATEOID && rt == TIMESTAMPOID) || (ct == TIMESTAMPOID && rt == DATEOID) {
                    let mut st2: c_int = c;
                    let mut v = 0i64;
                    let rc = invoke::call!(
                        xtime_bound,
                        int_u32_u32_datum_ptr_ptr,
                        u64::from(ct),
                        u64::from(rt),
                        kc[3],
                        p2u(&raw mut st2),
                        p2u(&raw mut v)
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
                        let op2 = pg_try(
                            73,
                            &[
                                u64::from(fam),
                                u64::from(ct),
                                u64::from(ct),
                                st2 as i64 as u64,
                                0,
                            ],
                        )?[0] as u32;
                        if op2 != 0 {
                            node_set(22, q, 5, args, u64::from(op2));
                            node_set(22, q, 6, pg_try(70, &[u64::from(op2)])?[0], 0);
                            let nc = if ct == DATEOID {
                                make_const(DATEOID, -1, 0, 4, v as i32 as i64 as u64, false, true)?
                            } else {
                                make_const(TIMESTAMPOID, -1, 0, 8, v as u64, false, true)?
                            };
                            crate::plan::host::client::list_replace(
                                args as *mut _,
                                1,
                                nc as *mut _,
                            );
                        }
                    }
                }
            }
            let _ = &mut args;
            out[0] = q;
        }
        905 => match c {
            -1 => out[0] = u64::from(tag_of(a) == TAG_SAOP),
            -2 => out[0] = u64::from(xtime_pair(a as u32, b as u32)),
            0 => {
                let s = node_get(36, a, 0);
                out = [s[3], s[0], s[1], s[2]];
            }
            _ => {
                let q = copy_object(a)?;
                let args = node_get(36, q, 0)[2];
                let iv = idx_var_rs(b, c - 1)?;
                crate::plan::host::client::list_replace(args as *mut _, 0, iv as *mut _);
                out[0] = q;
            }
        },
        906 => out[0] = u64::from(doc_pres_of(p_ptr, b)?.is_some()),
        907 => {
            if c == -1 {
                if let Some((att, leaf)) = doc_pres_of(p_ptr, b)? {
                    let q = copy_object(b)?;
                    // SAFETY: `p_ptr` is valid.
                    let ap = unsafe { &*p_ptr };
                    let relid = (node_get(48, p2u(ap.rel), 0)[0] & 0xFFFF) as u32;
                    let pr = make_var(
                        relid,
                        (SIFT_AGG_JHELD_VATT + leaf) as i16,
                        INT8OID,
                        -1,
                        0,
                        0,
                    )?;
                    let mut col = zero_col();
                    if !ap.in_filter
                        || crate::plan::cte::cols_api::plan_column_rs(
                            a,
                            pr,
                            false,
                            p2u(&raw mut col),
                        )?
                    {
                        let arg = if ap.in_filter {
                            idx_var_rs(pr, att - 1)?
                        } else {
                            make_var(INDEX_VAR, att as i16, JSONBOID, -1, 0, 0)?
                        };
                        node_set(22, q, 8, arg, 0);
                        out[0] = q;
                    }
                }
            } else {
                let q = copy_object(a)?;
                node_set(22, q, 8, idx_var_rs(b, c - 1)?, 0);
                out[0] = q;
            }
        }
        908 => {
            // SAFETY: `p_ptr` is valid.
            let ap = unsafe { &*p_ptr };
            let is_u = !ap.xseed.is_null() && unsafe { (*ap.xseed).unnest };
            if is_u && !ap.is_table {
                let rel = plan_rel_impl(p_ptr)?;
                out[0] =
                    invoke::call!(sift_agg_json_text_qual, ptr_ptr_ptr, p2u(&raw const rel), b)?;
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
                    core::ptr::null_mut(),
                )?);
            } else {
                let ri = node_get(44, a, 0);
                out[0] = if c == 0 { ri[0] } else { ri[1] & 1 };
                out[1] = ri[1] >> 8;
                out[2] = if c == 0 { node_get(48, b, 0)[3] } else { ri[0] };
            }
        }
        912 => {
            // SAFETY: `p_ptr` is valid.
            let root = unsafe { p2u((*p_ptr).root) };
            out[0] = u64::from(unsafe_initplan_walk(node_get(44, b, 0)[0], root)?);
        }
        913 => {
            // SAFETY: `p_ptr` is valid.
            let ap = unsafe { &mut *p_ptr };
            let root = p2u(ap.root);
            let rel = p2u(ap.rel);
            let r0 = node_get(48, rel, 0);
            let relid = r0[0] & 0xFFFF;
            let reloptkind = (r0[0] >> 16) & 0xFF;
            let mut gt = !ap.xseed.is_null() && (node_get(47, root, 4)[1] & 1) != 0;
            let (mut cl, mut fq) = (0u64, 0u64);
            for ri in list_to_vec(r0[3])? {
                let rf = node_get(44, ri, 0);
                let pc = (rf[1] & 1) != 0;
                gt |= pc;
                cl = lappend(cl, rf[0])?;
                if !pc
                    && bms_is_empty(rf[2])
                    && bms_equal(rf[3], r0[1])?
                    && invoke::call!(sift_agg_unnest_test_ri, bool_ptr_ptr, a, ri)? == 0
                {
                    fq = lappend(fq, copy_object(rf[0])?)?;
                }
            }
            let _ = pg_try(47, &[fq, relid, 1, 0, 1])?;
            ap.spec.fact_quals = u2p(fq);
            ap.spec.marker = ptr::null_mut();
            ap.spec.vqual_ordered = false;
            ap.spec.vqual_prune_n = 0;
            ap.batch_quals = ptr::null_mut();
            if gt
                && crate::ile::safety_pred::planned_expr_may_raise_after_impl(
                    root as *mut _,
                    cl as *mut _,
                    core::ptr::null_mut(),
                )?
            {
                ap.why = AGG_REFUSE_WHERE;
            } else {
                let ord = invoke::call!(sift_agg_quals_in_order, ptr_ptr_ptr, root, r0[3])?;
                let (mut tx, mut rs) = (0u64, 0u64);
                for ri in list_to_vec(ord)? {
                    let mut br = 0u64;
                    let pc = (node_get(44, ri, 0)[1] & 1) != 0;
                    if !pc
                        && reloptkind == u64::from(RELOPT_BASEREL)
                        && invoke::call!(
                            sift_agg_text_match,
                            ptr_ptr_ptr_ptr,
                            rel,
                            ri,
                            p2u(&raw mut br)
                        )? != 0
                    {
                        tx = lappend(tx, ri)?;
                    } else {
                        rs = lappend(rs, ri)?;
                    }
                }
                out[0] = 1;
                out[1] = list_concat(tx, rs)?;
            }
        }
        914 => {
            // SAFETY: `p_ptr` is valid.
            let ap = unsafe { &*p_ptr };
            if c == 0 {
                let iq_len = list_len(p2u(ap.spec.indexqual)) + list_len(p2u(ap.spec.jsonqual));
                let vq_len = list_len(p2u(ap.spec.vqual));
                out[1] = u64::from(iq_len as u32) | (u64::from(vq_len as u32) << 32);
                out[2] = list_len(p2u(ap.batch_quals)) as u32 as u64;
                out[3] = u64::from(list_len(p2u(ap.text_quals)) as u32)
                    | (u64::from(ap.spec.tid_range) << 32);
                let cl = node_get(44, b, 0)[0];
                let pc = (node_get(44, b, 0)[1] & 1) != 0;
                let indpred = if !ap.index.is_null() {
                    node_get(50, p2u(ap.index), 0)[3]
                } else {
                    0
                };
                if invoke::call!(sift_agg_unnest_test_ri, bool_ptr_ptr, a, b)? != 0
                    || (indpred != 0 && pg_try(116, &[list_make1(cl)?, indpred, 0, 0, 6])?[0] != 0)
                {
                    out[0] = 1;
                } else if invoke::call!(sift_agg_marker_take, bool_ptr_ptr, a, b)? != 0 {
                    out[0] = 2;
                } else if !pc
                    && (invoke::call!(sift_agg_tid_qual, bool_ptr_ptr, a, b)? != 0
                        || invoke::call!(sift_agg_text_qual, bool_ptr_ptr, a, b)? != 0)
                {
                    out[0] = 3;
                }
            } else if c == 1 {
                let (ib, imp, vb, bb, bqs) =
                    (in_i32[0], in_i32[1], in_i32[2], in_i32[3], in_i32[4]);
                let tb = b as u32 as i32;
                let va = list_len(p2u(ap.spec.vqual));
                let sc = list_len(p2u(ap.batch_quals)) <= bb
                    && (list_len(p2u(ap.spec.indexqual)) + list_len(p2u(ap.spec.jsonqual)) - imp
                        > ib
                        || list_len(p2u(ap.text_quals)) > tb
                        || ((b >> 32) == 0 && ap.spec.tid_range));
                let mut mn = if sc { SIFT_BQ_SCAN } else { SIFT_BQ_HEAP };
                let mut mx = mn;
                for k in vb..va {
                    let sk = if bqs >= 0 && va == vb + 1 {
                        bqs
                    } else {
                        let vq = list_nth(p2u(ap.spec.vqual), k)?;
                        invoke::clause_stage(a, vq)? as i64 as i32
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
                let rf = node_get(44, b, 0);
                let pc = (rf[1] & 1) != 0;
                let rs = !pc
                    && crate::ile::safety_pred::planned_expr_may_raise_after_impl(
                        ap.root,
                        rf[0] as *mut _,
                        core::ptr::null_mut(),
                    )?;
                let ct = tag_of(rf[0]);
                let ar = if ct == TAG_OPER_EXPR {
                    node_get(14, rf[0], 0)[3]
                } else if ct == TAG_FUNC_EXPR {
                    node_get(15, rf[0], 0)[3]
                } else {
                    0
                };
                let mut hd = false;
                let vq_len = list_len(p2u(ap.spec.vqual));
                if vq_len > c - 2 {
                    for x in list_to_vec(ar)? {
                        if tag_of(x) == TAG_VAR && (node_get(11, x, 0)[2] >> 32) as u32 == JSONBOID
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
            // SAFETY: `p_ptr` is valid.
            let ap = unsafe { &mut *p_ptr };
            if c < 0 {
                ap.why = AGG_REFUSE_WHERE;
                ap.why_at = u2p(node_get(44, b, 0)[0]);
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
                        for q in list_to_vec(p2u(ap.spec.vqual))? {
                            if invoke::plan_ok(a, q, p2u(ap.root))? == 0 {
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
                    && invoke::stable_vector(a, p2u(ap.spec.vqual))? == 0
                {
                    ap.why = AGG_REFUSE_WHERE;
                    ok = false;
                }
                if ok {
                    let mut vars: *mut c_void = ptr::null_mut();
                    let fits = invoke::call!(
                        sift_agg_pgexpr_vars,
                        bool_ptr_u32_int_ptr,
                        p2u(ap.spec.vqual),
                        u64::from(SIFT_AGG_BQ_RELID),
                        0,
                        p2u(&raw mut vars)
                    )? != 0;
                    let _ = crate::plan::host::pg::free_deep(p2u(vars) as *mut _)?;
                    if !fits {
                        ap.why = AGG_REFUSE_WHERE;
                        ok = false;
                    }
                }
                if ok {
                    let _ = invoke::call!(sift_agg_marker_joins, void_ptr, a)?;
                    ok = invoke::call!(sift_agg_compile_text, bool_ptr, a)? != 0
                        && !(ap.spec.tid_range && !ap.text.is_null());
                }
                out[0] = u64::from(ok);
            }
        }
        916 => {
            // SAFETY: `p_ptr` is valid.
            let ap = unsafe { &mut *p_ptr };
            match c {
                0 => {
                    let hz = !ap.ops.is_null() && node_get(54, p2u(ap.ops), 0)[0] != 0;
                    let pc = (node_get(44, b, 0)[1] & 1) != 0;
                    out = [
                        p2u(ap.root),
                        p2u(ap.rel),
                        u64::from(pc) | (u64::from(hz) << 1),
                        0,
                    ];
                }
                1 => out[0] = tests_bool_qual_impl(p_ptr, b)?,
                2 => {
                    let qt = tag_of(b);
                    let arg = if qt == TAG_NULL_TEST {
                        node_get(18, b, 0)[1]
                    } else if qt == TAG_OPER_EXPR {
                        list_nth(node_get(14, b, 0)[3], 0)?
                    } else if qt == TAG_SAOP {
                        list_nth(node_get(36, b, 0)[2], 0)?
                    } else {
                        0
                    };
                    if !ap.index.is_null() && arg != 0 && tag_of(arg) == TAG_VAR {
                        let va = node_get(11, arg, 0)[1] as i64 as i32;
                        let nk = ((node_get(50, p2u(ap.index), 0)[1] >> 16) & 0xFFFF) as i32;
                        if va >= 1 && va <= nk {
                            ap.key_quals = u2p(lappend(p2u(ap.key_quals), in_u64[0])?);
                        }
                    }
                    ap.spec.indexqual = u2p(list_concat(p2u(ap.spec.indexqual), in_u64[1])?);
                }
                3 | 4 => {
                    let is_u = !ap.xseed.is_null() && unsafe { (*ap.xseed).unnest };
                    let hd = ap.is_table
                        && is_u
                        && pg_try(55, &[b, 8, 0])?[0] == 0
                        && !crate::ile::safety_pred::has_any_param_impl(b as *mut _)?;
                    let tjson =
                        !ap.ops.is_null() && ((node_get(54, p2u(ap.ops), 1)[0] >> 2) & 1) != 0;
                    let skip = c == 4
                        || hd
                        || (ap.is_table && !tjson)
                        || crate::plan::cte::cols::plan_unnest_keys_rs(a)?;
                    if !skip {
                        let rel = plan_rel_impl(p_ptr)?;
                        out[0] =
                            invoke::call!(sift_agg_json_qual, ptr_ptr_ptr, p2u(&raw const rel), b)?;
                    }
                    out[1] = u64::from(hd);
                }
                5 => ap.spec.jsonqual = u2p(lappend(p2u(ap.spec.jsonqual), b)?),
                6 => out[0] = invoke::call!(sift_agg_text_clause, bool_ptr_ptr, p2u(ap.rel), b)?,
                7 => ap.batch_quals = u2p(lappend(p2u(ap.batch_quals), b)?),
                8 => ap.heap_rows = true,
                9 => {
                    let mut rest = 0u64;
                    out[0] = invoke::call!(
                        sift_agg_tests_contains_quals,
                        ptr_ptr_ptr_ptr,
                        a,
                        b,
                        p2u(&raw mut rest)
                    )?;
                    out[1] = rest;
                }
                10 => {
                    let rel = plan_rel_impl(p_ptr)?;
                    let ts = invoke::call!(
                        sift_agg_contains_quals,
                        ptr_ptr_ptr,
                        p2u(&raw const rel),
                        b
                    )?;
                    out[0] = ts;
                    if ts == 0 {
                        out[1] = crate::plan::cte::cols_api::plan_json_vars_or_test_rs(
                            a, b, true, true,
                        )?;
                    }
                }
                11 => ap.spec.indexqual = u2p(list_concat(p2u(ap.spec.indexqual), b)?),
                12 => ap.spec.indexqual = u2p(lappend(p2u(ap.spec.indexqual), b)?),
                _ => {}
            }
        }
        917 => {
            // SAFETY: `p_ptr` is valid.
            let ap = unsafe { &mut *p_ptr };
            if ap.batch_ok {
                let rows = f64::from_bits(node_get(48, p2u(ap.rel), 3)[1]).max(1.0);
                let jt = crate::plan::cte::cols_api::plan_json_vars_or_test_rs(a, b, true, true)?;
                let dn = crate::plan::cte::cols_api::doc_nulls_as_presence_rs(a, jt)?;
                let ul = invoke::call!(sift_agg_unnest_length_vars, ptr_ptr_ptr, a, dn)?;
                let cl = chosen_alts_mut(ul, rows)?;
                let relid = node_get(48, p2u(ap.rel), 0)[0] & 0xFFFF;
                let _ = pg_try(47, &[cl, relid, u64::from(SIFT_AGG_BQ_RELID), 0, 1])?;
                let mut jb = false;
                if !ap.xseed.is_null() && unsafe { (*ap.xseed).unnest } {
                    let vs = pg_try(51, &[cl, PVC_RECURSE_PLACEHOLDERS as u64, 0, 0])?[0];
                    for v in list_to_vec(vs)? {
                        jb |= (node_get(11, v, 0)[2] >> 32) as u32 == JSONBOID;
                    }
                }
                if !jb {
                    let st2 = invoke::plan_stage(a, cl, p2u(ap.root))? as i64 as i32;
                    if st2 >= 0 {
                        let mut imp = 0i32;
                        ap.spec.vqual = u2p(lappend(p2u(ap.spec.vqual), cl)?);
                        let hz = !ap.ops.is_null() && node_get(54, p2u(ap.ops), 0)[0] != 0;
                        if c != 0 && hz {
                            let rel = plan_rel_impl(p_ptr)?;
                            let im = implied_qual_impl(p2u(ap.root), b)?;
                            let iq = if im != 0 {
                                index_qual_impl(p_ptr, im)?
                            } else {
                                0
                            };
                            let uk = crate::plan::cte::cols::plan_unnest_keys_rs(a)?;
                            let ln = if uk {
                                0
                            } else {
                                invoke::call!(
                                    sift_agg_json_length_qual,
                                    ptr_ptr_ptr,
                                    p2u(&raw const rel),
                                    b
                                )?
                            };
                            if iq != 0 {
                                ap.spec.indexqual = u2p(lappend(p2u(ap.spec.indexqual), iq)?);
                                imp += 1;
                            }
                            if ln != 0 {
                                ap.spec.jsonqual = u2p(lappend(p2u(ap.spec.jsonqual), ln)?);
                                imp += 1;
                            }
                        }
                        out = [1, st2 as u32 as u64, imp as u32 as u64, 0];
                    }
                }
            }
        }
        _ => {}
    }
    Ok(out)
}
