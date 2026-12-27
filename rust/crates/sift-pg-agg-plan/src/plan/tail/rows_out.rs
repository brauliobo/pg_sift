//! Rust implementation of `tail_b` (`rows_out`, `placeholder`,
//! `having_filter_push`) and `tail_c` (`lineage`, `union_partials`), replacing
//! `src/host_pg/agg_plan_pl_tail_b.c` and `src/host_pg/agg_plan_pl_tail_c.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::invoke;
use core::ffi::c_void;

use sift_abi::pg::INT8OID;
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;

use crate::plan::tail::plan::rows_dim_wide_ref_slot_rs;
use crate::plan::tail::plan::rows_upsert_col_key_rs;
use crate::plan::tail::plan::rows_upsert_dim_key_rs;
use sift_pg_agg_abi::agg::CSiftAggRowOut;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

use crate::hooks::{sift_agg_in_target, sift_agg_placeholder_is_expr};
use crate::ile::safety_pred::agg_node_null_on_null;
use crate::plan::abi::rewrite::{
    AGG_REFUSE_AGGREGATE, AGG_REFUSE_TOPN_SHAPE, CAggPlan, FIRST_LOW_INVALID_HEAP_ATTNO,
    RELKIND_RELATION, RELOPT_BASEREL, REWRITE_TAG_FROM_EXPR as TAG_FROM_EXPR,
    REWRITE_TAG_JOIN_EXPR as TAG_JOIN_EXPR, REWRITE_TAG_PHV as TAG_PHV, SAGG_OUT_DIM_HEAP,
    SAGG_OUT_HEAP, SAGG_OUT_TOTAL, SAGG_SRC_DIM, SELF_ITEM_PTR_ATTNO, SIFT_AGG_ARM_TOPN,
    SIFT_AGG_ELEM_PRESENT, TIDOID, agg_ext_stream, agg_star_preserves_dim, zero_col,
};
use crate::plan::bridge::pg::bms_add_member;
use crate::plan::bridge::pg::bms_copy;
use crate::plan::bridge::pg::bms_is_empty;
use crate::plan::bridge::pg::bms_is_member;
use crate::plan::bridge::pg::bms_is_subset;
use crate::plan::bridge::pg::bms_make_singleton;
use crate::plan::bridge::pg::bms_next_member;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::expr_kids;
use crate::plan::bridge::pg::expr_replace_kids;
use crate::plan::bridge::pg::expr_type_mod_coll;
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::lappend_oid;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::make_tlist_entry;
use crate::plan::bridge::pg::make_var;
use crate::plan::bridge::pg::palloc;
use crate::plan::bridge::pg::run_pg;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::pg::tlist_add;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::SAGG_OUT_KEY;
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::node::explain::sift_agg_deparse_planning;
use crate::plan::pb::exports::card::sift_agg_score_col;
use crate::plan::pb::exports::sift_agg_arm_refused_by;
use crate::plan::qual::exports::sift_agg_values_exact;
use crate::plan::rewrites::plan_compile::{
    compile_agg_native_impl, compile_sort_key_impl, plan_rel_impl,
};
use crate::plan::star::plan::sift_agg_star_column;

fn window_aggref(wf: u64) -> Result<u64, SiftError> {
    let a = crate::plan::host::pg::make_or_copy(20, core::ptr::null_mut())? as u64;
    let w0 = node_get(39, wf, 0);
    let w1 = node_get(39, wf, 1);
    let (mut args, mut argtypes) = (0u64, 0u64);
    for (i, arg) in list_to_vec(w0[2])?.into_iter().enumerate() {
        args = lappend(args, make_tlist_entry(arg, (i + 1) as i16, 0, false)?)?;
        argtypes = lappend_oid(argtypes, expr_type_mod_coll(arg)?.0)?;
    }
    node_set(18, a, 3, w0[0] & 0xFFFF_FFFF, w0[0] >> 32);
    node_set(18, a, 5, w1[0], w1[1]);
    node_set(18, a, 6, 0, (w0[1] >> 33) & 1);
    node_set(18, a, 0, w0[3], 0);
    node_set(18, a, 1, args, 0);
    node_set(18, a, 4, argtypes, 0);
    node_set(18, a, 7, 0, w1[2]);
    Ok(a)
}

