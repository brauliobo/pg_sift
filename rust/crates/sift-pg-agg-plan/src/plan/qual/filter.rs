//! Rust implementation of `qual` (`ql_ext_cb`, `fast_plain_btree_quals`,
//! `sift_agg_doc_present_var`, `sift_agg_index_complete`, `sift_agg_index_qual`,
//! `sift_agg_conjuncts`, `sift_agg_guarded_qual`, `sift_agg_compile_quals`),
//! replacing `src/host_pg/agg_plan_pl_qual.c`.

#![cfg(feature = "host-pg")]

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::pg::{
    BOOLOID, BTGREATER_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, DATEOID, INT2OID, INT4OID, INT8OID,
    TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_planner::plan_rewrites::dispatch_entry;

use crate::hooks::sift_store_table_operand_exact;
use crate::plan::abi::rewrite::{
    CAggPlan, MAX_TUPLE_ATTR_NUMBER, RELOPT_BASEREL, SIFT_AGG_JHELD_VATT, TAG_BOOL_EXPR,
    TAG_CASE_EXPR, TAG_CONST, TAG_OP_EXPR, TAG_VAR, zero_col,
};
use crate::plan::bridge::pg_ops::{
    bms_equal, bms_is_empty, copy_object, lappend, list_concat, list_len, list_make1, list_make2,
    list_nth, list_to_vec, make_var, run_pg, tag_of,
};
use crate::plan::bridge::pt_bridge::PlanRestHost;
use crate::plan::bridge::rewrite_host::{p2u, try_fn, u2p};
use crate::plan::cte::exports::{sift_agg_plan_column, sift_agg_plan_opfamily};
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::qual::exports::sift_agg_json_doc_att;
use crate::plan::rewrites::plan_compile::plan_rel_impl;

use crate::plan::qual::ext::{idx_var_rs, present_leaf_rs, ql_ext_dispatch};

fn run_ql(entry: u32, args: &[u64]) -> Result<u64, SiftError> {
    let host = PlanRestHost::new(ql_ext_dispatch);
    let mut out = [0u64; 1];
    dispatch_entry(entry, &host, args, &mut out)?;
    Ok(out[0])
}

pub fn index_complete_impl(p: *const CAggPlan) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    if ap.index.is_null() {
        return Ok(true);
    }
    let indpred = node_get(50, p2u(ap.index), 0)[3];
    if indpred == 0 {
        return Ok(true);
    }
    let mut cl = 0u64;
    for ri in list_to_vec(node_get(48, p2u(ap.rel), 0)[3])? {
        cl = lappend(cl, node_get(44, ri, 0)[0])?;
    }
    Ok(pg_try(116, &[indpred, cl, 0, 0, 6])?[0] != 0)
}

pub fn index_qual_impl(p: *mut CAggPlan, clause: u64) -> Result<u64, SiftError> {
    run_ql(38, &[p2u(p), clause])
}

pub fn conjuncts_impl(clause: u64) -> Result<u64, SiftError> {
    if clause == 0 {
        return Ok(0);
    }
    if tag_of(clause) != TAG_BOOL_EXPR || node_get(16, clause, 0)[0] != 0 {
        return list_make1(clause);
    }
    run_ql(39, &[clause])
}

