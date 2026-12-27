//! Rust implementations of `PlanTailHost`, `plan_bridge_dispatch`, and shared
//! PG AST/Query/Plan helpers (replacing `agg_plan_pl_pg_hooks.c`,
//! `agg_plan_pl_path_build.c` builder dispatch, `agg_plan_pl_tail_{b,c}.c`
//! inspection dispatchers, and `agg_plan_pl_rewrite.c` bridge).

#![cfg(feature = "host-pg")]

use crate::plan::host::invoke;
use core::ffi::{CStr, c_char};

use sift_abi::pg::{BOOLOID, INT8OID};
use sift_host::SiftError;
use sift_planner::plan_tail::pt_date_op_kind;
use sift_planner::plan_tail::pt_func_name_code;
use sift_planner::plan_tail::pt_is_plain_count_agg;

use crate::abi::consts::{PVC_RECURSE_AGGREGATES, PVC_RECURSE_WINDOWFUNCS};

use crate::hooks::sift_default_btree_opclass;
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
use crate::plan::bridge::pg::bms_make_singleton;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::cstr_eq;
use crate::plan::bridge::pg::expr_replace_kids;
use crate::plan::bridge::pg::expr_type_mod_coll;
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::list_make1;
use crate::plan::bridge::pg::list_make2;
use crate::plan::bridge::pg::list_nth_oid;
use crate::plan::bridge::pg::make_and_qual;
use crate::plan::bridge::pg::make_ands_explicit;
use crate::plan::bridge::pg::make_ands_implicit;
use crate::plan::bridge::pg::make_arg_list;
use crate::plan::bridge::pg::make_bool_const;
use crate::plan::bridge::pg::make_int4_const;
use crate::plan::bridge::pg::make_int8_const;
use crate::plan::bridge::pg::make_null_const;
use crate::plan::bridge::pg::make_null_test;
use crate::plan::bridge::pg::make_opclause;
use crate::plan::bridge::pg::make_orclause;
use crate::plan::bridge::pg::make_tlist_entry;
use crate::plan::bridge::pg::make_var;
use crate::plan::bridge::pg::pfree;
use crate::plan::bridge::pg::pg_equal;
use crate::plan::bridge::pg::pstrdup_bytes;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::{F_COUNT_ANY, PG_CATALOG_NAMESPACE};
use crate::plan::cte::exports::sift_agg_window_isolates_key;
use crate::plan::host::client::node_tags;
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::nodes::get_query_rte;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::qual::filter::conjuncts_impl;
use crate::plan::rewrites::flat::{run_key_eq, run_one_table_fn, run_split_ties_fn};

/// Concrete callback signature for [`PlanRestHost`] extension ops.
pub type PlanExtFn<'a> =
    &'a dyn Fn(u32, u64, u64, i32, &[u64], &[i32], &mut [u8]) -> Result<[u64; 4], SiftError>;

/// Safe Rust `PlanHost` calling `pg_cb_rs` + `plan_bridge_dispatch` + dynamic `ext_fn`.
pub struct PlanRestHost<'a> {
    pub(crate) ext_fn: PlanExtFn<'a>,
}

impl core::fmt::Debug for PlanRestHost<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PlanRestHost").finish_non_exhaustive()
    }
}

impl<'a> PlanRestHost<'a> {
    #[inline]
    pub fn new(ext_fn: PlanExtFn<'a>) -> Self {
        Self { ext_fn }
    }

    #[inline]
    pub fn bind<F>(f: F) -> F
    where
        F: Fn(u32, u64, u64, i32, &[u64], &[i32], &mut [u8]) -> Result<[u64; 4], SiftError>,
    {
        f
    }

    pub fn run_query_entry(entry: u32, ext_fn: PlanExtFn<'a>, q: u64) -> Result<bool, SiftError> {
        let host = Self::new(ext_fn);
        let mut out = [0u64; 1];
        sift_planner::plan_rewrites::dispatch_entry(entry, &host, &[q], &mut out)?;
        Ok(out[0] != 0)
    }
}

/// Concrete callback signature for [`PtRestHost`] extension ops.
pub type PtExtFn<'a> =
    &'a dyn Fn(u32, u64, u64, u64, i32, &[u64], &[i32]) -> Result<[u64; 4], SiftError>;

/// Safe Rust `PlanTailHost` backed by a concrete borrowed callback so
/// `sift_cost::plan_tail` monomorphizes once instead of once per closure.
pub struct PtRestHost<'a> {
    ext_fn: PtExtFn<'a>,
}

impl core::fmt::Debug for PtRestHost<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PtRestHost").finish_non_exhaustive()
    }
}

impl<'a> PtRestHost<'a> {
    #[inline]
    pub fn new(ext_fn: PtExtFn<'a>) -> Self {
        Self { ext_fn }
    }

    #[inline]
    pub fn bind<F>(f: F) -> F
    where
        F: Fn(u32, u64, u64, u64, i32, &[u64], &[i32]) -> Result<[u64; 4], SiftError>,
    {
        f
    }
}

mod tail;
pub use crate::plan::bridge::ast_helpers::*;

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

/// Core implementation of `plan_bridge_dispatch` (`sift_planner::plan_rewrites`).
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
            use crate::plan::bridge::ast_helpers::collect_node_tag;
            let mut acc = 0u64;
            if b == 0 {
                let fl = if c != 0 {
                    QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES
                } else {
                    0
                };
                collect_node_tag(a, TAG_QUERY, Some(fl), &mut acc)?;
            } else if b == 3 {
                acc = pg_try(49, &[a, 0, 0])?[0];
            } else if b == 4 {
                let flags =
                    PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS;
                acc = pg_try(51, &[a, flags as u64, 0, 0])?[0];
            } else if b == 1 || b == 2 {
                collect_node_tag(a, if b == 1 { TAG_AGGREF } else { TAG_VAR }, None, &mut acc)?;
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
                let det = coll_det(a as u32)?;
                out[0] = u64::from(a != 0 && det);
                out[1] = u64::from(det);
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
                let opc = invoke::call!(sift_default_btree_opclass, u32_u32, a)?;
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
                let co = crate::plan::host::pg::make_or_copy(13, core::ptr::null_mut())? as u64;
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
                let cx = crate::plan::host::pg::make_or_copy(11, core::ptr::null_mut())? as u64;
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
                    let w = crate::plan::host::pg::make_or_copy(12, core::ptr::null_mut())? as u64;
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