fn push_out(p: *mut CAggPlan, ro: CSiftAggRowOut, entry: u64) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid and `spec.out` has capacity.
    unsafe {
        let ap = &mut *p;
        *ap.spec.out.add(ap.spec.nout as usize) = ro;
        ap.spec.nout += 1;
        let mut tl = p2u(ap.scan_tlist);
        tlist_add(&mut tl, entry, 0, false)?;
        ap.scan_tlist = u2p(tl);
    }
    Ok(true)
}

fn add_dim_key(
    p: *mut CAggPlan,
    col: CSiftAggCol,
    from: u32,
    entry: u64,
) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let k = rows_upsert_dim_key_rs(unsafe { &mut (*p).spec }, &col);
    if k >= 0 {
        push_out(p, CSiftAggRowOut { from, at: k }, entry)
    } else {
        Ok(false)
    }
}

fn push_col_key(
    p: *mut CAggPlan,
    col: &CSiftAggCol,
    allow_insert: bool,
    entry: u64,
) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let k = rows_upsert_col_key_rs(unsafe { &mut (*p).spec }, col, allow_insert);
    if k >= 0 {
        push_out(
            p,
            CSiftAggRowOut {
                from: SAGG_OUT_KEY,
                at: k,
            },
            entry,
        )
    } else {
        Ok(false)
    }
}

fn dim_wide_ref(p: *mut CAggPlan, v: u64, entry: u64) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &mut *p };
    if ap.spec.ext.is_null() {
        return Ok(false);
    }
    let v0 = node_get(11, v, 0);
    let vatt = v0[1] as i64 as i16;
    let vno = v0[0] as u32;
    // SAFETY: `ext` is non-null.
    let x = unsafe { &mut *ap.spec.ext };
    if x.ndims == 0 || vatt <= 0 {
        return Ok(false);
    }
    let (mut d, mut drel) = (-1i32, 0u64);
    for i in 0..x.ndims {
        let cand = list_nth(p2u(ap.dim_rels), i)?;
        if (node_get(48, cand, 0)[0] & 0xFFFF) as u32 == vno {
            d = i;
            drel = cand;
            break;
        }
    }
    if d < 0 {
        return Ok(false);
    }
    let dr0 = node_get(48, drel, 0)[0];
    let ctp = node_get(48, drel, 1)[3];
    // T_IndexOnlyScan = 84 in pl_tag_code
    if ((dr0 >> 16) & 0xFF) as u32 != RELOPT_BASEREL
        || invoke::call!(sift_agg_in_target, bool_ptr_ptr, drel, v)? == 0
        || ctp == 0
        || tag_of(ctp) == 84
    {
        return Ok(false);
    }
    let rte = pg_try(116, &[dr0 & 0xFFFF, p2u(ap.root), 0, 0, 8])?[0];
    let rt0 = node_get(2, rte, 0)[0];
    if (rt0 & 0xFF) != 1 || ((rt0 >> 8) & 0xFF) as u8 != RELKIND_RELATION || ((rt0 >> 16) & 1) != 0
    {
        return Ok(false);
    }
    let typlen = pg_try(81, &[v0[2] >> 32])?[0] as i64 as i16;
    let mut is_new = false;
    let c = rows_dim_wide_ref_slot_rs(&mut x.dim[d as usize], vatt, typlen, &mut is_new);
    if c < 0 {
        return Ok(false);
    }
    if is_new {
        let tidv = make_var((dr0 & 0xFFFF) as u32, SELF_ITEM_PTR_ATTNO, TIDOID, -1, 0, 0)?;
        ap.dim_pexpr[d as usize][c as usize] = u2p(tidv);
    }
    let mut col = zero_col();
    col.typid = INT8OID;
    col.src = SAGG_SRC_DIM;
    col.dim = d;
    col.slot = c;
    add_dim_key(p, col, SAGG_OUT_DIM_HEAP, entry)
}

