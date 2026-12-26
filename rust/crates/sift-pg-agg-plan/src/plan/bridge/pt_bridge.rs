//! Rust implementations of `sift_pt_pg_cb`, `sift_plan_bridge_cb`, and shared
//! PG AST/Query/Plan helpers (replacing `agg_plan_pl_pg_hooks.c`,
//! `agg_plan_pl_path_build.c` builder dispatch, `agg_plan_pl_tail_{b,c}.c`
//! inspection dispatchers, and `agg_plan_pl_rewrite.c` bridge).

#![cfg(feature = "host-pg")]

use core::ffi::{CStr, c_char, c_int, c_void};

use sift_abi::pg::{BOOLOID, INT8OID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_planner::plan_tail_ops::{pt_date_op_kind, pt_func_name_code, pt_is_plain_count_agg};

use crate::abi::consts::{PVC_RECURSE_AGGREGATES, PVC_RECURSE_WINDOWFUNCS};
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use crate::hooks::{sift_default_btree_opclass, sift_text_bytes_equal};
use crate::ile::call_raises::agg_rte_raises_itself;
use crate::ile::safety::{agg_query_reads_rls, agg_query_rte_has_rls, agg_query_sorts_raise};
use crate::ile::safety_pred::agg_node_nonstrict;
use crate::plan::abi::rewrite::{
    F_INT8_NUMERIC, PVC_INCLUDE_AGGREGATES, PVC_INCLUDE_PLACEHOLDERS, PVC_INCLUDE_WINDOWFUNCS,
    PVC_RECURSE_PLACEHOLDERS, QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES,
    QTW_IGNORE_RANGE_TABLE, REWRITE_TAG_AGGREF as TAG_AGGREF,
    REWRITE_TAG_BOOL_TEST as TAG_BOOL_TEST, REWRITE_TAG_CASE_EXPR as TAG_CASE_EXPR,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_QUERY as TAG_QUERY,
    REWRITE_TAG_RELABEL as TAG_RELABEL, REWRITE_TAG_VAR as TAG_VAR, TAG_BOOL_EXPR, TAG_CASE_WHEN,
    TAG_COERCE_IO, TAG_TARGET_ENTRY, TYPECACHE_EQ_OPR, TYPECACHE_HASH_PROC, TYPECACHE_LT_OPR,
    agg_class,
};
use crate::plan::bridge::pg_ops::{
    bms_make_singleton, copy_object, cstr_eq, expr_kids, expr_replace_kids, expr_type_mod_coll,
    lappend, list_make1, list_make2, list_nth_oid, make_and_qual, make_ands_explicit,
    make_ands_implicit, make_arg_list, make_bool_const, make_int4_const, make_int8_const,
    make_null_const, make_null_test, make_opclause, make_orclause, make_tlist_entry, make_var,
    pfree, pg_equal, pstrdup_bytes, query_kids, tag_of,
};
use crate::plan::bridge::rewrite_host::{p2u, try_fn, u2p};
use crate::plan::consts::{F_COUNT_ANY, PG_CATALOG_NAMESPACE};
use crate::plan::cte::exports::sift_agg_window_isolates_key;
use crate::plan::host::client::{list_q, node_tags};
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::nodes::get_query_rte;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::qual::filter::conjuncts_impl;
use crate::plan::rewrites::flat::{run_key_eq, run_one_table_fn, run_split_ties_fn};

/// Safe Rust `PlanHost` calling `sift_cte_pg_cb` + `plan_bridge_dispatch` + closure `F`.
#[derive(Debug)]
pub struct PlanRestHost<F> {
    ext_fn: F,
}

impl<F> PlanRestHost<F>
where
    F: Fn(u32, u64, u64, i32, &[u64], &[i32], &mut [u8]) -> Result<[u64; 4], SiftError>,
{
    pub fn new(ext_fn: F) -> Self {
        Self { ext_fn }
    }
}

impl<F> sift_planner::plan_rewrites::PlanHost for PlanRestHost<F>
where
    F: Fn(u32, u64, u64, i32, &[u64], &[i32], &mut [u8]) -> Result<[u64; 4], SiftError>,
{
    type Error = SiftError;

    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
        crate::plan::bridge::rewrite_host::cte_pg(op, a, b, c)
    }

    fn br(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        plan_bridge_dispatch(op, a, b, c, in_u64, in_i32, io_u8)
    }

    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        (self.ext_fn)(op, a, b, c, in_u64, in_i32, io_u8)
    }
}

