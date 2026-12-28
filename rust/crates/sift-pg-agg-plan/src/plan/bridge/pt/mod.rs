#![cfg(feature = "host-pg")]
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
use crate::plan::bridge::pg::{
    bms_make_singleton, copy_object, cstr_eq, expr_replace_kids, expr_type_mod_coll, lappend,
    list_make1, list_make2, list_nth_oid, make_and_qual, make_ands_explicit, make_ands_implicit,
    make_arg_list, make_bool_const, make_int4_const, make_int8_const, make_null_const,
    make_null_test, make_opclause, make_orclause, make_tlist_entry, make_var, pfree, pg_equal,
    pstrdup_bytes, tag_of,
};
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::{F_COUNT_ANY, PG_CATALOG_NAMESPACE};
use crate::plan::cte::exports::sift_agg_window_isolates_key;
use crate::plan::host::client::{node_tags, read};
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use crate::plan::join::pg::u64_p;
use crate::plan::node::datum;
use crate::plan::qual::filter::conjuncts_impl;
use crate::plan::rewrites::flat::{run_key_eq, run_one_table_fn, run_split_ties_fn};
use core::ffi::{CStr, c_char};
use core::slice;
use sift_abi::pg::{BOOLOID, INT8OID};
use sift_host::SiftError;
use sift_planner::plan_rewrites;
use sift_planner::plan_tail::{pt_date_op_kind, pt_func_name_code, pt_is_plain_count_agg};
pub type PlanExtFn<'a> =
    &'a dyn Fn(u32, u64, u64, i32, &[u64], &[i32], &mut [u8]) -> Result<[u64; 4], SiftError>;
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
    pub fn run_query_entry(
        entry: u32,
        ext_fn: PlanExtFn<'a>,
        q: *mut sift_abi::PgNode,
    ) -> Result<bool, SiftError> {
        let host = Self::new(ext_fn);
        let mut out = [0u64; 1];
        plan_rewrites::dispatch_entry(entry, &host, &[(q) as usize as u64], &mut out)?;
        Ok(out[0] != 0)
    }
}
pub type PtExtFn<'a> =
    &'a dyn Fn(u32, u64, u64, u64, i32, &[u64], &[i32]) -> Result<[u64; 4], SiftError>;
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
    let bytes = unsafe { CStr::from_ptr(u2p::<c_char>(ptr)) }.to_bytes();
    let nl = bytes.len().min(io.len() - 1).min(255);
    io[0] = nl as u8;
    io[1..1 + nl].copy_from_slice(&bytes[..nl]);
}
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
                let (tp, tm, cl) = expr_type_mod_coll(a as usize as *mut sift_abi::PgNode)?;
                out = [
                    u64::from(tp),
                    tm as u32 as u64,
                    u64::from(cl),
                    tag_of(a as usize as *mut sift_abi::PgNode),
                ];
            }
            1 => out[0] = copy_object(a as usize as *mut sift_abi::PgNode)?,
            3 => {
                let d = in_i32.first().copied().unwrap_or(0);
                let _ = throwing::increment_levels(a, c as i64 as u64, d as i64 as u64)?;
            }
            6 => out[0] = throwing::vars_at_level(a as usize as *mut sift_abi::PgNode, c as u64)?,
            15 => {
                out[0] = u64_p(throwing::strip_relabel(
                    a as usize as *mut sift_abi::PgNode,
                )?)
            }
            16 => {
                out[0] = u64_p(throwing::negate(
                    copy_object(a as usize as *mut sift_abi::PgNode)? as usize
                        as *mut sift_abi::PgNode,
                )?)
            }
            _ => {}
        },
        501 => {
            use crate::plan::bridge::ast_helpers::collect_node_tag;
            let mut acc = core::ptr::null_mut::<sift_abi::PgNode>();
            if b == 0 {
                let fl = if c != 0 {
                    QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES
                } else {
                    0
                };
                collect_node_tag(
                    a as usize as *mut sift_abi::PgNode,
                    TAG_QUERY,
                    Some(fl),
                    unsafe { &mut *(&raw mut acc).cast() },
                )?;
            } else if b == 3 {
                acc = (throwing::walk_expr_children(a as usize as *mut sift_abi::PgNode)?).cast();
            } else if b == 4 {
                let flags =
                    PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS;
                acc = (throwing::var_clause(a as usize as *mut sift_abi::PgNode, flags as u64)?)
                    .cast();
            } else if b == 1 || b == 2 {
                collect_node_tag(
                    a as usize as *mut sift_abi::PgNode,
                    if b == 1 { TAG_AGGREF } else { TAG_VAR },
                    None,
                    unsafe { &mut *(&raw mut acc).cast() },
                )?;
            }
            out[0] = u64_p(acc);
        }
        502 => match b {
            0 => {
                let fi = catalog::function_info(a)?;
                out[0] = u64::from(fi.0 != 0 && fi.1 as u32 == PG_CATALOG_NAMESPACE);
                out[1] = if fi.0 != 0 { fi.2 } else { 0 };
                put_cstr(io_u8, fi.0);
            }
            1 => out = catalog::operator_info(a)?,
            2 => {
                let o = catalog::operator_strategy(a, c as u32 as u64, 0)?;
                out[0] = o.0;
                out[1] = o.1;
            }
            3 => {
                let o = catalog::type_base(a)?;
                out[0] = o.0;
                out[1] = if o.0 != 0 { o.0 } else { a };
                out[2] = o.1;
            }
            4 => {
                let det = coll_det(a as u32)?;
                out[0] = u64::from(a != 0 && det);
                out[1] = u64::from(det);
                out[2] = u64::from(a != 0 && catalog::deterministic(a)? != 0);
            }
            6 => {
                out[2] = u64::from(agg_class(a as u32));
                out[3] = u64::from(datum::type_native(a as u32)?);
            }
            7 => {
                let o = catalog::operator_strategy(a, 0, c as u32 as u64)?;
                out[0] = o.2;
                out[1] = o.3;
            }
            10 => {
                let opc = invoke::u32_u32(sift_default_btree_opclass as *mut sift_abi::PgNode, a)?;
                out[0] = catalog::pg_try_cat_function_info_0_71(opc)?;
            }
            11 => {
                let bt_a = base_type_oid(a as u32)?;
                let bt_c = base_type_oid(c as u32)?;
                let int_pair = matches!(bt_a, 20 | 21 | 23) && matches!(bt_c, 20 | 21 | 23);
                out[0] = catalog::binary_coercible(a, c as u32 as u64)?;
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
                    set::var_nulling(v, bms_make_singleton(c)?);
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
                let co = crate::plan::host::pg::make_or_copy(13, core::ptr::null_mut())?;
                set::coalesce_type(
                    co,
                    u64::from(expr_type_mod_coll(a as usize as *mut sift_abi::PgNode)?.0),
                    0,
                );
                set::coalesce_args(co, list_make2(a, in_u64[0])?);
                out[0] = u64_p(co);
            }
            3 => {
                let oe = make_opclause(
                    in_u64[0] as u32,
                    in_u64[1] as u32,
                    a,
                    in_u64[2],
                    in_u64[3] as u32,
                )?;
                set::operator_function(oe, catalog::operator_info(in_u64[0])?[0]);
                if c == 1 {
                    set::distinct_tag(oe as usize as *mut sift_abi::PgNode);
                }
                out[0] = oe;
            }
            4 => {
                let mut al = core::ptr::null_mut::<sift_abi::PgNode>();
                for &arg in &in_u64[2..] {
                    al = lappend(al.cast(), arg)?.cast();
                }
                out[0] = throwing::make_func(in_u64[0], in_u64[1], al.cast())?;
            }
            5 => {
                let cx = crate::plan::host::pg::make_or_copy(11, core::ptr::null_mut())?;
                set::case_type(
                    cx,
                    in_u64[0],
                    (in_u64[1] & 0xFFFF_FFFF) | (((-1i32) as u32 as u64) << 32),
                );
                set::case_results(cx, 0, in_u64[2]);
                let mut args = core::ptr::null_mut::<sift_abi::PgNode>();
                let mut i = 3;
                while i + 1 < in_u64.len() {
                    let w = crate::plan::host::pg::make_or_copy(12, core::ptr::null_mut())?;
                    set::when_results(w, in_u64[i], in_u64[i + 1]);
                    set::when_location(w, (-1i64) as u64);
                    args = lappend(args.cast(), u64_p(w))?.cast();
                    i += 2;
                }
                set::case_args(cx, args.cast());
                out[0] = u64_p(cx);
            }
            6 => out[0] = make_null_test(a, c == 0, -1)?,
            7 => {
                let et = expr_type_mod_coll(a as usize as *mut sift_abi::PgNode)?.0;
                out[0] = throwing::coerce(
                    a,
                    u64::from(et),
                    in_u64[0],
                    in_i32[0] as i64 as u64,
                    u64::from(c != 0),
                )?;
            }
            _ => {}
        },
        504 if a != 0 => {
            let t = tag_of(a as usize as *mut sift_abi::PgNode);
            match b {
                0 if t == TAG_AGGREF => {
                    let a0 = nodes::aggregate(a as usize as *mut sift_abi::PgNode);
                    let a1 = nodes::aggregate_options(a as usize as *mut sift_abi::PgNode);
                    let fnoid = a0[0] as u32;
                    let argt = if a1[0] != 0 {
                        list_nth_oid(a1[0], 0)?
                    } else {
                        0
                    };
                    let fi = catalog::function_info(u64::from(fnoid))?;
                    let f = u64::from((a1[3] as u16) == 0)
                        | (u64::from(((a1[3] >> 16) & 1) == 0) << 1)
                        | (u64::from(a1[1] != 0) << 2)
                        | (u64::from(a1[2] != 0) << 3)
                        | (u64::from(((a1[3] >> 26) & 1) != 0) << 4)
                        | (u64::from(fi.0 != 0 && fi.1 as u32 == PG_CATALOG_NAMESPACE) << 5)
                        | (u64::from(a0[3] != 0) << 6)
                        | (u64::from(((a1[3] >> 25) & 1) != 0) << 7)
                        | 256;
                    out = [u64::from(fnoid) | (u64::from(argt) << 32), f, a0[3], a0[2]];
                    put_cstr(io_u8, fi.0);
                }
                1 if t == TAG_CASE_EXPR => {
                    let ce = nodes::case_expr(a as usize as *mut sift_abi::PgNode);
                    out = [1, ce[0], ce[1], ce[2]];
                }
                2 => {
                    let cw = nodes::case_when(a as usize as *mut sift_abi::PgNode);
                    out = [cw[0], cw[1], 0, 0];
                }
                6 if t == TAG_CONST => {
                    let k = nodes::constant(a as usize as *mut sift_abi::PgNode);
                    let tx = catalog::packed_bytes(k[3])?;
                    let len = tx.1 as usize;
                    out[0] = 1;
                    out[1] = len as u64;
                    if len > 0 && len <= io_u8.len() && tx.0 != 0 {
                        let src = unsafe { slice::from_raw_parts(u2p::<u8>(tx.0), len) };
                        io_u8[..len].copy_from_slice(src);
                    }
                }
                7 => {
                    if t == TAG_BOOL_EXPR {
                        let be = nodes::boolean(a as usize as *mut sift_abi::PgNode);
                        out = [be[0], be[1], 0, 0];
                    } else {
                        out[0] = 99;
                    }
                }
                8 if (c == 0 && t == TAG_RELABEL) || (c == 1 && t == TAG_COERCE_IO) => {
                    let r = if c == 1 {
                        nodes::coerce_io(a as usize as *mut sift_abi::PgNode)
                    } else {
                        nodes::relabel(a as usize as *mut sift_abi::PgNode)
                    };
                    out = [r[0], r[1], r[3], 1];
                }
                _ => {}
            }
        }
        _ => {}
    }
    Ok(out)
}