fn rows_out_ext(
    p: *mut CAggPlan,
    a: u64,
    b: u64,
    c: u64,
    d: i32,
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut out = [0u64; 4];
        let mut col = zero_col();
        match d {
            1 => out[0] = window_aggref(a)?,
            2 => {
                let ap = &mut *p;
                let w0 = node_get(39, a, 0);
                if b == 0 {
                    let msg =
                    b"a window has PARTITION BY, ORDER BY or a frame that is not all the rows\0";
                    let _ = invoke::call!(
                        sift_agg_arm_refused_by,
                        void_ptr_u32_ptr,
                        p2u(SIFT_AGG_ARM_TOPN.as_ptr()),
                        u64::from(AGG_REFUSE_TOPN_SHAPE),
                        p2u(msg.as_ptr())
                    )?;
                    return Ok(out);
                }
                let fnoid = w0[0] & 0xFFFF_FFFF;
                if ((w0[1] >> 32) & 1) == 0 {
                    let fnm = pg_try(69, &[fnoid])?[0];
                    let msg = pg_try(126, &[0, fnm, 0, 10])?[0];
                    let _ = invoke::call!(
                        sift_agg_arm_refused_by,
                        void_ptr_u32_ptr,
                        p2u(SIFT_AGG_ARM_TOPN.as_ptr()),
                        u64::from(AGG_REFUSE_TOPN_SHAPE),
                        msg
                    )?;
                    return Ok(out);
                }
                let ag = window_aggref(a)?;
                if !compile_agg_native_impl(p, ag)? {
                    let fnm = pg_try(69, &[fnoid])?[0];
                    let msg = pg_try(126, &[0, fnm, 0, 11])?[0];
                    let _ = invoke::call!(
                        sift_agg_arm_refused_by,
                        void_ptr_u32_ptr,
                        p2u(SIFT_AGG_ARM_TOPN.as_ptr()),
                        u64::from(AGG_REFUSE_AGGREGATE),
                        msg
                    )?;
                    return Ok(out);
                }
                let rel0 = node_get(48, p2u(ap.rel), 0);
                let relid = node_get(
                    2,
                    pg_try(116, &[rel0[0] & 0xFFFF, p2u(ap.root), 0, 0, 8])?[0],
                    0,
                )[1];
                let named = copy_object(ag)?;
                let vnos = pg_try(51, &[p2u(ap.root), ag, u64::MAX, 1])?[0];
                let desc = if !bms_is_subset(vnos, rel0[1])? {
                    invoke::call!(
                        sift_agg_deparse_planning,
                        ptr_ptr_ptr_bool,
                        p2u(ap.root),
                        ag,
                        1
                    )?
                } else {
                    let _ = pg_try(47, &[named, rel0[0] & 0xFFFF, 1, 0, 1])?;
                    pg_try(57, &[named, relid, 0, 7])?[0]
                };
                let snode = pg_try(28, &[desc, 0, 0, 0, 8])?[0];
                ap.spec.agg_desc = u2p(lappend(p2u(ap.spec.agg_desc), snode)?);
                let at = ap.spec.naggs - 1;
                out[0] = u64::from(push_out(
                    p,
                    CSiftAggRowOut {
                        from: SAGG_OUT_TOTAL,
                        at,
                    },
                    c,
                )?);
            }
            3 => {
                if invoke::call!(
                    sift_agg_score_col,
                    bool_ptr_ptr_ptr,
                    p2u(p),
                    a,
                    p2u(&raw mut col)
                )? != 0
                {
                    out[0] = u64::from(push_col_key(p, &col, true, b)?);
                }
            }
            4 => {
                let ok = dim_wide_ref(p, a, b)?
                    || (invoke::call!(
                        sift_agg_star_column,
                        bool_ptr_ptr_ptr,
                        p2u(p),
                        a,
                        p2u(&raw mut col)
                    )? != 0
                        && add_dim_key(p, col, SAGG_OUT_KEY, b)?);
                out[0] = u64::from(ok);
            }
            5 => {
                if compile_sort_key_impl(p, a, &raw mut col)? {
                    out[0] = u64::from(push_col_key(p, &col, true, b)?);
                }
            }
            6 => {
                let rel = plan_rel_impl(p)?;
                if invoke::call!(sift_agg_values_exact, bool_ptr, p2u(&raw const rel))? != 0
                    && compile_sort_key_impl(p, a, &raw mut col)?
                {
                    out[0] = u64::from(push_col_key(p, &col, false, b)?);
                }
            }
            7 => {
                out[0] = invoke::call!(
                    sift_agg_score_col,
                    bool_ptr_ptr_ptr,
                    p2u(p),
                    a,
                    p2u(&raw mut col)
                )?
            }
            8 => {
                let ap = &*p;
                out = [
                    node_get(48, p2u(ap.out), 2)[1],
                    node_get(48, p2u(ap.rel), 0)[0] & 0xFFFF,
                    u64::from(ap.rows_from_store),
                    node_get(47, p2u(ap.root), 0)[0],
                ];
            }
            9 => {
                let ap = &mut *p;
                if in_i32[0] == 0 {
                    ap.scan_tlist = core::ptr::null_mut();
                    ap.spec.out = u2p(palloc(
                        (a as i32).max(1) as usize * core::mem::size_of::<CSiftAggRowOut>(),
                    )?);
                } else if in_i32[0] == 1 {
                    out[0] = u64::from(push_out(
                        p,
                        CSiftAggRowOut {
                            from: SAGG_OUT_HEAP,
                            at: 0,
                        },
                        a,
                    )?);
                } else {
                    out[0] = p2u(ap.scan_tlist);
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

pub fn rows_window_aggs_impl(expr: u64) -> Result<u64, SiftError> {
    let host =
        PtRestHost::new(&|_, a, b, c, d, _, i| rows_out_ext(core::ptr::null_mut(), a, b, c, d, i));
    let mut out = [0u64; 2];
    run_plan_tail_entry(28, &host, &[expr], &mut out)?;
    Ok(out[0])
}

pub fn rows_outputs_impl(p: *mut CAggPlan) -> Result<bool, SiftError> {
    let _ext = PtRestHost::bind(|_, a, b, c, d, _, i| rows_out_ext(p, a, b, c, d, i));
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(29, &host, &[], &mut out)?;
    Ok(out[0] != 0)
}

// ---- Placeholder helpers ----

fn join_quals_for_oj(jt: u64, oj: u32) -> Result<u64, SiftError> {
    let t = tag_of(jt);
    if t == TAG_JOIN_EXPR {
        let j = node_get(23, jt, 0);
        if (j[0] >> 32) as u32 == oj {
            return Ok(j[3]);
        }
        let q = join_quals_for_oj(j[1], oj)?;
        return if q != 0 {
            Ok(q)
        } else {
            join_quals_for_oj(j[2], oj)
        };
    }
    if t == TAG_FROM_EXPR {
        for item in list_to_vec(node_get(24, jt, 0)[0])? {
            let q = join_quals_for_oj(item, oj)?;
            if q != 0 {
                return Ok(q);
            }
        }
    }
    Ok(0)
}

fn fact_present_expr(p: *mut CAggPlan, oj: u32) -> Result<u64, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    let r0 = node_get(48, p2u(ap.rel), 0);
    let relid = (r0[0] & 0xFFFF) as u32;
    let root = p2u(ap.root);
    let parse = node_get(47, root, 0)[0];
    let jt = node_get(1, parse, 0)[2];
    for sj in list_to_vec(node_get(47, root, 1)[3])? {
        let s0 = node_get(43, sj, 0);
        let sj_oj = s0[0] as u32;
        let sj_jt = s0[0] >> 32;
        if sj_oj == oj
            && (bms_is_member(relid as i32, s0[2])?
                || (sj_jt == 2 && bms_is_member(relid as i32, s0[1])?))
        {
            let strict = if sj_jt == 1 {
                pg_try(51, &[join_quals_for_oj(jt, sj_oj)?, 0, 0, 2])?[0]
            } else {
                0
            };
            let mut atts = bms_copy(r0[2])?;
            if (relid as i32) < list_len(strict) {
                let srel = list_nth(strict, relid as i32)?;
                let mut b = -1i32;
                loop {
                    b = bms_next_member(srel, b)?;
                    if b < 0 {
                        break;
                    }
                    if b + FIRST_LOW_INVALID_HEAP_ATTNO > 0 {
                        atts = bms_add_member(atts, b + FIRST_LOW_INVALID_HEAP_ATTNO)?;
                    }
                }
            }
            let tbl_oid = node_get(2, pg_try(116, &[u64::from(relid), root, 0, 0, 8])?[0], 0)[1];
            let mut att = 0i32;
            loop {
                att = bms_next_member(atts, att)?;
                if att <= 0 {
                    break;
                }
                let t = pg_try(80, &[tbl_oid, att as u64])?;
                let v = make_var(
                    relid,
                    att as i16,
                    t[0] as u32,
                    t[1] as i64 as i32,
                    t[2] as u32,
                    0,
                )?;
                node_set(19, v, 0, bms_make_singleton(oj as i32)?, 0);
                let mut col = zero_col();
                if crate::plan::cte::cols_api::read_of_rs(p2u(p), v, true, p2u(&raw mut col))? {
                    return Ok(v);
                }
            }
        }
    }
    Ok(0)
}

fn ph_ext(
    p: *mut CAggPlan,
    a: u64,
    b: u64,
    c: u64,
    d: i32,
    in_u64: &[u64],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match d {
        1 => out[0] = pg_try(126, &[a, b, 0, 6])?[0],
        2 => out[0] = invoke::call!(sift_agg_placeholder_is_expr, bool_ptr_ptr, a, b)?,
        3 => out[0] = node_get(47, a, 1)[3],
        4 => {
            let rte = pg_try(116, &[b, a, 0, 0, 8])?[0];
            out[0] = if (node_get(2, rte, 0)[0] & 0xFF) == 4 {
                4
            } else {
                0
            };
        }
        5 => out[0] = pg_try(116, &[a, b, 0, 0, 3])?[0],
        6 => {
            // SAFETY: `p` is valid.
            let ap = unsafe { &*p };
            let mut elem_oj = 0u32;
            let mut preserved = false;
            if !ap.elem_rel.is_null()
                && !ap.xseed.is_null()
                && unsafe { (*agg_ext_stream(ap.xseed, ap.elem_stream)).left }
            {
                let erelid = (node_get(48, p2u(ap.elem_rel), 0)[0] & 0xFFFF) as i32;
                for sj in list_to_vec(node_get(47, p2u(ap.root), 1)[3])? {
                    let s0 = node_get(43, sj, 0);
                    if (s0[0] >> 32) == 1 && bms_is_member(erelid, s0[2])? {
                        elem_oj = s0[0] as u32;
                        break;
                    }
                }
            }
            if !ap.xseed.is_null() {
                let x = unsafe { &*ap.xseed };
                for i in 0..x.ndims as usize {
                    preserved |= agg_star_preserves_dim(x.dim[i].mode);
                }
            }
            let r0 = node_get(48, p2u(ap.rel), 0);
            let erelids = if !ap.elem_rel.is_null() {
                node_get(48, p2u(ap.elem_rel), 0)[1]
            } else {
                0
            };
            out = [
                p2u(ap.root),
                (r0[0] & 0xFFFF) | (u64::from(elem_oj) << 32),
                r0[1],
                erelids | (u64::from(preserved) << 63),
            ];
        }
        7 => {
            let eval_at = pg_try(116, &[a, b, 0, 0, 3])?[0];
            out[0] = pg_try(116, &[c, eval_at, in_u64[0], 0, 4])?[0];
        }
        8 => out[0] = fact_present_expr(p, a as u32)?,
        9 => {
            // SAFETY: `p` is valid.
            let erelid = (node_get(48, unsafe { p2u((*p).elem_rel) }, 0)[0] & 0xFFFF) as u32;
            out[0] = make_var(erelid, SIFT_AGG_ELEM_PRESENT, INT8OID, -1, 0, 0)?;
        }
        10 => {
            let bj = copy_object(a)?;
            node_set(20, bj, 0, b, 0);
            out[0] = bj;
        }
        _ => {}
    }
    Ok(out)
}

fn has_phv_walk(n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if tag_of(n) == TAG_PHV {
        return Ok(true);
    }
    for k in expr_kids(n, false)? {
        if has_phv_walk(k)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn ph_below_join(n: u64) -> bool {
    n != 0 && tag_of(n) == TAG_PHV && bms_is_empty(node_get(38, n, 0)[2])
}

pub(crate) fn below_join_strip_mut(n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    if ph_below_join(n) {
        return below_join_strip_mut(node_get(38, n, 0)[0]);
    }
    let mut kids = expr_kids(n, true)?;
    for k in kids.remaining() {
        *k = below_join_strip_mut(*k)?;
    }
    expr_replace_kids(n, kids.remaining())
}

fn nonstrict_below_join_walk(n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if ph_below_join(n) {
        let pe = node_get(38, n, 0)[0];
        return Ok(invoke::call!(agg_node_null_on_null, bool_ptr, pe)? == 0);
    }
    for k in expr_kids(n, false)? {
        if nonstrict_below_join_walk(k)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn placeholder_values_impl(p: *mut CAggPlan, n: u64) -> Result<(bool, u64), SiftError> {
    if n == 0
        || p.is_null()
        || unsafe { (*p).root.is_null() }
        || node_get(47, unsafe { p2u((*p).root) }, 3)[1] == 0
        || !has_phv_walk(n)?
    {
        return Ok((true, copy_object(n)?));
    }
    let _ext = PtRestHost::bind(|_, a, b, c, d, u, _| ph_ext(p, a, b, c, d, u));
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(22, &host, &[n], &mut out)?;
    Ok((out[0] != 0, out[1]))
}

pub fn placeholder_key_impl(p: *mut CAggPlan, n: u64) -> Result<(bool, u64, bool), SiftError> {
    if n == 0
        || p.is_null()
        || unsafe { (*p).root.is_null() }
        || node_get(47, unsafe { p2u((*p).root) }, 3)[1] == 0
        || !has_phv_walk(n)?
    {
        return Ok((true, copy_object(n)?, false));
    }
    let _ext = PtRestHost::bind(|_, a, b, c, d, u, _| ph_ext(p, a, b, c, d, u));
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 3];
    run_plan_tail_entry(23, &host, &[n], &mut out)?;
    Ok((out[0] != 0, out[1], out[2] != 0))
}

// ---- Exported C-ABI entrypoints ----

pub unsafe fn sift_agg_rows_window_aggs(expr: *mut c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || rows_window_aggs_impl(p2u(expr))) })
}

pub unsafe fn sift_agg_rows_outputs(p: *mut CAggPlan) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || rows_outputs_impl(p)) }
}