/// Safe Rust `PlanTailHost` calling `pt_pg_dispatch` + closure `F`.
#[derive(Debug)]
pub struct PtRestHost<F> {
    ext_fn: F,
}

impl<F> PtRestHost<F>
where
    F: Fn(u32, u64, u64, u64, i32, &[u64], &[i32]) -> Result<[u64; 4], SiftError>,
{
    pub fn new(ext_fn: F) -> Self {
        Self { ext_fn }
    }
}

impl<F> sift_cost::plan_tail::host::PlanTailHost for PtRestHost<F>
where
    F: Fn(u32, u64, u64, u64, i32, &[u64], &[i32]) -> Result<[u64; 4], SiftError>,
{
    type Error = SiftError;

    fn pg(&self, op: u32, a: u64, b: u64, c: u64, d: i32) -> Result<[u64; 4], SiftError> {
        pt_pg_dispatch(op, a, b, c, d, &[])
    }

    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: u64,
        d: i32,
        in_u64: &[u64],
        in_i32: &[i32],
    ) -> Result<[u64; 4], SiftError> {
        (self.ext_fn)(op, a, b, c, d, in_u64, in_i32)
    }

    fn mutate_children(&self, node: u64, new_children: &[u64]) -> Result<u64, SiftError> {
        expr_replace_kids(node, new_children)
    }
}

pub use super::ast_helpers::*;

fn put_cstr(io: &mut [u8], ptr: u64) {
    if ptr == 0 || io.len() <= 1 {
        return;
    }
    // SAFETY: `ptr` is a valid NUL-terminated C string from PG.
    let bytes = unsafe { CStr::from_ptr(u2p::<c_char>(ptr)) }.to_bytes();
    let nl = bytes.len().min(io.len() - 1).min(255);
    io[0] = nl as u8;
    io[1..1 + nl].copy_from_slice(&bytes[..nl]);
}

/// Core implementation of `sift_pt_pg_cb` (`sift_cost::plan_tail`).
pub fn pt_pg_dispatch(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    d: i32,
    in_u64: &[u64],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        1 => {
            let mut n = a;
            if b == 1 || b == 4 {
                n = node_tags(u2p(n), true).4 as u64;
            } else if b == 2 || b == 3 {
                while n != 0 && tag_of(n) == TAG_RELABEL {
                    let rl = node_get(32, n, 0);
                    let arg = rl[0];
                    if b == 2 {
                        let (at, atm, _) = expr_type_mod_coll(arg)?;
                        if rl[1] as u32 != at || (rl[2] as i64 as i32) != atm {
                            break;
                        }
                    } else if b == 3 {
                        let (_, _, ac) = expr_type_mod_coll(arg)?;
                        if rl[3] as u32 != ac {
                            break;
                        }
                    }
                    n = arg;
                }
            }
            out[0] = tag_of(n);
            out[1] = n;
        }
        2 if (0..=3).contains(&d) => {
            out[0] = list_q(d as u64, u2p(a), b as i64, core::ptr::null_mut(), 0);
        }
        2 => out = pg_try(1, &[a, b, c, d as u64])?,
        3 | 4 => out = get_query_rte(op - 2, u2p(a), d as u64),
        5 => {
            out = pt_node_get(a, b, d);
        }
        6 => {
            out = pt_expr_dispatch(a, b, c, d)?;
        }
        7 => {
            let skip = d != 2 && b != 0 && a != 0 && pg_try(55, &[a, 10, 0])?[0] != 0;
            if !skip {
                let flags = (if (b & 1) != 0 { 0x10 } else { 0 })
                    | (if (b & 2) != 0 {
                        QTW_IGNORE_JOINALIASES
                    } else {
                        0
                    });
                out[0] = pg_try(49, &[a, d as u64, flags as u64])?[0];
            }
        }
        100 => {
            out[0] = pt_build_op(a, b, c, d)?;
        }
        101 => {
            pt_set_op(a, b, c, d)?;
        }
        102 => {
            out[0] = expr_replace_kids(a, in_u64)?;
        }
        _ => {}
    }
    Ok(out)
}

