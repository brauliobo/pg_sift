//! Rust implementation of `agg_exec_lat_keys.c` (lateral outer column extraction,
//! key-column remapping/lifting, subquery RTE building, gated probes, and the
//! `ile_root_pg_cb` backend for `r3_apv_ffi::ast_bridge`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, FIRST_NORMAL_OID};
use sift_agg_vexpr::lateral_keys_ops::{
    key_filter_rels, key_rels, key_ties, keys_add_scope_rel, keys_filter_dims, keys_order,
    keys_query, keys_rows, outer_cols_match,
};
use sift_host::SiftError;

use crate::ile_pg_entry;
use crate::r3_apv_ffi::ast_bridge::PgAstBridge;
use crate::r3_core_ffi::host_cb::pg_op;

use super::keys_src::{CSiftAggKey, rel_unique_on_impl};
use super::pg_leaf::{
    MutAction, TAG_BOOLEXPR, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM,
    TAG_PLACEHOLDER_VAR, TAG_VAR, copy_object, expr_type, ile_op, ile_op_bool, ile_op_ptr,
    ile_op_raw, index_opt_keys, list_append, list_copy, list_len, list_nth, node_tag,
    opexpr_binary, ptr_u64, tree_mutate, u64_ptr,
};
use super::safety::{agg_node_alone, node_may_raise_impl, outer_refs_node_impl};

const PARAM_EXTERN: u32 = 0;
const RTE_RELATION: u64 = 0;
const RTE_SUBQUERY: u64 = 1;
const RTE_FUNCTION: u64 = 3;
const RTE_VALUES: u64 = 5;
const RTE_CTE: u64 = 6;
const TAG_INDEX_PATH: i32 = 61;
const TAG_SUBPLAN: i32 = 21;
const TAG_COERCE_VIA_IO: i32 = 30;
const TAG_CASE_EXPR: i32 = 10;
const TAG_COALESCE: i32 = 11;
const TAG_AGGREF: i32 = 12;
const TAG_WINFUNC: i32 = 13;
const TAG_SUBLINK: i32 = 14;
const TAG_QUERY: i32 = 17;
const TAG_RTE: i32 = 25;
const TAG_ROW_CMP: i32 = 26;
const TAG_MINMAX: i32 = 27;
const TAG_NULLIF: i32 = 29;
const TAG_JSON_EXPR: i32 = 31;
const TAG_FIELD_SELECT: i32 = 52;
const TAG_BOOL_TEST: i32 = 8;
const TAG_SAOP: i32 = 9;

fn same_col(a: *const c_void, b: *const c_void) -> Result<bool, SiftError> {
    let va = pg_op(10, ptr_u64(a), 0, 0)?;
    let vb = pg_op(10, ptr_u64(b), 0, 0)?;
    Ok((va & 0xffff_ffff) == (vb & 0xffff_ffff))
}

fn walk_outer_cols(n: *mut c_void, cols: &mut *mut c_void, ok: &mut bool) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n)? {
        TAG_PLACEHOLDER_VAR => {
            *ok = false;
            return Ok(());
        }
        TAG_VAR => {
            let vv = pg_op(10, ptr_u64(n), 0, 0)?;
            let lup = ((vv >> 32) & 0xffff) as u32;
            let att = ((vv >> 16) & 0xffff) as i16;
            if lup > 0 {
                *ok &= lup == 1 && att > 0;
                let mut seen = false;
                for i in 0..list_len(*cols)? {
                    if same_col(list_nth(*cols, i)?, n)? {
                        seen = true;
                        break;
                    }
                }
                if *ok && !seen {
                    *cols = list_append(*cols, copy_object(n)?)?;
                }
            }
            return Ok(());
        }
        _ => {}
    }
    for ch in crate::r3_core_ffi::host_cb::pg_children(ptr_u64(n), 0, 0, false)? {
        walk_outer_cols(u64_ptr(ch), cols, ok)?;
    }
    Ok(())
}

pub(crate) fn outer_cols_impl(sub: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut cols: *mut c_void = ptr::null_mut();
    let mut ok = true;
    for ch in crate::r3_core_ffi::host_cb::pg_children(ptr_u64(sub), 1, 0, false)? {
        walk_outer_cols(u64_ptr(ch), &mut cols, &mut ok)?;
    }
    Ok(if ok { cols } else { ptr::null_mut() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_outer_cols(sub: *mut c_void) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), { outer_cols_impl(sub) })
}