pub unsafe extern "C" fn sift_agg_nulled_placeholder(
    n: *mut c_void,
    root: *mut sift_abi::HostPlannerInfo,
) -> bool {
    if n.is_null() || root.is_null() || node_get(47, p2u(root), 3)[1] == 0 {
        return false;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&|_, a, b, c, d, u, _| {
                ph_ext(core::ptr::null_mut(), a, b, c, d, u)
            });
            let mut out = [0u64; 2];
            run_plan_tail_entry(20, &host, &[p2u(n), p2u(root)], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}

pub unsafe extern "C" fn sift_agg_placeholder_below_join(n: *const c_void) -> bool {
    ph_below_join(p2u(n))
}

pub unsafe extern "C" fn sift_agg_placeholder_strip(n: *mut c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || below_join_strip_mut(p2u(n))) })
}

pub(crate) fn placeholder_unwrap_impl(root: u64, n: u64) -> Result<u64, SiftError> {
    if n == 0 || root == 0 || node_get(47, root, 3)[1] == 0 || tag_of(n) != TAG_PHV {
        return Ok(n);
    }
    let host = PtRestHost::new(&|_, a, b, c, d, u, _| ph_ext(core::ptr::null_mut(), a, b, c, d, u));
    let mut out = [0u64; 2];
    run_plan_tail_entry(21, &host, &[root, n], &mut out)?;
    Ok(out[0])
}