fn pt_node_get(a: u64, b: u64, d: i32) -> [u64; 4] {
    match d {
        0 => node_get(11, a, 0),
        1 => node_get(11, a, 1),
        2 => node_get(13, a, 0),
        3 => node_get(14, a, 0),
        4 => node_get(15, a, 0),
        5 => node_get(16, a, 0),
        6 => node_get(17, a, 0),
        7 => node_get(18, a, 0),
        8 => node_get(19, a, 0),
        9 => node_get(20, a, 0),
        10 => node_get(20, a, 1),
        11 => {
            let j = node_get(23, a, 0);
            [j[0] & 0xFFFF_FFFF, j[1], j[2], j[3]]
        }
        13 => node_get(24, a, 0),
        14 => node_get(25, a, 0),
        15 => node_get(26, a, 0),
        16 => node_get(26, a, 1),
        17 => node_get(28, a, 0),
        18 => node_get(29, a, 0),
        19 => node_get(30, a, 0),
        20 => node_get(31, a, 0),
        21 => node_get(32, a, 0),
        22 => node_get(33, a, 0),
        23 => node_get(34, a, 0),
        24 => node_get(35, a, 0),
        25 => node_get(36, a, 0),
        26 => node_get(37, a, 0),
        27 => node_get(37, a, 1),
        28 => node_get(38, a, 0),
        29 => node_get(39, a, 0),
        30 => node_get(40, a, b),
        31 => node_get(41, a, 0),
        34 => node_get(42, a, 0),
        35 => [node_get(42, a, 1)[0], 0, 0, 0],
        37 => node_get(43, a, 0),
        38 => {
            let r = node_get(44, a, 0);
            [r[0], r[1] & 1, 0, 0]
        }
        39 => [node_get(14, a, 1)[3], 0, 0, 0],
        _ => [0; 4],
    }
}

