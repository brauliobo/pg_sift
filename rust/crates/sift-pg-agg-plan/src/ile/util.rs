use super::native;
use crate::abi::consts::UPPERREL_GROUP_AGG;
use crate::hooks::pg_fields;
use crate::hooks::{
    sift_agg_forced, sift_rs_hash_combine64, sift_rs_live_outer_flags, sift_rs_store_attno,
};
use crate::hooks::{
    sift_rs_gj_bits_close, sift_rs_gj_bits_drop_mem, sift_rs_gj_bits_get, sift_rs_gj_bits_open,
    sift_rs_gj_bits_set,
};
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_BITMAPSET, TAG_BITSTRING, TAG_BOOLEAN, TAG_BOOLEXPR, TAG_COERCE_VIA_IO, TAG_CONST,
    TAG_FLOAT, TAG_FUNCEXPR, TAG_INTEGER, TAG_INTLIST, TAG_LIST, TAG_NEXT_VALUE_EXPR, TAG_OIDLIST,
    TAG_OPEXPR, TAG_PARAM, TAG_PART_PRUNE_INFO, TAG_PART_PRUNE_STEP_COMBINE,
    TAG_PART_PRUNE_STEP_OP, TAG_PART_REL_PRUNE_INFO, TAG_SQL_VALUE_FUNC, TAG_STRING, TAG_VAR,
    TAG_XIDLIST, children_of, expr_type, list_len, list_nth, mcxt_switch, node_tag, pg_alloc_in,
    pg_free, u64_ptr,
};
use crate::ile_pg_entry;
use core::ffi::{c_char, c_int};
use core::mem;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::PgList;
use sift_abi::handles::{Path, SiftAggSource, SiftAggVexpr, SiftCardStatsView};
use sift_host::SiftError;
use sift_pg_agg_abi::core_misc::sift_agg_force;
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;
use sift_pg_base::guard;
use sift_pg_base::host_result;
use sift_pg_core::sys::crt::host_cb as native_ast;
const CSTRINGOID: u32 = 2275;
#[repr(C)]
struct CSiftGjBits {
    own: *mut sift_abi::PgNode,
    rs: *mut sift_abi::PgNode,
}
pub unsafe extern "C" fn sift_gj_bits_open(cx: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    unsafe {
        ile_pg_entry!(ptr::null_mut(), {
            let old = mcxt_switch(cx.cast())?;
            let res = (|| -> Result<*mut sift_abi::PgNode, SiftError> {
                let b = pg_alloc_in(ptr::null_mut(), mem::size_of::<CSiftGjBits>(), true)?
                    .cast::<CSiftGjBits>();
                let mut rs = ptr::null_mut();
                (host_result!(sift_rs_gj_bits_open(&mut rs)))?;
                let own = native::owned_ptr(
                    cx,
                    rs as *mut _,
                    (sift_rs_gj_bits_drop_mem as *const ()).cast_mut().cast(),
                    0,
                )?;
                (*b).rs = rs.cast();
                (*b).own = own;
                Ok(b.cast())
            })();
            let _ = mcxt_switch(old);
            res
        })
    }
}
pub unsafe extern "C" fn sift_gj_bits_get(b: *mut sift_abi::PgNode, ord: u64) -> bool {
    unsafe {
        ile_pg_entry!(false, {
            let rs = (*b.cast::<CSiftGjBits>()).rs;
            guard::host_out(false, |output, eb| {
                sift_rs_gj_bits_get(rs.cast(), ord, output, eb)
            })
        })
    }
}
pub unsafe extern "C" fn sift_gj_bits_set(b: *mut sift_abi::PgNode, ord: u64) {
    unsafe {
        ile_pg_entry!((), {
            let rs = (*b.cast::<CSiftGjBits>()).rs;
            host_result!(sift_rs_gj_bits_set(rs.cast(), ord))
        })
    }
}
pub unsafe extern "C" fn sift_gj_bits_close(b: *mut sift_abi::PgNode) {
    unsafe {
        ile_pg_entry!((), {
            let (own, rs) = {
                let gb = &*b.cast::<CSiftGjBits>();
                (gb.own, gb.rs)
            };
            if !own.is_null() {
                leaf::disown(own)?;
            }
            sift_rs_gj_bits_close(rs.cast());
            pg_free(b)
        })
    }
}
/* ---- Settings, pricing (PG 17 disable_cost preserved), & live hooks ---- */
pub(crate) fn force_price_impl(p: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let w = native::path_cost_raw(p as *mut _)?;
    let sc = f64::from_bits(w[0]);
    let tc = f64::from_bits(w[1]);
    let rs = f64::from_bits(w[2]);
    let rt = f64::from_bits(w[3]);
    let pg17 = w[4] != 0;
    let (ns, nt) = if pg17 && sift_agg_force.load(Ordering::Relaxed) {
        (
            (sc - rs) + sift_agg_forced(rs),
            (tc - rt) + sift_agg_forced(rt),
        )
    } else {
        (sift_agg_forced(sc), sift_agg_forced(tc))
    };
    leaf::path_cost(p, ns, nt)?;
    Ok(())
}
pub unsafe extern "C" fn sift_agg_force_price(p: *mut Path) {
    ile_pg_entry!((), { force_price_impl(p.cast()) })
}
pub unsafe fn sift_agg_live_upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    stage: c_int,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut sift_abi::PgNode,
) {
    if crate::hooks::sift_store_ops_count() == 0 {
        return;
    }
    ile_pg_entry!((), {
        native::hooks(
            0,
            root as *mut _,
            stage as i64 as u64,
            input_rel as *mut _,
            output_rel.cast(),
            extra as *mut _,
        )?;
        Ok(())
    })
}
pub unsafe fn sift_agg_live_outer_paths(
    root: *mut sift_abi::HostPlannerInfo,
    stage: c_int,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut sift_abi::PgNode,
) {
    ile_pg_entry!((), {
        let has_ops = native::store_bool(0, 0, 0)?;
        let has_ext = native::store_bool(1, 0, 0)?;
        let fl = sift_rs_live_outer_flags(has_ops, has_ext, stage == UPPERREL_GROUP_AGG);
        if (fl & 1) != 0 {
            let _ = crate::plan::rewrites::plan_paths::subquery_scope_upper_paths(
                root.cast(),
                input_rel.cast(),
                output_rel.cast(),
                extra,
            );
            native::hooks(
                1,
                root as *mut _,
                stage as i64 as u64,
                input_rel as *mut _,
                output_rel.cast(),
                extra as *mut _,
            )?;
        }
        if (fl & 2) != 0 {
            native::hooks(
                2,
                root as *mut _,
                input_rel,
                output_rel as *mut _,
                extra,
                ptr::null_mut(),
            )?;
        }
        Ok(())
    })
}
/* ---- Store dispatch ---- */
#[inline]
pub fn store_ops_for_oid(relid: u32, is_table: bool) -> Result<*mut sift_abi::PgNode, SiftError> {
    native::store_ptr(2, u64::from(relid), u64::from(is_table))
}
#[inline]
pub fn store_order_ops(relid: u32, is_table: bool) -> Result<*mut sift_abi::PgNode, SiftError> {
    native::store_ptr(3, u64::from(relid), u64::from(is_table))
}
pub(crate) fn rel_owned_impl(relid: u32, is_table: bool) -> Result<bool, SiftError> {
    Ok(!store_ops_for_oid(relid, is_table)?.is_null())
}
pub unsafe extern "C" fn sift_agg_rel_owned(relid: u32, is_table: bool) -> bool {
    ile_pg_entry!(false, { rel_owned_impl(relid, is_table) })
}
pub(crate) fn rel_ordered_impl(relid: u32, is_table: bool) -> Result<bool, SiftError> {
    Ok(!store_order_ops(relid, is_table)?.is_null())
}
pub unsafe extern "C" fn sift_agg_rel_ordered(relid: u32, is_table: bool) -> bool {
    ile_pg_entry!(false, { rel_ordered_impl(relid, is_table) })
}
pub unsafe extern "C" fn sift_agg_input_holds(
    inp: *const SiftAggInputC,
    att: c_int,
    cls: u32,
) -> bool {
    unsafe {
        ile_pg_entry!(false, {
            let i = &*inp;
            let ops = store_ops_for_oid(i.indexoid, i.is_table)?;
            if ops.is_null() {
                return Ok(false);
            }
            let satt = sift_rs_store_attno(i.part_att, i.nkeys, att);
            native::store_stats_bool(
                0,
                ops,
                u64::from(i.indexoid),
                u64::from(i.is_table),
                satt as i64 as u64,
                u64::from(cls),
                0,
            )
        })
    }
}
pub(crate) fn rel_sorted_by_impl(
    relid: u32,
    is_table: bool,
    atts: *const c_int,
    n: c_int,
) -> Result<bool, SiftError> {
    let ord = store_order_ops(relid, is_table)?;
    if ord.is_null() {
        return Ok(false);
    }
    native::store_stats_bool(
        1,
        ord,
        u64::from(relid),
        u64::from(is_table),
        atts.cast_mut().cast::<sift_abi::PgNode>(),
        n as i64 as u64,
        0,
    )
}
pub unsafe extern "C" fn sift_agg_rel_sorted_by(
    relid: u32,
    is_table: bool,
    atts: *const c_int,
    n: c_int,
) -> bool {
    ile_pg_entry!(false, { rel_sorted_by_impl(relid, is_table, atts, n) })
}
pub(crate) fn rel_card_view_impl(
    reloid: u32,
    is_table: bool,
) -> Result<*const SiftCardStatsView, SiftError> {
    let ops = store_ops_for_oid(reloid, is_table)?;
    if ops.is_null() {
        return Ok(ptr::null());
    }
    Ok(
        native::store_stats_ptr(2, ops, u64::from(reloid), u64::from(is_table), 0, 0, 0)?
            .cast_const()
            .cast(),
    )
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rel_card_view(
    reloid: u32,
    is_table: bool,
) -> *const SiftCardStatsView {
    ile_pg_entry!(ptr::null(), { rel_card_view_impl(reloid, is_table) })
}
pub(crate) fn rel_card_leaf_impl(indexoid: u32, col: i32) -> Result<i32, SiftError> {
    let ops = store_ops_for_oid(indexoid, false)?;
    if ops.is_null() {
        return Ok(-1);
    }
    Ok(native::store_stats(3, ops, u64::from(indexoid), col as i64 as u64, 0, 0, 0)? as i64 as i32)
}
pub unsafe extern "C" fn sift_agg_rel_card_leaf(indexoid: u32, col: c_int) -> c_int {
    ile_pg_entry!(-1, { rel_card_leaf_impl(indexoid, col) })
}
pub unsafe extern "C" fn sift_agg_rel_row_frac(relid: u32) -> f64 {
    ile_pg_entry!(0.0, {
        let ops = store_ops_for_oid(relid, true)?;
        if ops.is_null() {
            return Ok(0.0);
        }
        native::store_stats_f64(4, ops, u64::from(relid), 1, 0, 0, 0)
    })
}
pub unsafe fn sift_agg_index_addr_frac(indexoid: u32) -> Result<f64, sift_host::SiftError> {
    {
        let ops = store_ops_for_oid(indexoid, false)?;
        if ops.is_null() {
            return Ok(0.0);
        }
        native::store_stats_f64(4, ops, u64::from(indexoid), 0, 1, 0, 0)
    }
}
pub unsafe extern "C" fn sift_agg_rel_open(
    estate: *mut sift_abi::PgExecutorState,
    inp: *const SiftAggInputC,
    quals: *const SiftAggVexpr,
    sorted: bool,
) -> *mut SiftAggSource {
    ile_pg_entry!(ptr::null_mut(), {
        let i = unsafe { &*inp };
        Ok(native::store_stats_ptr(
            5,
            u64::from(i.indexoid),
            u64::from(i.is_table),
            estate,
            inp.cast_mut().cast::<sift_abi::PgNode>(),
            quals.cast_mut(),
            u64::from(sorted),
        )?
        .cast())
    })
}
pub fn rel_par_ok_impl(relid: u32, is_table: bool) -> Result<bool, SiftError> {
    let ops = store_ops_for_oid(relid, is_table)?;
    if ops.is_null() {
        return Ok(false);
    }
    native::store_stats_bool(6, ops, 0, 0, 0, 0, 0)
}
pub fn rel_par_plan_impl(
    estate: *mut sift_abi::PgExecutorState,
    inp: *const SiftAggInputC,
    out: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let i = unsafe { &*inp };
    let ops = store_ops_for_oid(i.indexoid, i.is_table)?;
    if ops.is_null() || !native::store_stats_bool(6, ops, 0, 0, 0, 0, 0)? {
        return Err(SiftError::invariant(format!(
            "relation {} has no parallel source planner",
            i.indexoid
        )));
    }
    native::store_stats(
        7,
        ops,
        estate,
        inp.cast_mut().cast::<sift_abi::PgNode>(),
        out,
        0,
        0,
    )?;
    Ok(())
}
/* ---- node_hash & list_hash ---- */
pub fn node_hash_impl(n: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    let tag = node_tag(n)?;
    let mut h = tag as u64;
    match tag {
        TAG_CONST => {
            let w = native::const_info_raw(n as *mut _)?;
            h = sift_rs_hash_combine64(h, w[0]);
            if w[1] == 0 {
                h = sift_rs_hash_combine64(h, w[2]);
            }
            Ok(h)
        }
        TAG_PARAM => {
            let pv = native_ast::param(n.cast());
            let kind = pv & 0xff;
            let id = ((pv >> 8) & 0xffff) as i16 as i64 as u64;
            Ok(sift_rs_hash_combine64(sift_rs_hash_combine64(h, kind), id))
        }
        TAG_VAR => {
            let vv = pg_fields::var_info(n.cast());
            let varno = vv & 0xffff;
            let attno = ((vv >> 16) & 0xffff) as i16 as i64 as u64;
            Ok(sift_rs_hash_combine64(
                sift_rs_hash_combine64(h, varno),
                attno,
            ))
        }
        TAG_STRING => {
            let sh = leaf::string_hash(n)?;
            Ok(sift_rs_hash_combine64(h, sh))
        }
        TAG_OPEXPR | TAG_FUNCEXPR | TAG_BOOLEXPR => {
            let (head, args) = match tag {
                TAG_OPEXPR => (
                    pg_fields::operator(n as *const _),
                    pg_fields::op_args(n as *const _).cast::<sift_abi::PgNode>(),
                ),
                TAG_FUNCEXPR => (
                    pg_fields::function(n as *const _),
                    pg_fields::func_args(n as *const _),
                ),
                _ => (
                    native_ast::bool_kind(n as *const _),
                    native_ast::bool_args(n as *const _) as usize as *mut sift_abi::PgNode,
                ),
            };
            let head = head & 0xffff_ffff;
            let args = args;
            Ok(sift_rs_hash_combine64(
                sift_rs_hash_combine64(h, head),
                node_hash_impl(args)?,
            ))
        }
        TAG_LIST => Ok(sift_rs_hash_combine64(h, list_hash_impl(n.cast())?)),
        _ => Ok(h),
    }
}
pub fn list_hash_impl(l: *const PgList) -> Result<u64, SiftError> {
    let n = list_len(l.cast())?;
    let mut h = n as u64;
    for i in 0..n {
        let item = list_nth(l.cast(), i)?;
        h = sift_rs_hash_combine64(h, node_hash_impl(item)?);
    }
    Ok(h)
}
/* ---- jsonb/jsonpath literal leaves ---- */
pub unsafe extern "C" fn jsonb_lit(v: *const sift_abi::PgNode, lit: *mut sift_abi::PgNode) -> bool {
    ile_pg_entry!(false, {
        native::json_literal_bool(v as *mut _, lit as *mut _)
    })
}
pub unsafe extern "C" fn jsonpath_lit(
    v: *mut sift_abi::PgNode,
    vars: *const sift_abi::PgNode,
    lit: *mut sift_abi::PgNode,
) -> bool {
    ile_pg_entry!(false, {
        native::json_value_bool(v as *mut _, vars.cast_mut(), lit as *mut _)
    })
}
pub unsafe extern "C" fn jsonpath_key(v: *mut sift_abi::PgNode) -> *mut c_char {
    ile_pg_entry!(ptr::null_mut(), {
        Ok(native::json_key_ptr(v as *mut _)?.cast::<c_char>())
    })
}
pub unsafe extern "C" fn jsonpath_vars(
    vars: *mut sift_abi::PgNode,
    ok: *mut bool,
) -> *const sift_abi::PgNode {
    ile_pg_entry!(ptr::null(), {
        let w = native::json_vars_raw(vars as *mut _)?;
        unsafe { *ok = w[0] != 0 };
        Ok(u64_ptr::<sift_abi::PgNode>(w[1]).cast_const().cast())
    })
}
/* ---- session_dependent & packed_has_volatile ---- */
fn session_value_walk(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    match node_tag(n)? {
        TAG_SQL_VALUE_FUNC | TAG_NEXT_VALUE_EXPR => return Ok(true),
        TAG_COERCE_VIA_IO => {
            let w = native::coercion_raw(n as *mut _)?;
            let arg_t = expr_type(u64_ptr(w[0]))?;
            if !native::guc_bool(0, u64::from(arg_t))?
                || !native::guc_bool(1, w[1])?
                || !native::guc_bool(2, w[2])?
            {
                return Ok(true);
            }
        }
        TAG_FUNCEXPR => {
            let res_t = pg_fields::result_type(n.cast()) as u32;
            if res_t == CSTRINGOID {
                let args = pg_fields::func_args(n.cast());
                if list_len(args)? != 1 {
                    return Ok(true);
                }
                let a0_t = expr_type(list_nth(args, 0)?)?;
                if !native::guc_bool(0, u64::from(a0_t))? {
                    return Ok(true);
                }
            }
        }
        _ => {}
    }
    for child in children_of(n, 0, 0)? {
        if session_value_walk(u64_ptr(child))? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn packed_expr_matches(
    n: *mut sift_abi::PgNode,
    volatile_only: bool,
) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    match node_tag(n)? {
        TAG_LIST => {
            for &item in crate::plan::host::client::ptr_list_slice(n.cast()) {
                if packed_expr_matches(u64_ptr(item), volatile_only)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        TAG_PART_PRUNE_INFO => {
            let infos = native::partition_ptr(n, 0)?;
            packed_expr_matches(infos, volatile_only)
        }
        TAG_PART_REL_PRUNE_INFO => {
            let w = native::partition_raw(n, 1)?;
            Ok(packed_expr_matches(u64_ptr(w[0]), volatile_only)?
                || packed_expr_matches(u64_ptr(w[1]), volatile_only)?)
        }
        TAG_PART_PRUNE_STEP_OP => {
            let exprs = native::partition_ptr(n, 2)?;
            packed_expr_matches(exprs, volatile_only)
        }
        TAG_VAR
        | TAG_CONST
        | TAG_PARAM
        | TAG_PART_PRUNE_STEP_COMBINE
        | TAG_BITMAPSET
        | TAG_INTLIST
        | TAG_OIDLIST
        | TAG_XIDLIST
        | TAG_INTEGER
        | TAG_FLOAT
        | TAG_STRING
        | TAG_BOOLEAN
        | TAG_BITSTRING => Ok(false),
        _ => {
            if volatile_only {
                Ok(native_ast::volatile(n.cast())? != 0)
            } else {
                Ok(session_value_walk(n)? || native_ast::mutable(n.cast())? != 0)
            }
        }
    }
}
pub unsafe extern "C" fn sift_agg_session_dependent(n: *mut sift_abi::PgNode) -> bool {
    ile_pg_entry!(false, { packed_expr_matches(n, false) })
}
pub unsafe extern "C" fn sift_agg_packed_has_volatile(n: *mut sift_abi::PgNode) -> bool {
    ile_pg_entry!(false, { packed_expr_matches(n, true) })
}