pub unsafe extern "C" fn sift_agg_placeholder_unwrap(
    root: *const sift_abi::HostPlannerInfo,
    n: *const c_void,
) -> *const c_void {
    if n.is_null()
        || root.is_null()
        || node_get(47, p2u(root), 3)[1] == 0
        || tag_of(p2u(n)) != TAG_PHV
    {
        return n;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(p2u(n), || placeholder_unwrap_impl(p2u(root), p2u(n))) })
}

pub unsafe extern "C" fn sift_agg_placeholder_strip_strict(n: *mut c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            if nonstrict_below_join_walk(p2u(n))? {
                Ok(0)
            } else {
                below_join_strip_mut(p2u(n))
            }
        })
    })
}

pub unsafe extern "C" fn sift_agg_placeholder_above_join(n: *mut c_void) -> *mut c_void {
    if n.is_null() {
        return n;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(p2u(n), || {
            if !has_phv_walk(p2u(n))? {
                return Ok(p2u(n));
            }
            let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
            let mut out = [0u64; 2];
            run_plan_tail_entry(24, &host, &[p2u(n)], &mut out)?;
            Ok(out[0])
        })
    })
}

pub unsafe extern "C" fn sift_agg_placeholder_values(
    p: *mut CAggPlan,
    n: *mut c_void,
    out_n: *mut *mut c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let (ok, res) = placeholder_values_impl(p, p2u(n))?;
            if !out_n.is_null() {
                *out_n = u2p(res);
            }
            Ok(ok)
        })
    }
}

pub unsafe fn sift_agg_placeholder_key(
    p: *mut CAggPlan,
    n: *mut c_void,
    out_n: *mut *mut c_void,
    unmatched: *mut bool,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let (ok, res, unm) = placeholder_key_impl(p, p2u(n))?;
            if !out_n.is_null() {
                *out_n = u2p(res);
            }
            sift_pg_base::guard::write_opt(unmatched, unm);
            Ok(ok)
        })
    }
}

pub unsafe extern "C" fn sift_agg_having_filter_push(q: *mut c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
            let mut out = [0u64; 2];
            run_plan_tail_entry(3, &host, &[p2u(q)], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}