fn pt_expr_dispatch(a: u64, b: u64, c: u64, d: i32) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match d {
        0 => out[0] = u64::from(pg_equal(a, b)?),
        1 => out[0] = copy_object(a)?,
        2 => out = pg_try(68, &[a])?,
        3 => out[0] = make_ands_implicit(a)?,
        4 => out[0] = make_ands_explicit(a)?,
        5 => out[0] = make_and_qual(a, b)?,
        6 => out[0] = pg_try(34, &[a, 0, 2])?[0],
        7 => out[0] = make_orclause(a)?,
        8 => out = pg_try(34, &[a, 0, 6])?,
        9 => out[0] = pg_try(55, &[a, 0, 0])?[0],
        10 => out[0] = pg_try(55, &[a, 2, b])?[0],
        11 => out[0] = pg_try(55, &[a, 3, b])?[0],
        12 => out[0] = pg_try(55, &[a, 4, 0])?[0],
        13 => out[0] = pg_try(55, &[a, 5, 0])?[0],
        14 => out[0] = pg_try(55, &[a, 6, 0])?[0],
        15 => out[0] = u64::from(crate::ile::safety_pred::node_may_raise_impl(a as *mut _)?),
        16 => out[0] = try_fn(0, agg_node_nonstrict as *mut c_void, &[a])?[0],
        18 => out[0] = u64::from(coll_det(a as u32)?),
        19 => out[0] = ungroup_expr_impl(a, b)?,
        20 => out[0] = pg_try(57, &[a, b, 0, 0])?[0],
        21 => {
            let o = pg_try(70, &[a])?;
            out[0] = o[3];
            out[1] = o[2];
            out[2] = o[0];
        }
        22 => {
            if a != 0 {
                out[0] = pg_try(70, &[a])?[1];
                if b != 0 {
                    let o = pg_try(72, &[a, 0, b])?;
                    out[1] = o[3];
                    out[2] = o[2];
                }
            }
            if c != 0 {
                out[3] = pg_try(71, &[0, c, 0])?[2];
            }
        }
        23 => {
            let p = pg_try(84, &[1, a])?;
            if p[0] != 0 {
                out[0] = p[1];
                out[1] = p[2];
                out[2] = p[3];
            }
            out[3] = pg_try(78, &[a, 0, 0, 0, 3])?[0];
        }
        24 => {
            let ka = node_get(13, a, 0);
            let kb = node_get(13, b, 0);
            let byval = ((ka[2] >> 33) & 1) != 0;
            let len = ((ka[2] >> 40) & 0xFFFF) as u16 as i16 as i64 as u64;
            out[0] = pg_try(87, &[0, ka[3], kb[3], u64::from(byval), len])?[0];
        }
        25 => out[0] = pg_try(18, &[a, b, c])?[0],
        26 => out[0] = pg_try(51, &[a, b, c, 1])?[0],
        27 => out[0] = pg_try(51, &[a, 0, 0, 2])?[0],
        28 => {
            let _ = pg_try(47, &[a, b, c, 0, 0])?;
        }
        30 => {
            let f = (TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_HASH_PROC) as u64;
            let tc1 = pg_try(83, &[a, f, 1])?;
            let tc2 = pg_try(83, &[a, f, 0])?;
            out[0] = tc1[0];
            out[1] = tc1[1];
            out[2] = tc2[0];
            out[3] = pg_try(78, &[a, 0, 0, 0, 0])?[3];
        }
        31 => out[0] = pg_try(73, &[a, b, 0, 0, 1])?[0],
        32 => out[0] = u64::from(cstr_eq(a, b)),
        33 => {
            let fi = pg_try(69, &[a])?;
            let nm = fi[0];
            out[0] = if nm == 0 {
                0
            } else {
                // SAFETY: `get_func_name` returns a valid C string.
                pt_func_name_code(unsafe { CStr::from_ptr(u2p::<c_char>(nm)) }.to_bytes())
            };
            out[1] = fi[1];
            if nm != 0 {
                pfree(nm)?;
            }
        }
        34 => {
            out[0] = pg_try(55, &[a, 7, 0])?[0];
            out[1] = pg_try(55, &[a, 8, 0])?[0];
            out[2] = pg_try(55, &[a, 9, 0])?[0];
        }
        35 => {
            out[0] = u64::from(crate::ile::safety_pred::type_equal_image_impl(
                a as u32, b as u32,
            )?)
        }
        36 => {
            if b != 0 {
                out[0] = try_fn(1, agg_query_rte_has_rls as *mut c_void, &[a, b])?[0];
                out[2] = try_fn(0, agg_rte_raises_itself as *mut c_void, &[b])?[0];
            } else {
                out[1] = try_fn(0, agg_query_reads_rls as *mut c_void, &[a])?[0];
            }
        }
        37 => {
            if b != 0 {
                out[0] = u64::from(crate::ile::safety_pred::query_qual_may_raise_impl(
                    a as *mut _,
                    b as *mut _,
                )?);
                out[1] = u64::from(crate::ile::safety_pred::query_expr_may_raise_impl(
                    a as *mut _,
                    b as *mut _,
                )?);
            }
            out[2] = try_fn(0, agg_query_sorts_raise as *mut c_void, &[a])?[0];
        }
        38 => {
            out[0] = pg_try(
                73,
                &[a, b, c & 0xFFFF_FFFF, (c >> 32) as i16 as i64 as u64, 0],
            )?[0]
        }
        39 => {
            let _ = pg_try(41, &[a, 0, 4])?;
        }
        40 => out[0] = pg_try(41, &[a, b, 3])?[0],
        41 => {
            if b == 0 {
                out[0] = u64::from(run_one_table_fn(a)?);
            } else {
                let (ok, eqs, rest) = run_split_ties_fn(a)?;
                out[0] = u64::from(ok);
                out[1] = eqs;
                out[2] = rest;
            }
        }
        42 => {
            let (ok, inv, outv) = run_key_eq(a)?;
            out[0] = u64::from(ok);
            out[1] = inv;
            out[2] = outv;
        }
        43 => {
            out[0] = u64::from(crate::ile::keys_src::rel_scannable_impl(a as u32)?);
            out[1] = pg_try(78, &[a, 0, 0, 0, 1])?[3];
        }
        44 => out[0] = pg_try(57, &[a, b, 0, 3])?[0],
        45 => out[0] = pg_try(57, &[a, b, 0, 4])?[0],
        46 => {
            let fl = PVC_INCLUDE_AGGREGATES | PVC_INCLUDE_WINDOWFUNCS | PVC_INCLUDE_PLACEHOLDERS;
            out[0] = pg_try(51, &[a, fl as u64, 0, 0])?[0];
        }
        47 => out[0] = try_fn(15, sift_agg_window_isolates_key as *mut c_void, &[a, b, c])?[0],
        48 => out[0] = conjuncts_impl(a)?,
        49 => {
            let _ = pg_try(96, &[])?;
        }
        50 => out[0] = pt_date_op_kind(a as u32),
        51 => out[0] = u64::from(is_pg_count_agg_impl(a)?),
        52 => {
            let a0 = node_get(20, a, 0);
            let a1 = node_get(20, a, 1);
            let lvl = a1[3] as u16 as u32;
            let kind = ((a1[3] >> 32) & 0xFF) as u8;
            if pt_is_plain_count_agg(lvl, kind, a0[0] as u32, (a0[0] >> 32) as u32) {
                out[0] = 1;
                out[1] = 0;
            }
        }
        53 => out[0] = pg_try(86, &[1, a & 0xFFFF_FFFF, a >> 32, b, c])?[0],
        54 => out[0] = pg_try(86, &[0, a & 0xFFFF_FFFF, a >> 32, b])?[0],
        55 => out[0] = u64::from(has_outer_vars_impl(a, b as i32)?),
        56 => out[0] = u64::from(query_is_simple_arm_impl(a, b != 0, c != 0)),
        _ => {}
    }
    Ok(out)
}

