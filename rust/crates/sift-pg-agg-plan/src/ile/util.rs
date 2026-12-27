//! Rust implementation of `agg_exec_inset_util.c` (gj_bits, force_price, live
//! hooks, store_ops dispatch, node_hash/list_hash, jsonb/jsonpath literals,
//! session-dependence and packed-volatility walkers).

use super::native;
use crate::ile::leaf;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_pg_base::host_result;

use sift_host::SiftError;

use crate::hooks::pg_op;
use crate::hooks::{
    sift_agg_forced, sift_rs_hash_combine64, sift_rs_live_outer_flags, sift_rs_store_attno,
};
use crate::hooks::{
    sift_rs_gj_bits_close, sift_rs_gj_bits_drop_mem, sift_rs_gj_bits_get, sift_rs_gj_bits_open,
    sift_rs_gj_bits_set,
};
use crate::ile_pg_entry;
use sift_pg_agg_abi::core_misc::sift_agg_force;
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;

use crate::ile::pg::TAG_BITMAPSET;
use crate::ile::pg::TAG_BITSTRING;
use crate::ile::pg::TAG_BOOLEAN;
use crate::ile::pg::TAG_BOOLEXPR;
use crate::ile::pg::TAG_COERCE_VIA_IO;
use crate::ile::pg::TAG_CONST;
use crate::ile::pg::TAG_FLOAT;
use crate::ile::pg::TAG_FUNCEXPR;
use crate::ile::pg::TAG_INTEGER;
use crate::ile::pg::TAG_INTLIST;
use crate::ile::pg::TAG_LIST;
use crate::ile::pg::TAG_NEXT_VALUE_EXPR;
use crate::ile::pg::TAG_OIDLIST;
use crate::ile::pg::TAG_OPEXPR;
use crate::ile::pg::TAG_PARAM;
use crate::ile::pg::TAG_PART_PRUNE_INFO;
use crate::ile::pg::TAG_PART_PRUNE_STEP_COMBINE;
use crate::ile::pg::TAG_PART_PRUNE_STEP_OP;
use crate::ile::pg::TAG_PART_REL_PRUNE_INFO;
use crate::ile::pg::TAG_SQL_VALUE_FUNC;
use crate::ile::pg::TAG_STRING;
use crate::ile::pg::TAG_VAR;
use crate::ile::pg::TAG_XIDLIST;
use crate::ile::pg::children_of;
use crate::ile::pg::expr_type;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::mcxt_switch;
use crate::ile::pg::node_tag;
use crate::ile::pg::pg_alloc_in;
use crate::ile::pg::pg_free;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::u64_ptr;

use crate::abi::consts::UPPERREL_GROUP_AGG;
const CSTRINGOID: u32 = 2275;