pub(crate) fn outer_cols_match_impl(
    cols: *mut c_void,
    probes: *mut c_void,
) -> Result<bool, SiftError> {
    let mut h = PgAstBridge;
    outer_cols_match(&mut h, ptr_u64(cols), ptr_u64(probes))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_outer_cols_match(cols: *mut c_void, probes: *mut c_void) -> bool {
    ile_pg_entry!(false, { outer_cols_match_impl(cols, probes) })
}

fn mutate_key_cols(
    node: *mut c_void,
    is_query: bool,
    cols: *mut c_void,
    up: u32,
) -> Result<*mut c_void, SiftError> {
    tree_mutate(node, is_query, 0, |n| {
        if node_tag(n)? == TAG_VAR {
            let vv = pg_op(10, ptr_u64(n), 0, 0)?;
            if ((vv >> 32) & 0xffff) as u32 == up {
                for i in 0..list_len(cols)? {
                    if same_col(list_nth(cols, i)?, n)? {
                        let v = copy_object(n)?;
                        ile_op(45, &[0, ptr_u64(v), 1, 1, 1, (i + 1) as u64, 0, 0])?;
                        return Ok(MutAction::Replace(v));
                    }
                }
            }
        }
        Ok(MutAction::Recurse)
    })
}

pub(crate) fn key_cols_query_impl(
    sub: *const c_void,
    cols: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    mutate_key_cols(copy_object(sub)?, true, cols, 1)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_key_cols_query(
    sub: *const c_void,
    cols: *mut c_void,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), { key_cols_query_impl(sub, cols) })
}

pub(crate) fn lift_outer_cols_impl(
    sub: *const c_void,
    map: *const u32,
) -> Result<*mut c_void, SiftError> {
    let mut ok = true;
    let q = tree_mutate(copy_object(sub)?, true, 0, |n| {
        if node_tag(n)? != TAG_VAR {
            return Ok(MutAction::Recurse);
        }
        let v = copy_object(n)?;
        let vv = pg_op(10, ptr_u64(v), 0, 0)?;
        let vno = (vv & 0xffff) as usize;
        let lup = ((vv >> 32) & 0xffff) as u32;
        if lup == 1 {
            // SAFETY: caller provides `map` covering valid range table indices.
            let mapped = unsafe { *map.add(vno) };
            ok &= mapped != 0;
            ile_op(45, &[0, ptr_u64(v), 1, u64::from(mapped), 0, 0, 0, 0])?;
        } else if lup == 2 {
            ile_op(45, &[0, ptr_u64(v), 0, 0, 0, 0, 1, 1])?;
        } else if lup > 2 {
            ok = false;
            ile_op(45, &[0, ptr_u64(v), 0, 0, 0, 0, 0, 0])?;
        } else {
            ile_op(45, &[0, ptr_u64(v), 0, 0, 0, 0, 0, 0])?;
        }
        Ok(MutAction::Replace(v))
    })?;
    Ok(if ok { q } else { ptr::null_mut() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_lift_outer_cols(
    sub: *const c_void,
    map: *const u32,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), { lift_outer_cols_impl(sub, map) })
}

pub(crate) fn key_cols_impl(n: *mut c_void, cols: *mut c_void) -> Result<*mut c_void, SiftError> {
    mutate_key_cols(n, false, cols, 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_key_cols(n: *mut c_void, cols: *mut c_void) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), { key_cols_impl(n, cols) })
}

pub(crate) fn subquery_rte_impl(
    sub: *mut c_void,
    name: *const c_char,
    lateral: bool,
) -> Result<*mut c_void, SiftError> {
    let tl = u64_ptr::<c_void>(pg_op(21, ptr_u64(sub), 0, 1)?);
    let mut cols: *mut c_void = ptr::null_mut();
    for i in 0..list_len(tl)? {
        let te = list_nth(tl, i)?;
        if (pg_op(18, ptr_u64(te), 0, 1)? & 1) == 0 {
            let rn = ile_op_ptr(45, &[7, ptr_u64(te), 2])?;
            let cname = if rn.is_null() {
                c"c".as_ptr() as usize as u64
            } else {
                ptr_u64(rn)
            };
            let s = ile_op_ptr(13, &[cname])?;
            cols = list_append(cols, s)?;
        }
    }
    ile_op_ptr(
        45,
        &[
            8,
            2,
            ptr_u64(sub),
            u64::from(lateral),
            ptr_u64(name),
            ptr_u64(cols),
        ],
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_subquery_rte(
    sub: *mut c_void,
    name: *const c_char,
    lateral: bool,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), { subquery_rte_impl(sub, name, lateral) })
}