fn pt_build_op(a: u64, b: u64, c: u64, d: i32) -> Result<u64, SiftError> {
    Ok(match d {
        0 => make_var(
            (a & 0xFFFF_FFFF) as u32,
            (a >> 32) as i16,
            (b & 0xFFFF_FFFF) as u32,
            (b >> 32) as i32,
            c as u32,
            0,
        )?,
        1 => make_int4_const(a as i32)?,
        3 => make_bool_const(a != 0, false)?,
        4 => make_null_const((a & 0xFFFF_FFFF) as u32, (a >> 32) as i32, b as u32)?,
        5 => {
            let opno = (a & 0xFFFF_FFFF) as u32;
            let oe = make_opclause(opno, BOOLOID, b, c, (a >> 32) as u32)?;
            node_set(22, oe, 6, pg_try(70, &[u64::from(opno)])?[0], 0);
            oe
        }
        6 => pg_try(28, &[a, b, 0, 0, 1])?[0],
        7 => make_null_test(b, a != 0, -1)?,
        8 => {
            let bt = pg_try(21, &[10, 0])?[0];
            node_set(22, bt, 2, b, 0);
            node_set(22, bt, 26, a, 0);
            bt
        }
        10 => {
            let ce = pg_try(21, &[13, 0])?[0];
            node_set(22, ce, 27, u64::from(INT8OID), 0);
            node_set(22, ce, 15, list_make2(a, make_int8_const(0)?)?, 0);
            ce
        }
        11 => {
            let nm = if c == 1 {
                pstrdup_bytes(format!("_a{}", b as i32).as_bytes())?
            } else {
                0
            };
            make_tlist_entry(a, b as i16, nm, false)?
        }
        12 => {
            let sl = pg_try(21, &[19, 0])?[0];
            node_set(16, sl, 0, a, 0);
            node_set(16, sl, 1, c, b);
            node_set(16, sl, 2, (-1i64) as u64, 0);
            sl
        }
        17 => case_when_impl(a, b)?,
        21 => {
            let fid = if a == 1 { F_INT8_NUMERIC } else { a as u32 };
            pg_try(28, &[u64::from(fid), b, list_make1(c)?, 0, 0])?[0]
        }
        23 => pg_try(43, &[a, b, c, (-1i64) as u64, 1])?[0],
        31 => make_simple_agg(F_COUNT_ANY, b as u32, a, c, false)?,
        33 => {
            let sumfn = pg_try(77, &[p2u(b"sum\0".as_ptr()), b])?[0] as u32;
            make_simple_agg(sumfn, b as u32, a, c, false)?
        }
        _ => 0,
    })
}