#[repr(C)]
struct CSiftGjBits {
    own: *mut c_void,
    rs: *mut c_void,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gj_bits_open(cx: *mut c_void) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        let old = mcxt_switch(cx.cast())?;
        let res = (|| -> Result<*mut c_void, SiftError> {
            let b = pg_alloc_in(ptr::null_mut(), core::mem::size_of::<CSiftGjBits>(), true)?
                .cast::<CSiftGjBits>();
            let mut rs = ptr::null_mut();
            // SAFETY: `rs` and `eb` are valid writable pointers.
            unsafe { host_result!(sift_rs_gj_bits_open(&mut rs)) }?;
            let own = native::owned_ptr(
                ptr_u64(cx),
                rs as *mut _,
                sift_rs_gj_bits_drop_mem as *const () as usize as u64,
                0,
            )?;
            // SAFETY: `b` was freshly allocated for `CSiftGjBits`.
            unsafe {
                (*b).rs = rs;
                (*b).own = own;
            }
            Ok(b.cast())
        })();
        let _ = mcxt_switch(old);
        res
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gj_bits_get(b: *mut c_void, ord: u64) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `b` was created by `sift_gj_bits_open`.
        let rs = unsafe { (*b.cast::<CSiftGjBits>()).rs };
        sift_pg_base::guard::host_out(false, |output, eb| {
            // SAFETY: `rs`, `v`, and `eb` are valid.
            unsafe { sift_rs_gj_bits_get(rs, ord, output, eb) }
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gj_bits_set(b: *mut c_void, ord: u64) {
    ile_pg_entry!((), {
        // SAFETY: `b` was created by `sift_gj_bits_open`.
        let rs = unsafe { (*b.cast::<CSiftGjBits>()).rs };
        // SAFETY: `rs` and `eb` are valid.
        unsafe { host_result!(sift_rs_gj_bits_set(rs, ord)) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gj_bits_close(b: *mut c_void) {
    ile_pg_entry!((), {
        // SAFETY: `b` was created by `sift_gj_bits_open`.
        let (own, rs) = unsafe {
            let gb = &*b.cast::<CSiftGjBits>();
            (gb.own, gb.rs)
        };
        if !own.is_null() {
            leaf::disown(own)?;
        }
        // SAFETY: `rs` was created by `sift_rs_gj_bits_open` and ownership was disarmed above.
        unsafe { sift_rs_gj_bits_close(rs) };
        pg_free(b)
    })
}

/* ---- Settings, pricing (PG 17 disable_cost preserved), & live hooks ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_force_price(p: *mut c_void) {
    ile_pg_entry!((), {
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
    })
}

pub unsafe extern "C" fn sift_agg_live_upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    stage: c_int,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
) {
    ile_pg_entry!((), {
        if !native::store_bool(0, 0, 0)? {
            return Ok(());
        }
        native::hooks(
            0,
            root as *mut _,
            stage as i64 as u64,
            input_rel as *mut _,
            ptr_u64(output_rel),
            extra as *mut _,
        )?;
        Ok(())
    })
}

pub unsafe extern "C" fn sift_agg_live_outer_paths(
    root: *mut sift_abi::HostPlannerInfo,
    stage: c_int,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
) {
    ile_pg_entry!((), {
        let has_ops = native::store_bool(0, 0, 0)?;
        let has_ext = native::store_bool(1, 0, 0)?;
        let fl = sift_rs_live_outer_flags(has_ops, has_ext, stage == UPPERREL_GROUP_AGG);
        if (fl & 1) != 0 {
            native::hooks(
                1,
                root as *mut _,
                stage as i64 as u64,
                input_rel as *mut _,
                ptr_u64(output_rel),
                extra as *mut _,
            )?;
        }
        if (fl & 2) != 0 {
            native::hooks(
                2,
                root as *mut _,
                ptr_u64(input_rel),
                output_rel as *mut _,
                ptr_u64(extra),
                core::ptr::null_mut(),
            )?;
        }
        Ok(())
    })
}

/* ---- Store dispatch ---- */

#[inline]
pub fn store_ops_for_oid(relid: u32, is_table: bool) -> Result<*mut c_void, SiftError> {
    native::store_ptr(2, u64::from(relid), u64::from(is_table))
}

#[inline]
pub fn store_order_ops(relid: u32, is_table: bool) -> Result<*mut c_void, SiftError> {
    native::store_ptr(3, u64::from(relid), u64::from(is_table))
}

pub(crate) fn rel_owned_impl(relid: u32, is_table: bool) -> Result<bool, SiftError> {
    Ok(!store_ops_for_oid(relid, is_table)?.is_null())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rel_owned(relid: u32, is_table: bool) -> bool {
    ile_pg_entry!(false, { rel_owned_impl(relid, is_table) })
}

pub unsafe extern "C" fn sift_agg_rel_ordered(relid: u32, is_table: bool) -> bool {
    ile_pg_entry!(false, { Ok(!store_order_ops(relid, is_table)?.is_null()) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_input_holds(
    inp: *const SiftAggInputC,
    att: c_int,
    cls: u32,
) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: caller provides a valid `SiftAggInput` pointer.
        let i = unsafe { &*inp };
        let ops = store_ops_for_oid(i.indexoid, i.is_table)?;
        if ops.is_null() {
            return Ok(false);
        }
        // SAFETY: `i.part_att` is valid for `i.nkeys` when non-null.
        let satt = unsafe { sift_rs_store_attno(i.part_att, i.nkeys, att) };
        native::store_stats_bool(
            0,
            ptr_u64(ops),
            u64::from(i.indexoid),
            u64::from(i.is_table),
            satt as i64 as u64,
            u64::from(cls),
            0,
        )
    })
}

pub unsafe extern "C" fn sift_agg_rel_sorted_by(
    relid: u32,
    is_table: bool,
    atts: *const c_int,
    n: c_int,
) -> bool {
    ile_pg_entry!(false, {
        let ord = store_order_ops(relid, is_table)?;
        if ord.is_null() {
            return Ok(false);
        }
        native::store_stats_bool(
            1,
            ptr_u64(ord),
            u64::from(relid),
            u64::from(is_table),
            ptr_u64(atts),
            n as i64 as u64,
            0,
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rel_card_view(reloid: u32, is_table: bool) -> *const c_void {
    ile_pg_entry!(ptr::null(), {
        let ops = store_ops_for_oid(reloid, is_table)?;
        if ops.is_null() {
            return Ok(ptr::null());
        }
        Ok(native::store_stats_ptr(
            2,
            ptr_u64(ops),
            u64::from(reloid),
            u64::from(is_table),
            0,
            0,
            0,
        )?
        .cast_const())
    })
}

pub(crate) fn rel_card_leaf_impl(indexoid: u32, col: i32) -> Result<i32, SiftError> {
    let ops = store_ops_for_oid(indexoid, false)?;
    if ops.is_null() {
        return Ok(-1);
    }
    Ok(native::store_stats(
        3,
        ptr_u64(ops),
        u64::from(indexoid),
        col as i64 as u64,
        0,
        0,
        0,
    )? as i64 as i32)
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
        native::store_stats_f64(4, ptr_u64(ops), u64::from(relid), 1, 0, 0, 0)
    })
}

pub unsafe extern "C" fn sift_agg_index_addr_frac(indexoid: u32) -> f64 {
    ile_pg_entry!(0.0, {
        let ops = store_ops_for_oid(indexoid, false)?;
        if ops.is_null() {
            return Ok(0.0);
        }
        native::store_stats_f64(4, ptr_u64(ops), u64::from(indexoid), 0, 1, 0, 0)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rel_open(
    estate: *mut sift_abi::PgExecutorState,
    inp: *const SiftAggInputC,
    quals: *const c_void,
    sorted: bool,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        // SAFETY: caller provides a valid `SiftAggInput` pointer.
        let i = unsafe { &*inp };
        native::store_stats_ptr(
            5,
            u64::from(i.indexoid),
            u64::from(i.is_table),
            ptr_u64(estate),
            ptr_u64(inp),
            ptr_u64(quals),
            u64::from(sorted),
        )
    })
}

pub fn rel_par_ok_impl(relid: u32, is_table: bool) -> Result<bool, SiftError> {
    let ops = store_ops_for_oid(relid, is_table)?;
    if ops.is_null() {
        return Ok(false);
    }
    native::store_stats_bool(6, ptr_u64(ops), 0, 0, 0, 0, 0)
}

pub unsafe fn sift_agg_rel_par_ok(relid: u32, is_table: bool) -> bool {
    ile_pg_entry!(false, { rel_par_ok_impl(relid, is_table) })
}

pub fn rel_par_plan_impl(
    estate: *mut sift_abi::PgExecutorState,
    inp: *const SiftAggInputC,
    out: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller provides a valid `SiftAggInput` pointer.
    let i = unsafe { &*inp };
    let ops = store_ops_for_oid(i.indexoid, i.is_table)?;
    if ops.is_null() || !native::store_stats_bool(6, ptr_u64(ops), 0, 0, 0, 0, 0)? {
        return Err(SiftError::Invariant {
            msg: format!("relation {} has no parallel source planner", i.indexoid),
        });
    }
    native::store_stats(
        7,
        ptr_u64(ops),
        ptr_u64(estate),
        ptr_u64(inp),
        ptr_u64(out),
        0,
        0,
    )?;
    Ok(())
}

pub unsafe fn sift_agg_rel_par_plan(
    estate: *mut sift_abi::PgExecutorState,
    inp: *const SiftAggInputC,
    out: *mut c_void,
) {
    ile_pg_entry!((), { rel_par_plan_impl(estate, inp, out) })
}

/* ---- node_hash & list_hash ---- */

pub fn node_hash_impl(n: *const c_void) -> Result<u64, SiftError> {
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
            let pv = pg_op(19, ptr_u64(n), 0, 0)?;
            let kind = pv & 0xff;
            let id = ((pv >> 8) & 0xffff) as i16 as i64 as u64;
            Ok(sift_rs_hash_combine64(sift_rs_hash_combine64(h, kind), id))
        }
        TAG_VAR => {
            let vv = pg_op(10, ptr_u64(n), 0, 0)?;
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
            let op = match tag {
                TAG_OPEXPR => 12,
                TAG_FUNCEXPR => 13,
                _ => 14,
            };
            let head = pg_op(op, ptr_u64(n), 0, 0)? & 0xffff_ffff;
            let args = u64_ptr::<c_void>(pg_op(op, ptr_u64(n), 0, 1)?);
            Ok(sift_rs_hash_combine64(
                sift_rs_hash_combine64(h, head),
                node_hash_impl(args)?,
            ))
        }
        TAG_LIST => Ok(sift_rs_hash_combine64(h, list_hash_impl(n.cast())?)),
        _ => Ok(h),
    }
}

pub fn list_hash_impl(l: *const sift_abi::PgList) -> Result<u64, SiftError> {
    let n = list_len(l.cast())?;
    let mut h = n as u64;
    for i in 0..n {
        let item = list_nth(l.cast(), i)?;
        h = sift_rs_hash_combine64(h, node_hash_impl(item)?);
    }
    Ok(h)
}

pub unsafe fn sift_node_hash(n: *const c_void) -> u64 {
    ile_pg_entry!(0, { node_hash_impl(n) })
}

pub unsafe fn sift_list_hash(l: *const sift_abi::PgList) -> u64 {
    ile_pg_entry!(0, { list_hash_impl(l) })
}

/* ---- jsonb/jsonpath literal leaves ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn jsonb_lit(v: *const c_void, lit: *mut c_void) -> bool {
    ile_pg_entry!(false, {
        native::json_literal_bool(v as *mut _, lit as *mut _)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn jsonpath_lit(
    v: *mut c_void,
    vars: *const c_void,
    lit: *mut c_void,
) -> bool {
    ile_pg_entry!(false, {
        native::json_value_bool(v as *mut _, ptr_u64(vars), lit as *mut _)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn jsonpath_key(v: *mut c_void) -> *mut c_char {
    ile_pg_entry!(ptr::null_mut(), {
        Ok(native::json_key_ptr(v as *mut _)?.cast::<c_char>())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn jsonpath_vars(vars: *mut c_void, ok: *mut bool) -> *const c_void {
    ile_pg_entry!(ptr::null(), {
        let w = native::json_vars_raw(vars as *mut _)?;
        // SAFETY: caller provides writable `ok`.
        unsafe { *ok = w[0] != 0 };
        Ok(u64_ptr::<c_void>(w[1]).cast_const())
    })
}

/* ---- session_dependent & packed_has_volatile ---- */

fn session_value_walk(n: *const c_void) -> Result<bool, SiftError> {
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
            let res_t = pg_op(13, ptr_u64(n), 0, 3)? as u32;
            if res_t == CSTRINGOID {
                let args = u64_ptr::<c_void>(pg_op(13, ptr_u64(n), 0, 1)?);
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

fn packed_expr_matches(n: *mut c_void, volatile_only: bool) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    match node_tag(n)? {
        TAG_LIST => {
            let len = list_len(n)?;
            for i in 0..len {
                if packed_expr_matches(list_nth(n, i)?, volatile_only)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        TAG_PART_PRUNE_INFO => {
            let infos = native::partition_ptr(ptr_u64(n), 0)?;
            packed_expr_matches(infos, volatile_only)
        }
        TAG_PART_REL_PRUNE_INFO => {
            let w = native::partition_raw(ptr_u64(n), 1)?;
            Ok(packed_expr_matches(u64_ptr(w[0]), volatile_only)?
                || packed_expr_matches(u64_ptr(w[1]), volatile_only)?)
        }
        TAG_PART_PRUNE_STEP_OP => {
            let exprs = native::partition_ptr(ptr_u64(n), 2)?;
            packed_expr_matches(exprs, volatile_only)
        }
        TAG_PART_PRUNE_STEP_COMBINE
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
                Ok(pg_op(8, ptr_u64(n), 0, 0)? != 0)
            } else {
                Ok(session_value_walk(n)? || pg_op(8, ptr_u64(n), 0, 1)? != 0)
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_session_dependent(n: *mut c_void) -> bool {
    ile_pg_entry!(false, { packed_expr_matches(n, false) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_packed_has_volatile(n: *mut c_void) -> bool {
    ile_pg_entry!(false, { packed_expr_matches(n, true) })
}
