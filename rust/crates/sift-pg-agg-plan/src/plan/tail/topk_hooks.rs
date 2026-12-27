//! Rust implementation of the top-k / limit / ordered-prefix / invert /
//! distinct-key-presence shims from `agg_plan_pl_pg_hooks.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::invoke;
use core::ffi::c_void;

use sift_abi::pg::{BOOLOID, INT8OID};
use sift_cost::plan_cost::{topk_limit_plus_offset, topk_path_force_skip};
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;

use crate::hooks::sift_agg_forced;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;

use crate::hooks::{sift_agg_has_numeric_paths, sift_agg_spec_path_avgs};
use crate::ile::safety_pred::agg_query_aggs_may_raise;
use crate::ile::unique_key::sift_agg_unique_key;
use crate::plan::abi::rewrite::{
    CSiftAggKey, RELOPT_UPPER_REL, REWRITE_TAG_CONST as TAG_CONST,
    REWRITE_TAG_CUSTOM_PATH as TAG_CUSTOM_PATH, REWRITE_TAG_PARAM as TAG_PARAM,
    REWRITE_TAG_PROJ_PATH as TAG_PROJ_PATH, REWRITE_TAG_RELABEL as TAG_RELABEL,
    REWRITE_TAG_SUBLINK as TAG_SUBLINK, REWRITE_TAG_SUBPLAN as TAG_SUBPLAN,
    REWRITE_TAG_VAR as TAG_VAR, SIFT_AGG_PARAM_ROWS, SIFT_AGG_ROWS_ALL, TAG_COLLATE_EXPR,
    TAG_SUBQ_PATH,
};
use crate::plan::bridge::ast_helpers::{add_sort_clause_impl, make_query_impl};
use crate::plan::bridge::pg::bms_is_member;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::expr_kids;
use crate::plan::bridge::pg::expr_type_mod_coll;
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::lcons;
use crate::plan::bridge::pg::list_copy_head;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_make1;
use crate::plan::bridge::pg::list_make1_oid;
use crate::plan::bridge::pg::list_make2;
use crate::plan::bridge::pg::list_make3;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::make_ands_explicit;
use crate::plan::bridge::pg::make_int4_const;
use crate::plan::bridge::pg::make_int8_const;
use crate::plan::bridge::pg::make_null_test;
use crate::plan::bridge::pg::make_opclause;
use crate::plan::bridge::pg::make_tlist_entry;
use crate::plan::bridge::pg::pg_equal;
use crate::plan::bridge::pg::run_pg;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::F_COUNT_ANY;
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::node::datum::sift_agg_key_generic;
use crate::plan::tail::order_paths::free_spec_pub;

fn limit_plus_offset(q: u64, max_k: i64, with_ties: bool) -> Result<u32, SiftError> {
    let f = node_get(1, q, 0)[0];
    let q2 = node_get(1, q, 2);
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    if b(12)
        || b(4)
        || (!with_ties && !b(18))
        || q2[2] == 0
        || tag_of(q2[2]) != TAG_CONST
        || ((node_get(13, q2[2], 0)[2] >> 32) & 1) != 0
    {
        return Ok(0);
    }
    let limit = node_get(13, q2[2], 0)[3] as i64;
    let mut offset = 0i64;
    if q2[3] != 0 {
        if tag_of(q2[3]) != TAG_CONST || ((node_get(13, q2[3], 0)[2] >> 32) & 1) != 0 {
            return Ok(0);
        }
        offset = node_get(13, q2[3], 0)[3] as i64;
    }
    Ok(topk_limit_plus_offset(limit, offset, max_k))
}