fn pt_set_op(a: u64, b: u64, c: u64, d: i32) -> Result<(), SiftError> {
    match d {
        0 => node_set(1, a, 0, b, 0),
        1 => node_set(1, a, 1, b, 0),
        2 => node_set(1, a, 2, b, 0),
        3 => node_set(1, a, 3, b, 0),
        5 => node_set(1, a, 4, b, 0),
        6 => {
            if b == 2 {
                node_set(1, a, 5, 1, c);
            } else if b == 4 {
                node_set(1, a, 5, 2, c);
            }
        }
        7 => node_set(1, a, 6, b, 0),
        8 => {
            if (b >> 32) == 1 {
                node_set(16, a, 0, if (b & 0xFF) == 2 { 2 } else { 0 }, 0);
                let sub = node_get(19, a, 0)[2];
                node_set(16, a, 1, sub, c);
            } else if b <= 5 {
                if b == 0 || b == 2 {
                    node_set(16, a, 0, b, 0);
                }
                node_set(16, a, 2, c, 0);
            } else {
                node_set(16, a, 1, b, c);
            }
        }
        9 => node_set(17, a, 0, b, 0),
        11 => node_set(15, a, 1, b, 0),
        12 => node_set(15, a, 2, b, 0),
        14 => node_set(18, a, 0, b, 0),
        15 => {
            if c == 1 {
                node_set(18, a, 2, (-1i64) as u64, (-1i64) as u64);
            } else {
                node_set(18, a, 1, make_arg_list(b)?, 0);
            }
        }
        16 => node_set(19, a, 0, b, 0),
        17 => node_set(19, a, 1, b, c),
        18 => node_set(20, a, 0, 0, 0),
        19 => node_set(21, a, if c == 1 { 0 } else { 2 }, b, 0),
        20 => node_set(21, a, 3, b, c),
        21 => {
            let t = tag_of(a);
            if t == TAG_TARGET_ENTRY {
                node_set(22, a, 0, b, 0);
            } else if t == TAG_BOOL_TEST {
                node_set(22, a, 2, b, 0);
            } else if t == TAG_CASE_EXPR {
                node_set(22, a, 3, b, c);
            } else if t == TAG_CASE_WHEN {
                node_set(22, a, 4, b, c);
            }
        }
        23 => node_set(22, a, 5, b, 0),
        _ => {}
    }
    Ok(())
}