fn fast_plain_btree_quals(p: *mut CAggPlan) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &mut *p };
    let r0 = node_get(48, p2u(ap.rel), 0);
    let relid = (r0[0] & 0xFFFF) as u32;
    let reloptkind = ((r0[0] >> 16) & 0xFF) as u32;
    let indpred = if !ap.index.is_null() {
        node_get(50, p2u(ap.index), 0)[3]
    } else {
        0
    };
    let has_pc = (node_get(47, p2u(ap.root), 4)[1] & 1) != 0;
    let hz = !ap.ops.is_null() && node_get(54, p2u(ap.ops), 0)[0] != 0;
    if !ap.xseed.is_null()
        || !ap.tests.is_null()
        || ap.in_filter
        || reloptkind != RELOPT_BASEREL
        || !hz
        || indpred != 0
        || !ap.text_quals.is_null()
        || !ap.text.is_null()
        || has_pc
        || r0[3] == 0
    {
        return Ok(false);
    }
    let (mut iqs, mut kqs, mut fqs) = (0u64, 0u64, 0u64);
    for ri in list_to_vec(r0[3])? {
        let rf = node_get(44, ri, 0);
        if (rf[1] & 1) != 0
            || !bms_is_empty(rf[2])
            || !bms_equal(rf[3], r0[1])?
            || tag_of(rf[0]) != TAG_OP_EXPR
        {
            return Ok(false);
        }
        let eo = node_get(14, rf[0], 0);
        let opno = eo[0] as u32;
        if opno >= sift_abi::pg::FIRST_NORMAL_OID || list_len(eo[3]) != 2 {
            return Ok(false);
        }
        let a0 = list_nth(eo[3], 0)?;
        let a1 = list_nth(eo[3], 1)?;
        let (v, kc, swapped) = match (tag_of(a0), tag_of(a1)) {
            (TAG_VAR, TAG_CONST) => (a0, a1, false),
            (TAG_CONST, TAG_VAR) => (a1, a0, true),
            _ => return Ok(false),
        };
        let k0 = node_get(13, kc, 0);
        let v0 = node_get(11, v, 0);
        let va = v0[1] as i64 as i32;
        let vt = (v0[2] >> 32) as u32;
        if ((k0[2] >> 32) & 1) != 0
            || (v0[0] as u32) != relid
            || (v0[2] as u32) != 0
            || va <= 0
            || va > MAX_TUPLE_ATTR_NUMBER
            || vt != k0[0] as u32
        {
            return Ok(false);
        }
        if !matches!(
            vt,
            INT2OID | INT4OID | INT8OID | BOOLOID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
        ) {
            return Ok(false);
        }
        let mut col = zero_col();
        if try_fn(
            4,
            sift_agg_plan_column as *mut c_void,
            &[p2u(p), v, 0, p2u(&raw mut col)],
        )?[0]
            == 0
            || col.jmember != 0
        {
            return Ok(false);
        }
        let fam = try_fn(
            61,
            sift_agg_plan_opfamily as *mut c_void,
            &[p2u(p), col.attno as i64 as u64],
        )?[0] as u32;
        let eff_op = if swapped {
            pg_try(70, &[u64::from(opno)])?[2] as u32
        } else {
            opno
        };
        let strat = if fam != 0 && eff_op != 0 {
            pg_try(72, &[u64::from(eff_op), u64::from(fam), 0])?[0] as i32
        } else {
            0
        };
        if !(BTLESS_STRATEGY_NUMBER..=BTGREATER_STRATEGY_NUMBER).contains(&strat) {
            return Ok(false);
        }
        if ap.is_table
            && try_fn(
                20,
                sift_store_table_operand_exact as *mut c_void,
                &[u64::from(col.typid), strat as i64 as u64, kc, 1],
            )?[0]
                == 0
        {
            return Ok(false);
        }
        let q = copy_object(rf[0])?;
        let args = if swapped {
            list_make2(copy_object(v)?, copy_object(kc)?)?
        } else {
            node_get(14, q, 0)[3]
        };
        let iv = idx_var_rs(v, col.attno - 1)?;
        let _ = pg_try(1, &[args, 0, iv, 18])?;
        node_set(22, q, 5, args, u64::from(eff_op));
        node_set(22, q, 6, pg_try(70, &[u64::from(eff_op)])?[0], 0);
        iqs = lappend(iqs, q)?;
        if !ap.index.is_null() {
            let nk = ((node_get(50, p2u(ap.index), 0)[1] >> 16) & 0xFFFF) as i32;
            if col.attno >= 1 && col.attno <= nk {
                kqs = lappend(kqs, ri)?;
            }
        }
        fqs = lappend(fqs, copy_object(rf[0])?)?;
    }
    let _ = pg_try(47, &[fqs, u64::from(relid), 1, 0, 1])?;
    ap.spec.fact_quals = u2p(fqs);
    ap.spec.marker = ptr::null_mut();
    ap.spec.vqual_ordered = false;
    ap.spec.vqual_prune_n = 0;
    ap.batch_quals = ptr::null_mut();
    ap.spec.indexqual = u2p(list_concat(p2u(ap.spec.indexqual), iqs)?);
    ap.key_quals = u2p(list_concat(p2u(ap.key_quals), kqs)?);
    Ok(true)
}

pub fn compile_quals_impl(p: *mut CAggPlan) -> Result<bool, SiftError> {
    if fast_plain_btree_quals(p)? {
        return Ok(true);
    }
    Ok(run_ql(41, &[p2u(p)])? != 0)
}

// ---- Exported C-ABI entrypoints ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_doc_present_var(
    p: *const CAggPlan,
    doc: *const c_void,
    att: *mut c_int,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            let ap = &*p;
            if (!ap.is_table && ap.colrel.is_null()) || ap.ops.is_null() {
                return Ok(0);
            }
            let jbits = node_get(54, p2u(ap.ops), 1)[2];
            let has_j = node_get(54, p2u(ap.ops), 0)[2] != 0;
            let exact_v = (jbits & 1) != 0;
            let doc_pres = ((jbits >> 1) & 1) != 0;
            let is_u = !ap.xseed.is_null() && (*ap.xseed).unnest;
            if !has_j || !doc_pres || (!exact_v && is_u) {
                return Ok(0);
            }
            let rel = plan_rel_impl(p)?;
            let mut a_out: c_int = 0;
            if try_fn(
                3,
                sift_agg_json_doc_att as *mut c_void,
                &[p2u(&raw const rel), p2u(doc), p2u(&raw mut a_out)],
            )?[0]
                == 0
            {
                return Ok(0);
            }
            let leaf = present_leaf_rs(p, a_out)?;
            if leaf < 0 {
                return Ok(0);
            }
            if !att.is_null() {
                *att = a_out;
            }
            let relid = (node_get(48, p2u(ap.rel), 0)[0] & 0xFFFF) as u32;
            make_var(
                relid,
                (SIFT_AGG_JHELD_VATT + leaf) as i16,
                INT8OID,
                -1,
                0,
                0,
            )
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_index_complete(p: *const CAggPlan) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || index_complete_impl(p)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_index_qual(p: *mut CAggPlan, clause: *mut c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || index_qual_impl(p, p2u(clause))) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_conjuncts(clause: *mut c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || conjuncts_impl(p2u(clause))) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_guarded_qual(
    root: *mut c_void,
    rel: *const c_void,
    ri: *const c_void,
) -> *mut c_void {
    if ri.is_null() {
        return ptr::null_mut();
    }
    let cl = node_get(44, p2u(ri), 0)[0];
    if tag_of(cl) != TAG_CASE_EXPR {
        return u2p(cl);
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || run_ql(40, &[p2u(root), p2u(rel), p2u(ri)])) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_compile_quals(p: *mut CAggPlan) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || compile_quals_impl(p)) }
}