fn not_given_walk(n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag_of(n);
    if t == TAG_PARAM {
        return Ok(node_get(31, n, 0)[0] != 0);
    }
    if t == TAG_VAR || t == TAG_SUBLINK || t == TAG_SUBPLAN {
        return Ok(true);
    }
    for k in expr_kids(n, false)? {
        if not_given_walk(k)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn given_count(n: u64) -> Result<bool, SiftError> {
    Ok(
        n == 0
            || tag_of(n) == TAG_CONST
            || (!not_given_walk(n)? && pg_try(55, &[n, 0, 0])?[0] == 0),
    )
}

pub fn rows_count_of_impl(q: u64) -> Result<u64, SiftError> {
    let f = node_get(1, q, 0)[0];
    let q2 = node_get(1, q, 2);
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    if !b(13) || b(12) || b(4) || !b(18) || q2[2] == 0 {
        return Ok(0);
    }
    let pair = list_make2(q2[2], q2[3])?;
    if !crate::ile::safety_pred::node_has_extern_param_impl(pair as *mut _)?
        || !given_count(q2[2])?
        || !given_count(q2[3])?
    {
        return Ok(0);
    }
    Ok(pair)
}

pub fn topk_of_impl(q: u64) -> Result<u32, SiftError> {
    let f = node_get(1, q, 0)[0];
    if ((f >> 13) & 1) == 0 || ((f >> 3) & 1) != 0 {
        return Ok(0);
    }
    let lim = node_get(55, 0, 3)[0] as i64;
    let k = limit_plus_offset(q, lim, false)?;
    Ok(if k == 0 && rows_count_of_impl(q)? != 0 {
        SIFT_AGG_PARAM_ROWS
    } else {
        k
    })
}

pub fn rows_k_of_impl(q: u64) -> Result<u32, SiftError> {
    let f = node_get(1, q, 0)[0];
    let k = if ((f >> 13) & 1) == 0 {
        0
    } else {
        limit_plus_offset(q, i64::from(SIFT_AGG_ROWS_ALL - 1), true)?
    };
    Ok(if k == 0 && rows_count_of_impl(q)? != 0 {
        SIFT_AGG_PARAM_ROWS
    } else {
        k
    })
}

pub fn limit_of_impl(q: u64) -> Result<u32, SiftError> {
    let f = node_get(1, q, 0)[0];
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    if b(13)
        || b(3)
        || !b(9)
        || b(10)
        || b(11)
        || b(5)
        || b(8)
        || b(17)
        || invoke::call!(agg_query_aggs_may_raise, bool_ptr, q)? != 0
    {
        return Ok(0);
    }
    let lim = node_get(55, 0, 3)[1] as i64;
    limit_plus_offset(q, lim, false)
}

pub fn order_items_impl(
    q: u64,
    clauses: u64,
    scan_tlist: u64,
    s: *mut CSiftAggSpec,
) -> Result<bool, SiftError> {
    let max_items = node_get(55, 0, 2)[3] as i32;
    if list_len(clauses) > max_items {
        return Ok(false);
    }
    let tl = node_get(1, q, 0)[3];
    let stl = list_to_vec(scan_tlist)?;
    // SAFETY: `s` is valid.
    let sp = unsafe { &mut *s };
    for sgc in list_to_vec(clauses)? {
        let e = pg_try(57, &[sgc, tl, 0, 0])?[0];
        let et = tag_of(e);
        let arg = if et == TAG_COLLATE_EXPR {
            node_get(35, e, 0)[0]
        } else if et == TAG_RELABEL {
            node_get(32, e, 0)[0]
        } else {
            0
        };
        let ce = if arg != 0 && expr_type_mod_coll(arg)?.0 == expr_type_mod_coll(e)?.0 {
            arg
        } else {
            e
        };
        let mut pos = -1i32;
        for (i, &te) in stl.iter().enumerate() {
            if pg_equal(node_get(28, te, 0)[0], ce)? {
                pos = i as i32;
                break;
            }
        }
        let sg = node_get(29, sgc, 0);
        let sortop = sg[2] as u32;
        if pos < 0 || sortop == 0 {
            return Ok(false);
        }
        if pos < sp.nkeys {
            // SAFETY: `pos < sp.nkeys`.
            let kp = unsafe { sp.key.add(pos as usize) };
            if invoke::call!(sift_agg_key_generic, bool_ptr_ptr, p2u(s), p2u(kp))? != 0 {
                return Ok(false);
            }
        }
        let idx = sp.ntopk as usize;
        sp.topk_item[idx] = CSiftAggTopKItem {
            pos,
            sortop,
            collid: expr_type_mod_coll(e)?.2,
            nulls_first: (sg[3] & 1) != 0,
        };
        sp.ntopk += 1;
    }
    Ok(true)
}

pub fn topk_paths_impl(root: u64, input_rel: u64, output_rel: u64) -> Result<(), SiftError> {
    let parse = node_get(47, root, 0)[0];
    let k = topk_of_impl(parse)?;
    let target = node_get(47, root, 100 + node_get(55, 0, 6)[2])[0];
    let kind = ((node_get(48, input_rel, 0)[0] >> 16) & 0xFF) as u32;
    if k == 0 || target == 0 || kind != RELOPT_UPPER_REL {
        return Ok(());
    }
    let force = node_get(55, 0, 1)[1] != 0;
    let group_methods = node_get(55, 0, 4)[0];
    let paths = list_to_vec(node_get(48, input_rel, 1)[2])?;
    let mut cheapest = f64::MAX;
    if force {
        for &p in &paths {
            if tag_of(p) == TAG_CUSTOM_PATH {
                let tc = f64::from_bits(node_get(51, p, 1)[2]);
                if tc < cheapest {
                    cheapest = tc;
                }
            }
        }
    }
    let target_exprs = node_get(51, target, 3)[0];
    let sort_clause = node_get(1, parse, 2)[1];
    let sort_pks = node_get(47, root, 2)[1];
    for &path in &paths {
        if tag_of(path) != TAG_CUSTOM_PATH {
            continue;
        }
        let p1 = node_get(51, path, 1);
        let tc = f64::from_bits(p1[2]);
        if topk_path_force_skip(force, tc, cheapest) {
            continue;
        }
        let p0 = node_get(51, path, 0);
        let p2 = node_get(51, path, 2);
        let pt_exprs = node_get(51, p0[2], 3)[0];
        if p2[1] != group_methods || !pg_equal(pt_exprs, target_exprs)? {
            continue;
        }
        let s: *mut CSiftAggSpec = crate::ile::host_spec::spec_unpack_impl(
            list_nth(p2[2], 0)? as *mut _,
            core::ptr::null_mut(),
        )?
        .cast();
        // SAFETY: `s` was unpacked above.
        let sp = unsafe { &mut *s };
        let par_aware = ((p0[0] >> 16) & 1) != 0;
        // SAFETY: the unpacked spec owns a live array of aggregate calls.
        let (pavgs, hnum) = unsafe { (sift_agg_spec_path_avgs(s), sift_agg_has_numeric_paths(s)) };
        let mut top = 0u64;
        if sp.nsets == 0
            && sp.topk == 0
            && sp.nord == 0
            && sp.nparts == 0
            && !par_aware
            && pavgs == 0
            && !hnum
            && order_items_impl(parse, sort_clause, list_nth(p2[2], 1)?, s)?
        {
            sp.topk = k;
            sp.topk_count = u2p(rows_count_of_impl(parse)?);
            sp.having = list_nth(p2[2], 2)? != 0;
            top = pg_try(126, &[path, 0, 0, 7])?[0];
            node_set(23, top, 4, output_rel, target);
            let rows_in = f64::from_bits(p1[0]);
            let clamped = f64::from_bits(pg_try(103, &[rows_in.to_bits(), 0, 0, 3])?[0]);
            node_set(23, top, 5, sort_pks, clamped.min(f64::from(k)).to_bits());
            let new_tc = tc + sift_agg_forced(0.0001 * rows_in);
            node_set(23, top, 6, p1[1], new_tc.to_bits());
            let pk = crate::ile::host_spec::spec_pack_impl(s)? as u64;
            let priv_l = list_make3(pk, list_nth(p2[2], 1)?, list_nth(p2[2], 2)?)?;
            node_set(23, top, 8, priv_l, 0);
        }
        free_spec_pub(s)?;
        if top != 0 {
            let _ = pg_try(103, &[output_rel, top, 0, 0])?;
        }
    }
    Ok(())
}

fn constant_for(rel: u64, pk: u64, rti: u32) -> Result<bool, SiftError> {
    let ec = node_get(46, pk, 3)[3];
    let members = pg_try(124, &[ec, u64::from(rti)])?[0];
    let subroot = node_get(48, rel, 4)[3];
    let sub_tl = node_get(1, node_get(47, subroot, 0)[0], 0)[3];
    let sub_tl_len = list_len(sub_tl);
    for em in list_to_vec(members)? {
        let e = node_get(46, em, 2);
        let x = pg_try(41, &[e[0], 0, 5])?[0];
        let xt = tag_of(x);
        if xt == TAG_CONST && bms_is_member(rti as i32, e[3])? {
            return Ok(true);
        }
        if xt == TAG_VAR {
            let v0 = node_get(11, x, 0);
            let att = v0[1] as i64 as i32;
            if (v0[0] as u32) == rti && (v0[2] as u32) == 0 && att > 0 && att <= sub_tl_len {
                let te_e = node_get(28, list_nth(sub_tl, att - 1)?, 0)[0];
                if tag_of(pg_try(41, &[te_e, 0, 5])?[0]) == TAG_CONST {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn make_zero_or_one(is_zero: u64, loc: i32) -> Result<u64, SiftError> {
    let w = crate::plan::host::pg::make_or_copy(12, core::ptr::null_mut())? as u64;
    let ce = crate::plan::host::pg::make_or_copy(11, core::ptr::null_mut())? as u64;
    node_set(22, w, 4, is_zero, make_int8_const(0)?);
    node_set(22, ce, 22, u64::from(INT8OID), (loc as u32 as u64) << 32);
    node_set(22, ce, 23, list_make1(w)?, 0);
    node_set(22, ce, 3, 0, make_int8_const(1)?);
    Ok(ce)
}

fn pg_hooks_ext(
    _op: u32,
    a: u64,
    b: u64,
    c: u64,
    d: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match d {
        1 if b == 2 => {
            let mut sub = if tag_of(a) == TAG_SUBQ_PATH {
                node_get(51, a, 2)[0]
            } else {
                0
            };
            if sub != 0 && tag_of(sub) == TAG_PROJ_PATH {
                sub = node_get(51, sub, 2)[0];
            }
            let gm = node_get(55, 0, 4)[0];
            out[0] = u64::from(
                sub != 0 && tag_of(sub) == TAG_CUSTOM_PATH && node_get(51, sub, 2)[1] == gm,
            );
            out[1] = node_get(51, a, 0)[3];
        }
        8 => {
            let eo = node_get(14, c, 0);
            let key = CSiftAggKey {
                expr: u2p(b),
                opno: eo[0] as u32,
                collid: (eo[2] >> 32) as u32,
                null_safe: false,
            };
            out[0] = invoke::call!(
                sift_agg_unique_key,
                bool_u32_u32_int_int_ptr,
                a,
                1,
                1,
                0,
                p2u(&raw const key)
            )?;
        }
        9 => {
            let (cnt, eqc, ckey, prest, crest) = (
                in_u64[0],
                copy_object(in_u64[1])?,
                in_u64[2],
                in_u64[3],
                in_u64[4],
            );
            let e_args = node_get(14, eqc, 0)[3];
            let l = pg_try(41, &[list_nth(e_args, 0)?, 0, 5])?[0];
            let r = pg_try(41, &[list_nth(e_args, 1)?, 0, 5])?[0];
            let l_lvl = 1u64.wrapping_sub(node_get(11, l, 0)[2] & 0xFFFF_FFFF);
            let r_lvl = 1u64.wrapping_sub(node_get(11, r, 0)[2] & 0xFFFF_FFFF);
            node_set(19, l, 3, l_lvl, node_get(11, l, 1)[3]);
            node_set(19, r, 3, r_lvl, node_get(11, r, 1)[3]);
            let q0 = node_get(1, a, 0);
            let q3 = node_get(1, a, 3);
            let q4 = node_get(1, a, 4);
            let can_set_tag = (q0[0] >> 21) & 1;
            let parents = make_query_impl(
                copy_object(q0[1])?,
                copy_object(q3[2])?,
                copy_object(node_get(24, q0[2], 0)[0])?,
                make_ands_explicit(lcons(eqc, copy_object(prest)?)?)?,
                list_make1(make_tlist_entry(make_int4_const(1)?, 1, 0, false)?)?,
            )?;
            node_set(1, parents, 5, 4, can_set_tag);
            let esl = crate::plan::host::pg::make_or_copy(19, core::ptr::null_mut())? as u64;
            node_set(16, esl, 0, 0, 0);
            node_set(16, esl, 1, parents, 0);
            node_set(16, esl, 2, (-1i64) as u64, 0);
            let cd = crate::plan::host::pg::make_or_copy(20, core::ptr::null_mut())? as u64;
            let arg = make_tlist_entry(copy_object(ckey)?, 1, 0, false)?;
            let args = list_make1(arg)?;
            let ctype = (node_get(11, ckey, 0)[2] >> 32) as u32;
            node_set(18, cd, 3, u64::from(F_COUNT_ANY), u64::from(INT8OID));
            node_set(
                18,
                cd,
                4,
                list_make1_oid(ctype)?,
                list_make1(add_sort_clause_impl(arg, args, true)?)?,
            );
            node_set(18, cd, 1, args, 0);
            node_set(18, cd, 7, 0, (-1i64) as u64);
            node_set(18, cd, 2, (-1i64) as u64, (-1i64) as u64);
            let s0 = node_get(1, b, 0);
            let s3 = node_get(1, b, 3);
            let cnt_t = node_get(28, cnt, 0);
            let keys = make_query_impl(
                copy_object(s0[1])?,
                copy_object(s3[2])?,
                copy_object(node_get(24, s0[2], 0)[0])?,
                make_ands_explicit(lappend(copy_object(crest)?, esl)?)?,
                list_make1(make_tlist_entry(cd, 1, cnt_t[3], false)?)?,
            )?;
            node_set(1, keys, 5, 4, can_set_tag);
            node_set(1, keys, 5, 1, 1);
            node_set(1, keys, 5, 2, 1);
            if c != 0 {
                let minus = pg_try(
                    73,
                    &[
                        1,
                        p2u(b"-\0".as_ptr()),
                        u64::from(INT8OID),
                        u64::from(INT8OID),
                        3,
                    ],
                )?[0] as u32;
                let xsl = crate::plan::host::pg::make_or_copy(19, core::ptr::null_mut())? as u64;
                node_set(16, xsl, 0, 3, 0);
                node_set(16, xsl, 1, keys, 0);
                node_set(16, xsl, 2, (-1i64) as u64, 0);
                let ne = make_opclause(minus, INT8OID, cnt_t[0], xsl, 0)?;
                node_set(22, ne, 6, pg_try(70, &[u64::from(minus)])?[0], 0);
                node_set(22, cnt, 0, ne, 0);
                node_set(1, a, 0, make_ands_explicit(prest)?, 0);
            } else {
                node_set(1, keys, 12, q3[3], (q4[1] & 0xFFFF_FFFF) | (q4[2] << 32));
                node_set(1, a, 14, keys, 0);
            }
            out[0] = 1;
        }
        10 => {
            let gd = (node_get(1, a, 0)[0] >> 20) & 1;
            let gs = node_get(1, a, 1)[1];
            out[0] = pg_try(57, &[gs, gd, 256, 6])?[0];
        }
        11 => {
            let a0 = node_get(20, a, 0);
            let loc = node_get(20, a, 2)[1] as i64 as i32;
            let gt = expr_type_mod_coll(b)?.0;
            let is_row = pg_try(78, &[u64::from(gt), 0, 0, 0, 0])?[3] != 0;
            if a0[3] == 0 && !is_row {
                let nt = make_null_test(copy_object(b)?, false, loc)?;
                out[0] = make_zero_or_one(nt, loc)?;
            } else {
                let cnt = copy_object(a)?;
                node_set(18, cnt, 4, node_get(20, cnt, 1)[0], 0);
                let te = list_nth(node_get(20, cnt, 0)[2], 0)?;
                let rn = node_get(28, te, 0)[1];
                node_set(22, te, 1, rn, 0);
                node_set(18, cnt, 2, (-1i64) as u64, (-1i64) as u64);
                let iz = crate::plan::bridge::pg::make_named_binop(
                    false,
                    b"=\0",
                    INT8OID,
                    INT8OID,
                    BOOLOID,
                    cnt,
                    make_int8_const(0)?,
                )?;
                out[0] = make_zero_or_one(iz, loc)?;
            }
        }
        12 => out[0] = u64::from(constant_for(a, b, c as u32)?),
        13 => {
            let np = crate::plan::host::pg::make_or_copy(24, b as *mut _)? as u64;
            node_set(23, np, 5, list_copy_head(c, in_i32[0])?, 0);
            let _ = pg_try(103, &[a, np, 0, 0])?;
        }
        _ => {}
    }
    Ok(out)
}

// ---- Exported C-ABI entrypoints ----

pub unsafe extern "C" fn sift_agg_rows_count_of(q: *const c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || rows_count_of_impl(p2u(q))) })
}

pub unsafe extern "C" fn sift_agg_topk_of(q: *const c_void) -> u32 {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(0, || topk_of_impl(p2u(q))) }
}

pub unsafe fn sift_agg_rows_k_of(q: *const c_void) -> u32 {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(0, || rows_k_of_impl(p2u(q))) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_limit_of(q: *mut c_void) -> u32 {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(0, || limit_of_impl(p2u(q))) }
}

pub unsafe extern "C" fn sift_agg_topk_items(
    q: *const c_void,
    scan_tlist: *const sift_abi::PgList,
    s: *mut CSiftAggSpec,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let sc = node_get(1, p2u(q), 2)[1];
            order_items_impl(p2u(q), sc, p2u(scan_tlist), s)
        })
    }
}

pub unsafe fn sift_agg_topk_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            topk_paths_impl(p2u(root), p2u(input_rel), p2u(output_rel))
        })
    };
}

pub unsafe extern "C" fn sift_agg_subquery_ordered(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rti: u32,
) {
    let qpks = node_get(47, p2u(root), 3)[0];
    let subroot = node_get(48, p2u(rel), 4)[3];
    if qpks == 0 || subroot == 0 {
        return;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            let host = PtRestHost::new(&pg_hooks_ext);
            let pl = node_get(48, p2u(rel), 1)[2];
            let mut out = [0u64; 2];
            run_plan_tail_entry(
                37,
                &host,
                &[p2u(root), p2u(rel), u64::from(rti), qpks, pl],
                &mut out,
            )?;
            Ok(())
        });
    }
}

pub unsafe extern "C" fn sift_agg_invert_parents(q: *mut c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&pg_hooks_ext);
            let mut out = [0u64; 2];
            run_plan_tail_entry(35, &host, &[p2u(q)], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}

pub unsafe extern "C" fn sift_agg_distinct_key_presence(q: *mut c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&pg_hooks_ext);
            let mut out = [0u64; 2];
            run_plan_tail_entry(36, &host, &[p2u(q)], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}