/// Core implementation of `sift_plan_bridge_cb` (`sift_planner::plan_rewrites`).
#[allow(clippy::too_many_arguments)]
pub fn plan_bridge_dispatch(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        500 => match b {
            0 => {
                let (tp, tm, cl) = expr_type_mod_coll(a)?;
                out = [u64::from(tp), tm as u32 as u64, u64::from(cl), tag_of(a)];
            }
            1 => out[0] = copy_object(a)?,
            3 => {
                let d = in_i32.first().copied().unwrap_or(0);
                let _ = pg_try(47, &[a, c as i64 as u64, d as i64 as u64, 0, 0])?;
            }
            6 => out[0] = pg_try(55, &[a, 2, c as u64])?[0],
            15 => out[0] = pg_try(41, &[a, 0, 5])?[0],
            16 => out[0] = pg_try(41, &[copy_object(a)?, 0, 2])?[0],
            _ => {}
        },
        501 => {
            fn walk_collect(n: u64, m: u64, acc: &mut u64) -> Result<(), SiftError> {
                if n == 0 {
                    return Ok(());
                }
                let _ = pg_try(96, &[])?;
                if pg_try(55, &[n, 10, 0])?[0] != 0 {
                    return Ok(());
                }
                let t = tag_of(n);
                if (m == 0 && t == TAG_QUERY)
                    || (m == 1 && t == TAG_AGGREF)
                    || (m == 2 && t == TAG_VAR)
                {
                    *acc = lappend(*acc, n)?;
                    return Ok(());
                }
                for k in expr_kids(n, false)? {
                    walk_collect(k, m, acc)?;
                }
                Ok(())
            }
            let mut acc = 0u64;
            if b == 0 {
                let fl = if c != 0 {
                    QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES
                } else {
                    0
                };
                for k in query_kids(a, false, fl)? {
                    walk_collect(k, 0, &mut acc)?;
                }
            } else if b == 3 {
                acc = pg_try(49, &[a, 0, 0])?[0];
            } else if b == 4 {
                let flags =
                    PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS;
                acc = pg_try(51, &[a, flags as u64, 0, 0])?[0];
            } else {
                walk_collect(a, b, &mut acc)?;
            }
            out[0] = acc;
        }
        502 => match b {
            0 => {
                let fi = pg_try(69, &[a])?;
                out[0] = u64::from(fi[0] != 0 && fi[1] as u32 == PG_CATALOG_NAMESPACE);
                out[1] = if fi[0] != 0 { fi[2] } else { 0 };
                put_cstr(io_u8, fi[0]);
            }
            1 => out = pg_try(70, &[a])?,
            2 => {
                let o = pg_try(72, &[a, c as u32 as u64, 0])?;
                out[0] = o[0];
                out[1] = o[1];
            }
            3 => {
                let o = pg_try(78, &[a, 0, 0, 0, 0])?;
                out[0] = o[0];
                out[1] = if o[0] != 0 { o[0] } else { a };
                out[2] = o[1];
            }
            4 => {
                out[0] = try_fn(5, sift_text_bytes_equal as *mut c_void, &[a])?[0];
                out[1] = u64::from(coll_det(a as u32)?);
                out[2] = u64::from(a != 0 && pg_try(78, &[0, 0, 0, a, 1])?[2] != 0);
            }
            6 => {
                out[2] = u64::from(agg_class(a as u32));
                out[3] = u64::from(crate::plan::node::datum::type_native(a as u32)?);
            }
            7 => {
                let o = pg_try(72, &[a, 0, c as u32 as u64])?;
                out[0] = o[2];
                out[1] = o[3];
            }
            10 => {
                let opc = try_fn(60, sift_default_btree_opclass as *mut c_void, &[a])?[0];
                out[0] = pg_try(71, &[0, 0, opc])?[3];
            }
            11 => {
                let bt_a = base_type_oid(a as u32)?;
                let bt_c = base_type_oid(c as u32)?;
                let int_pair = matches!(bt_a, 20 | 21 | 23) && matches!(bt_c, 20 | 21 | 23);
                out[0] = pg_try(73, &[a, c as u32 as u64, 0, 0, 2])?[0];
                out[1] = u64::from(int_pair);
            }
            _ => {}
        },
        503 => match b {
            0 => {
                let v = make_var(
                    in_i32[0] as u32,
                    in_i32[1] as i16,
                    in_u64[0] as u32,
                    in_i32[2],
                    in_u64[1] as u32,
                    in_i32[3] as u32,
                )?;
                if c > 0 {
                    node_set(19, v, 0, bms_make_singleton(c)?, 0);
                }
                out[0] = v;
            }
            1 => {
                out[0] = match c {
                    0 => make_int4_const(a as i32)?,
                    1 => make_int8_const(a as i64)?,
                    2 => make_bool_const(a != 0, false)?,
                    _ => make_null_const(in_u64[0] as u32, in_i32[0], in_u64[1] as u32)?,
                };
            }
            2 => {
                let co = pg_try(21, &[13, 0])?[0];
                node_set(22, co, 27, u64::from(expr_type_mod_coll(a)?.0), 0);
                node_set(22, co, 15, list_make2(a, in_u64[0])?, 0);
                out[0] = co;
            }
            3 => {
                let oe = make_opclause(
                    in_u64[0] as u32,
                    in_u64[1] as u32,
                    a,
                    in_u64[2],
                    in_u64[3] as u32,
                )?;
                node_set(22, oe, 6, pg_try(70, &[in_u64[0]])?[0], 0);
                if c == 1 {
                    node_set(22, oe, 7, 0, 0);
                }
                out[0] = oe;
            }
            4 => {
                let mut al = 0u64;
                for &arg in &in_u64[2..] {
                    al = lappend(al, arg)?;
                }
                out[0] = pg_try(28, &[in_u64[0], in_u64[1], al, 0, 0])?[0];
            }
            5 => {
                let cx = pg_try(21, &[11, 0])?[0];
                node_set(
                    22,
                    cx,
                    22,
                    in_u64[0],
                    (in_u64[1] & 0xFFFF_FFFF) | (((-1i32) as u32 as u64) << 32),
                );
                node_set(22, cx, 3, 0, in_u64[2]);
                let mut args = 0u64;
                let mut i = 3;
                while i + 1 < in_u64.len() {
                    let w = pg_try(21, &[12, 0])?[0];
                    node_set(22, w, 4, in_u64[i], in_u64[i + 1]);
                    node_set(22, w, 24, (-1i64) as u64, 0);
                    args = lappend(args, w)?;
                    i += 2;
                }
                node_set(22, cx, 23, args, 0);
                out[0] = cx;
            }
            6 => out[0] = make_null_test(a, c == 0, -1)?,
            7 => {
                let et = expr_type_mod_coll(a)?.0;
                out[0] = pg_try(
                    43,
                    &[
                        a,
                        u64::from(et),
                        in_u64[0],
                        in_i32[0] as i64 as u64,
                        u64::from(c != 0),
                    ],
                )?[0];
            }
            _ => {}
        },
        504 if a != 0 => {
            let t = tag_of(a);
            match b {
                0 if t == TAG_AGGREF => {
                    let a0 = node_get(20, a, 0);
                    let a1 = node_get(20, a, 1);
                    let fnoid = a0[0] as u32;
                    let argt = if a1[0] != 0 {
                        list_nth_oid(a1[0], 0)?
                    } else {
                        0
                    };
                    let fi = pg_try(69, &[u64::from(fnoid)])?;
                    let f = u64::from((a1[3] as u16) == 0)
                        | (u64::from(((a1[3] >> 16) & 1) == 0) << 1)
                        | (u64::from(a1[1] != 0) << 2)
                        | (u64::from(a1[2] != 0) << 3)
                        | (u64::from(((a1[3] >> 26) & 1) != 0) << 4)
                        | (u64::from(fi[0] != 0 && fi[1] as u32 == PG_CATALOG_NAMESPACE) << 5)
                        | (u64::from(a0[3] != 0) << 6)
                        | (u64::from(((a1[3] >> 25) & 1) != 0) << 7)
                        | 256;
                    out = [u64::from(fnoid) | (u64::from(argt) << 32), f, a0[3], a0[2]];
                    put_cstr(io_u8, fi[0]);
                }
                1 if t == TAG_CASE_EXPR => {
                    let ce = node_get(33, a, 0);
                    out = [1, ce[0], ce[1], ce[2]];
                }
                2 => {
                    let cw = node_get(34, a, 0);
                    out = [cw[0], cw[1], 0, 0];
                }
                6 if t == TAG_CONST => {
                    let k = node_get(13, a, 0);
                    let tx = pg_try(91, &[k[3]])?;
                    let len = tx[1] as usize;
                    out[0] = 1;
                    out[1] = len as u64;
                    if len > 0 && len <= io_u8.len() && tx[0] != 0 {
                        // SAFETY: `DatumGetTextPP` returned `len` valid bytes.
                        let src = unsafe { core::slice::from_raw_parts(u2p::<u8>(tx[0]), len) };
                        io_u8[..len].copy_from_slice(src);
                    }
                }
                7 => {
                    if t == TAG_BOOL_EXPR {
                        let be = node_get(16, a, 0);
                        out = [be[0], be[1], 0, 0];
                    } else {
                        out[0] = 99;
                    }
                }
                8 if (c == 0 && t == TAG_RELABEL) || (c == 1 && t == TAG_COERCE_IO) => {
                    let r = node_get(32, a, u64::from(c == 1));
                    out = [r[0], r[1], r[3], 1];
                }
                _ => {}
            }
        }
        _ => {}
    }
    Ok(out)
}