pub(crate) fn remap_columns_impl(
    n: *mut c_void,
    map: *const u32,
) -> Result<(*mut c_void, bool), SiftError> {
    if n.is_null() {
        return Ok((ptr::null_mut(), true));
    }
    let mut ok = true;
    let out = tree_mutate(n, false, 0, |cur| {
        match node_tag(cur)? {
            TAG_VAR => {
                let v = copy_object(cur)?;
                let vv = pg_op(10, ptr_u64(v), 0, 0)?;
                let vno = (vv & 0xffff) as usize;
                let lup = ((vv >> 32) & 0xffff) as u32;
                // SAFETY: caller provides `map` covering `vno`.
                let mapped = unsafe { *map.add(vno) };
                ok &= lup == 0 && mapped != 0;
                ile_op(45, &[0, ptr_u64(v), 1, u64::from(mapped), 0, 0, 0, 0])?;
                return Ok(MutAction::Replace(v));
            }
            TAG_PARAM => {
                if (pg_op(19, ptr_u64(cur), 0, 0)? & 0xff) as u32 == PARAM_EXTERN {
                    return Ok(MutAction::Replace(copy_object(cur)?));
                }
                ok = false;
                return Ok(MutAction::Replace(cur));
            }
            TAG_SUBPLAN | TAG_PLACEHOLDER_VAR => {
                ok = false;
            }
            _ => {}
        }
        Ok(MutAction::Recurse)
    })?;
    Ok((out, ok))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_remap_columns(
    n: *mut c_void,
    map: *const u32,
    ok: *mut bool,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        let (out, m_ok) = remap_columns_impl(n, map)?;
        // SAFETY: `ok` is writable.
        unsafe { *ok &= m_ok };
        Ok(out)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_keys_add_scope_rel(
    root: *mut c_void,
    r: c_int,
    rels: *mut *mut c_void,
) {
    ile_pg_entry!((), {
        let mut h = PgAstBridge;
        // SAFETY: `rels` is writable.
        let mut io = unsafe { ptr_u64(*rels) };
        keys_add_scope_rel(&mut h, ptr_u64(root), r, &mut io)?;
        unsafe { *rels = u64_ptr(io) };
        Ok(())
    })
}

pub(crate) fn keys_query_impl(
    root: *mut c_void,
    rels: *mut c_void,
    quals: *mut c_void,
    cols: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut h = PgAstBridge;
    Ok(u64_ptr(keys_query(
        &mut h,
        ptr_u64(root),
        ptr_u64(rels),
        ptr_u64(quals),
        ptr_u64(cols),
    )?))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_keys_query(
    root: *mut c_void,
    rels: *mut c_void,
    quals: *mut c_void,
    cols: *mut c_void,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        keys_query_impl(root, rels, quals, cols)
    })
}

pub(crate) fn keys_order_impl(
    q: *mut c_void,
    cols: *mut c_void,
    keys: *mut c_void,
    probes: *mut c_void,
    scan: *const c_void,
) -> Result<(), SiftError> {
    let mut h = PgAstBridge;
    keys_order(
        &mut h,
        ptr_u64(q),
        ptr_u64(cols),
        ptr_u64(keys),
        ptr_u64(probes),
        ptr_u64(scan),
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_keys_order(
    q: *mut c_void,
    cols: *mut c_void,
    keys: *mut c_void,
    probes: *mut c_void,
    scan: *const c_void,
) {
    ile_pg_entry!((), { keys_order_impl(q, cols, keys, probes, scan) })
}

fn run_key_rel_op(
    root: *mut c_void,
    sh: *const c_void,
    at: c_int,
    rels: *mut c_void,
    dims: bool,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        let mut h = PgAstBridge;
        let idx = at.max(0) as usize;
        let out = if dims {
            keys_filter_dims(&mut h, ptr_u64(root), ptr_u64(sh), idx, ptr_u64(rels))?
        } else {
            key_filter_rels(&mut h, ptr_u64(root), ptr_u64(sh), idx, ptr_u64(rels))?
        };
        Ok(u64_ptr(out))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_key_filter_rels(
    root: *mut c_void,
    sh: *const c_void,
    at: c_int,
    rels: *mut c_void,
) -> *mut c_void {
    run_key_rel_op(root, sh, at, rels, false)
}

pub(crate) fn keys_rows_impl(
    root: *mut c_void,
    rels: *mut c_void,
    cols: *mut c_void,
) -> Result<f64, SiftError> {
    let mut h = PgAstBridge;
    keys_rows(&mut h, ptr_u64(root), ptr_u64(rels), ptr_u64(cols))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_keys_rows(
    root: *mut c_void,
    rels: *mut c_void,
    cols: *mut c_void,
) -> f64 {
    ile_pg_entry!(0.0, { keys_rows_impl(root, rels, cols) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_keys_filter_dims(
    root: *mut c_void,
    sh: *const c_void,
    at: c_int,
    rels: *mut c_void,
) -> *mut c_void {
    run_key_rel_op(root, sh, at, rels, true)
}

pub(crate) fn key_rels_impl(
    root: *mut c_void,
    sh: *const c_void,
    at: c_int,
    cols: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut h = PgAstBridge;
    Ok(u64_ptr(key_rels(
        &mut h,
        ptr_u64(root),
        ptr_u64(sh),
        at.max(0) as usize,
        ptr_u64(cols),
    )?))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_key_rels(
    root: *mut c_void,
    sh: *const c_void,
    at: c_int,
    cols: *mut c_void,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), { key_rels_impl(root, sh, at, cols) })
}

pub(crate) fn key_ties_impl(
    root: *mut c_void,
    rels: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut h = PgAstBridge;
    Ok(u64_ptr(key_ties(&mut h, ptr_u64(root), ptr_u64(rels))?))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_key_ties(root: *mut c_void, rels: *mut c_void) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), { key_ties_impl(root, rels) })
}

pub(crate) fn gated_probe_impl(
    probe: *const c_void,
    gates: *mut c_void,
) -> Result<*const c_void, SiftError> {
    let cond = u64_ptr::<c_void>(pg_op(7, ptr_u64(gates), 0, 1)?);
    let res = copy_object(probe)?;
    let ty = pg_op(6, ptr_u64(probe), 0, 0)?;
    let tm = pg_op(6, ptr_u64(probe), 0, 1)?;
    let coll = pg_op(6, ptr_u64(probe), 0, 2)?;
    let def = ile_op_ptr(44, &[16, ty, tm, coll])?;
    Ok(ile_op_ptr(
        45,
        &[8, 0, ptr_u64(cond), ptr_u64(res), ty, coll, ptr_u64(def)],
    )?
    .cast_const())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_gated_probe(
    probe: *const c_void,
    gates: *mut c_void,
) -> *const c_void {
    ile_pg_entry!(ptr::null(), { gated_probe_impl(probe, gates) })
}

/* ---- Rust implementation of `sift_agg_root_pg_cb` (called by `r3_apv_ffi::ast_bridge`) ---- */

pub(crate) fn classify_expr_kind(n: *const c_void) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    Ok(match node_tag(n)? {
        TAG_VAR => 1,
        TAG_CONST => 2,
        TAG_OPEXPR => 3,
        TAG_FUNCEXPR => 4,
        TAG_BOOLEXPR => match pg_op(14, ptr_u64(n), 0, 0)? {
            0 => 5,
            1 => 6,
            _ => 7,
        },
        TAG_NULLTEST => 8,
        TAG_COERCE_VIA_IO => 9,
        TAG_CASE_EXPR => 10,
        TAG_COALESCE => 11,
        TAG_MINMAX => 12,
        TAG_ROW_CMP => 13,
        TAG_JSON_EXPR => 14,
        TAG_AGGREF => 15,
        TAG_FIELD_SELECT => 16,
        TAG_NULLIF => 17,
        TAG_SAOP => 18,
        TAG_QUERY => 19,
        TAG_RTE => 20,
        TAG_SUBPLAN => 21,
        TAG_PARAM => 22,
        TAG_PLACEHOLDER_VAR => 23,
        TAG_BOOL_TEST => 24,
        TAG_SUBLINK => 25,
        TAG_WINFUNC => 26,
        _ => 0,
    })
}

pub(crate) fn filter_dim_keys_unique(
    root: *mut c_void,
    rel: *mut c_void,
    have: *mut c_void,
    semi_mode: bool,
    is_plain_rel: bool,
) -> Result<bool, SiftError> {
    let rel_relids = ile_op_raw(225, &[0, ptr_u64(rel)])?[7];
    let both = ile_op_ptr(44, &[10, ptr_u64(have), rel_relids])?;
    let rw = ile_op_raw(206, &[ptr_u64(root)])?;
    let arr = u64_ptr::<*mut c_void>(rw[4]);
    let arr_sz = rw[5] as i32;
    let mut keys: Vec<CSiftAggKey> = Vec::new();
    let mut h = ile_op(23, &[ptr_u64(both), 4, (-1i64) as u64])? as i64 as i32;
    while h >= 0 {
        if h < arr_sz {
            // SAFETY: `h < simple_rel_array_size`.
            let hr = unsafe { *arr.add(h as usize) };
            if !hr.is_null() {
                let ji = u64_ptr::<c_void>(ile_op_raw(204, &[ptr_u64(hr)])?[7]);
                for i in 0..list_len(ji)? {
                    let ri = list_nth(ji, i)?;
                    let riw = ile_op_raw(45, &[13, ptr_u64(ri)])?;
                    if !ile_op_bool(23, &[riw[1], 2, rel_relids])? {
                        continue;
                    }
                    if !ile_op_bool(38, &[riw[1], 7, ptr_u64(both)])?
                        || node_may_raise_impl(u64_ptr(riw[0]))?
                        || pg_op(8, riw[0], 0, 0)? != 0
                    {
                        return Ok(false);
                    }
                    let kw = ile_op_raw(227, &[2, ptr_u64(ri)])?;
                    let op = u64_ptr::<c_void>(kw[0]);
                    if op.is_null() || kw[1] != 0 || keys.len() >= 8 {
                        continue;
                    }
                    let args = u64_ptr::<c_void>(pg_op(12, ptr_u64(op), 0, 1)?);
                    let a = list_nth(args, 0)?;
                    let b = list_nth(args, 1)?;
                    let va = ile_op_ptr(26, &[0, ptr_u64(a)])?;
                    let vb = ile_op_ptr(26, &[0, ptr_u64(b)])?;
                    let k = if ile_op_bool(38, &[ptr_u64(va), 7, rel_relids])?
                        && ile_op_bool(38, &[ptr_u64(vb), 7, ptr_u64(have)])?
                    {
                        a
                    } else if ile_op_bool(38, &[ptr_u64(vb), 7, rel_relids])?
                        && ile_op_bool(38, &[ptr_u64(va), 7, ptr_u64(have)])?
                    {
                        b
                    } else {
                        ptr::null_mut()
                    };
                    if !k.is_null() {
                        keys.push(CSiftAggKey {
                            expr: k,
                            opno: pg_op(12, ptr_u64(op), 0, 0)? as u32,
                            collid: pg_op(12, ptr_u64(op), 0, 2)? as u32,
                            null_safe: false,
                        });
                    }
                }
            }
        }
        h = ile_op(23, &[ptr_u64(both), 4, i64::from(h) as u64])? as i64 as i32;
    }
    let ecs = u64_ptr::<c_void>(rw[2]);
    for i in 0..list_len(ecs)? {
        let ec = list_nth(ecs, i)?;
        let ecw = ile_op_raw(20, &[ptr_u64(ec)])?;
        let ec2 = ile_op_raw(45, &[10, ptr_u64(ec)])?;
        if (ecw[5] & 1) != 0 || (ecw[5] & 2) != 0 || ec2[0] != 0 || ec2[2] == 0 || (ecw[5] & 4) == 0
        {
            continue;
        }
        let mems = u64_ptr::<c_void>(ecw[3]);
        let mut probe: *const c_void = ptr::null();
        let mut kexpr: *const c_void = ptr::null();
        for m in 0..list_len(mems)? {
            let emw = ile_op_raw(21, &[ptr_u64(list_nth(mems, m)?)])?;
            if emw[0] != 0 {
                continue;
            }
            let vr = ile_op_ptr(26, &[ptr_u64(root), emw[1]])?;
            if ile_op_bool(38, &[ptr_u64(vr), 8])?
                || node_may_raise_impl(u64_ptr(emw[1]))?
                || pg_op(8, emw[1], 0, 0)? != 0
            {
                continue;
            }
            if ile_op_bool(38, &[ptr_u64(vr), 7, rel_relids])? && kexpr.is_null() {
                kexpr = u64_ptr(emw[1]);
            } else if ile_op_bool(38, &[ptr_u64(vr), 7, ptr_u64(have)])? && probe.is_null() {
                probe = u64_ptr(emw[1]);
            }
        }
        if probe.is_null() || kexpr.is_null() || keys.len() >= 8 {
            continue;
        }
        let opfs = u64_ptr::<c_void>(ec2[1]);
        let pt = expr_type(probe)?;
        let kt = expr_type(kexpr)?;
        let mut eq = 0u32;
        for j in 0..list_len(opfs)? {
            let opf = ile_op(38, &[ptr_u64(opfs), 10, j as u64])? as u32;
            if opf < FIRST_NORMAL_OID {
                let m = ile_op(
                    123,
                    &[
                        u64::from(opf),
                        u64::from(pt),
                        u64::from(kt),
                        BTEQUAL_STRATEGY_NUMBER as u64,
                    ],
                )? as u32;
                if m != 0 {
                    eq = m;
                    break;
                }
            }
        }
        if eq != 0 && eq < FIRST_NORMAL_OID {
            keys.push(CSiftAggKey {
                expr: kexpr,
                opno: eq,
                collid: ecw[4] as u32,
                null_safe: false,
            });
        }
    }
    Ok(!keys.is_empty() && (semi_mode || (is_plain_rel && rel_unique_on_impl(rel, &keys)?)))
}

fn keys_rte(
    root: *mut c_void,
    q: *mut c_void,
    rel: *const c_void,
    map: *const u32,
) -> Result<*mut c_void, SiftError> {
    let rti = ile_op_raw(204, &[ptr_u64(rel)])?[0];
    let rte = copy_object(ile_op_ptr(207, &[ptr_u64(root), rti])?)?;
    let rw = ile_op_raw(37, &[ptr_u64(rte), 16])?;
    match rw[0] {
        RTE_RELATION | RTE_FUNCTION => {}
        RTE_CTE => {
            if (rw[2] & 2) != 0 {
                return Ok(ptr::null_mut());
            }
            ile_op(45, &[4, ptr_u64(rte), 0, 2])?;
        }
        RTE_SUBQUERY => {
            let sub = u64_ptr::<c_void>(pg_op(22, ptr_u64(rte), 0, 3)?);
            let rfl = pg_op(22, ptr_u64(rte), 0, 1)?;
            let is_lat = ((rfl >> 19) & 1) != 0;
            if sub.is_null() || (rw[2] & 1) != 0 || is_lat {
                return Ok(ptr::null_mut());
            }
            let qfl = ile_op_raw(37, &[ptr_u64(sub), 17])?[7];
            if (qfl & 2) != 0
                || (qfl & 8) != 0
                || pg_op(8, ptr_u64(sub), 0, 0)? != 0
                || ile_op_bool(44, &[1, ptr_u64(sub)])?
            {
                return Ok(ptr::null_mut());
            }
            ile_op(44, &[0, ptr_u64(sub), 2, 1])?;
        }
        RTE_VALUES => {
            if pg_op(8, rw[5], 0, 0)? != 0 || ile_op_bool(44, &[1, rw[5]])? {
                return Ok(ptr::null_mut());
            }
        }
        _ => return Ok(ptr::null_mut()),
    }
    if rw[3] != 0 {
        let rparse = ile_op_raw(37, &[ptr_u64(root), 18])?[1];
        let rperms = u64_ptr::<c_void>(ile_op_raw(37, &[rparse, 17])?[2]);
        let perm = copy_object(list_nth(rperms, (rw[3] as i32) - 1)?)?;
        let mut qperms = u64_ptr::<c_void>(ile_op_raw(37, &[ptr_u64(q), 17])?[2]);
        qperms = list_append(qperms, perm)?;
        ile_op(45, &[6, ptr_u64(q), 1, ptr_u64(qperms)])?;
        ile_op(45, &[4, ptr_u64(rte), 3, list_len(qperms)? as u64])?;
    }
    ile_op(45, &[4, ptr_u64(rte), 1])?;
    let (fns, ok) = remap_columns_impl(u64_ptr(rw[4]), map)?;
    ile_op(45, &[4, ptr_u64(rte), 2, ptr_u64(fns)])?;
    Ok(if ok { rte } else { ptr::null_mut() })
}

pub(crate) fn keys_query_build(
    root: *mut c_void,
    rels: *mut c_void,
    quals_in: *mut c_void,
    cols: *mut c_void,
    map: *const u32,
) -> Result<*mut c_void, SiftError> {
    let mut quals = list_copy(quals_in)?;
    let q = ile_op_ptr(227, &[14, 0, 0, 0, 0, 0])?;
    let mut rtable: *mut c_void = ptr::null_mut();
    let mut from: *mut c_void = ptr::null_mut();
    for i in 0..list_len(rels)? {
        let rel = list_nth(rels, i)?;
        let rte = keys_rte(root, q, rel, map)?;
        if rte.is_null() {
            return Ok(ptr::null_mut());
        }
        rtable = list_append(rtable, rte)?;
        let rtr = ile_op_ptr(227, &[16, list_len(rtable)? as u64])?;
        from = list_append(from, rtr)?;
        let br = u64_ptr::<c_void>(ile_op_raw(204, &[ptr_u64(rel)])?[6]);
        for j in 0..list_len(br)? {
            let cl = u64_ptr::<c_void>(ile_op_raw(19, &[ptr_u64(list_nth(br, j)?)])?[0]);
            quals = list_append(quals, cl)?;
        }
    }
    ile_op(45, &[6, ptr_u64(q), 0, ptr_u64(rtable)])?;
    let mut conds: *mut c_void = ptr::null_mut();
    for i in 0..list_len(quals)? {
        let (r, ok) = remap_columns_impl(list_nth(quals, i)?, map)?;
        if ok {
            conds = list_append(conds, r)?;
        }
    }
    let qn = if conds.is_null() {
        ptr::null_mut()
    } else {
        u64_ptr::<c_void>(pg_op(7, ptr_u64(conds), 0, 1)?)
    };
    let jt = ile_op_ptr(44, &[19, ptr_u64(from), ptr_u64(qn)])?;
    ile_op(45, &[6, ptr_u64(q), 2, ptr_u64(jt)])?;
    let mut tlist: *mut c_void = ptr::null_mut();
    let mut dcl: *mut c_void = ptr::null_mut();
    for i in 0..list_len(cols)? {
        let cv = list_nth(cols, i)?;
        let vv = pg_op(10, ptr_u64(cv), 0, 0)?;
        let vno = (vv & 0xffff) as usize;
        let vatt = ((vv >> 16) & 0xffff) as i16;
        // SAFETY: `map` covers `vno`.
        let mapped = unsafe { *map.add(vno) };
        let mv = ile_op_ptr(
            11,
            &[
                u64::from(mapped),
                i64::from(vatt) as u64,
                pg_op(10, ptr_u64(cv), 0, 1)?,
                pg_op(6, ptr_u64(cv), 0, 1)?,
                pg_op(10, ptr_u64(cv), 0, 2)?,
                0,
            ],
        )?;
        let nm = format!("sift_col{}\0", i + 1);
        let te = ile_op_ptr(
            227,
            &[
                17,
                ptr_u64(&mut tlist),
                ptr_u64(mv),
                ptr_u64(nm.as_ptr()),
                0,
            ],
        )?;
        ile_op(45, &[6, ptr_u64(q), 3, ptr_u64(tlist)])?;
        let sgc = ile_op_ptr(227, &[18, ptr_u64(q), ptr_u64(te)])?;
        if sgc.is_null() {
            return Ok(ptr::null_mut());
        }
        dcl = list_append(dcl, sgc)?;
    }
    ile_op(45, &[6, ptr_u64(q), 5, ptr_u64(dcl)])?;
    Ok(q)
}

pub(crate) fn keys_order_apply(
    q: *mut c_void,
    cols: *mut c_void,
    keys: *mut c_void,
    probes: *mut c_void,
    scan: *const c_void,
) -> Result<(), SiftError> {
    if node_tag(scan)? != TAG_INDEX_PATH {
        return Ok(());
    }
    let pw = ile_op_raw(45, &[2, ptr_u64(scan)])?;
    let ix = u64_ptr::<c_void>(pw[2]);
    let iclauses = u64_ptr::<c_void>(pw[6]);
    let sfw = ile_op_raw(45, &[12, ptr_u64(ix)])?;
    if sfw[0] == 0 {
        return Ok(());
    }
    let ix5 = ile_op_raw(225, &[1, ptr_u64(ix)])?;
    let nk = ix5[1] as usize;
    // SAFETY: `sortopfamily`, `reverse_sort`, `nulls_first`, `indexcollations`, `indexkeys` (`int *`) have `nk` entries.
    let (sopfs, revs, nfirsts, colls, ikeys) = unsafe {
        (
            crate::guard::opt_slice(u64_ptr::<u32>(sfw[0]), nk),
            crate::guard::opt_slice(u64_ptr::<bool>(sfw[1]), nk),
            crate::guard::opt_slice(u64_ptr::<bool>(sfw[2]), nk),
            crate::guard::opt_slice(u64_ptr::<u32>(ix5[5]), nk),
            index_opt_keys(ix5[7], nk),
        )
    };
    let dcl = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 5)?);
    let mut scl = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 6)?);
    for c in 0..nk {
        let mut fixed = false;
        for i in 0..list_len(iclauses)? {
            let icw = ile_op_raw(45, &[3, ptr_u64(list_nth(iclauses, i)?)])?;
            if icw[0] as usize != c || icw[1] != 0 {
                continue;
            }
            let iqs = u64_ptr::<c_void>(icw[2]);
            for j in 0..list_len(iqs)? {
                let cl = u64_ptr::<c_void>(ile_op_raw(19, &[ptr_u64(list_nth(iqs, j)?)])?[0]);
                let Some((a0, mut rhs, mut opno, _)) = opexpr_binary(cl)? else {
                    continue;
                };
                if !ile_op_bool(44, &[23, ptr_u64(a0), c as u64, ptr_u64(ix)])? {
                    if !ile_op_bool(44, &[23, ptr_u64(rhs), c as u64, ptr_u64(ix)])? {
                        continue;
                    }
                    rhs = a0;
                    opno = pg_op(25, u64::from(opno), 0, 12)? as u32;
                }
                if opno != 0
                    && pg_op(25, u64::from(opno), u64::from(sopfs[c]), 14)? as i32
                        == BTEQUAL_STRATEGY_NUMBER
                    && !ile_op_bool(44, &[2, ptr_u64(rhs)])?
                    && !outer_refs_node_impl(rhs, 0)?
                    // SAFETY: calls our own `agg_node_alone`.
                    && unsafe { agg_node_alone(rhs) }
                {
                    fixed = true;
                    break;
                }
            }
            if fixed {
                break;
            }
        }
        if fixed {
            continue;
        }
        let mut probe: *mut c_void = ptr::null_mut();
        let nkp = list_len(keys)?.min(list_len(probes)?);
        for i in 0..nkp {
            let k = list_nth(keys, i)?;
            if node_tag(k)? == TAG_VAR
                && i32::from(((pg_op(10, ptr_u64(k), 0, 0)? >> 16) & 0xffff) as i16) == ikeys[c]
            {
                probe = list_nth(probes, i)?;
                break;
            }
        }
        if probe.is_null()
            || pg_op(10, ptr_u64(probe), 0, 2)? as u32 != colls[c]
            || revs[c]
            || nfirsts[c]
        {
            break;
        }
        let mut sgc: *mut c_void = ptr::null_mut();
        for i in 0..list_len(cols)? {
            if same_col(list_nth(cols, i)?, probe)? {
                sgc = list_nth(dcl, i)?;
                break;
            }
        }
        if sgc.is_null() {
            break;
        }
        let sortop = ile_op_raw(37, &[ptr_u64(sgc), 8])?[0] as u32;
        let pt = pg_op(10, ptr_u64(probe), 0, 1)?;
        let lt_op = ile_op(
            123,
            &[u64::from(sopfs[c]), pt, pt, BTLESS_STRATEGY_NUMBER as u64],
        )? as u32;
        if sortop >= FIRST_NORMAL_OID || sortop != lt_op {
            break;
        }
        scl = ile_op_ptr(40, &[ptr_u64(scl), 7, ptr_u64(sgc)])?;
    }
    ile_op(45, &[6, ptr_u64(q), 4, ptr_u64(scl)])?;
    if !scl.is_null() {
        ile_op(45, &[6, ptr_u64(q), 6, ptr_u64(dcl)])?;
        ile_op(45, &[6, ptr_u64(q), 5, 0])?;
    }
    Ok(())
}

/// Rust implementation of `sift_agg_root_pg_cb` invoked directly by `r3_apv_ffi::ast_bridge`.
pub(crate) use super::root_pg_cb::ile_root_pg_cb;