// ---- Exported C-ABI symbols ----

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_pt_pg_cb(
    _ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    d: c_int,
    in_u64: *const u64,
    n_u64: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `in_u64`/`n_u64` and `out` (4 u64s).
        let ins = unsafe { opt_slice(in_u64, n_u64.max(0) as usize) };
        let res = pt_pg_dispatch(op, a, b, c, d, ins)?;
        if !out.is_null() {
            // SAFETY: caller provides writable 4-element `out`.
            unsafe { core::ptr::copy_nonoverlapping(res.as_ptr(), out, 4) };
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_plan_bridge_cb(
    _ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: c_int,
    in_u64: *const u64,
    n_u64: c_int,
    in_i32: *const i32,
    n_i32: c_int,
    io_u8: *mut u8,
    n_u8: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid slices matching lengths.
        let res = plan_bridge_dispatch(
            op,
            a,
            b,
            c,
            unsafe { opt_slice(in_u64, n_u64.max(0) as usize) },
            unsafe { opt_slice(in_i32, n_i32.max(0) as usize) },
            unsafe { opt_slice_mut(io_u8, n_u8.max(0) as usize) },
        )?;
        if !out.is_null() {
            // SAFETY: caller provides writable 4-element `out`.
            unsafe { core::ptr::copy_nonoverlapping(res.as_ptr(), out, 4) };
        }
        Ok(())
    })
}
