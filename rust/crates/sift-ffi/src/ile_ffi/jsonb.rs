//! Rust implementation of `agg_exec_jsonb.c` (`jsonb_check`, `jsonb_exact`,
//! `jsonb_exact_safe`, and `IleExactBridge` replacing `sift_jsonb_exact_pg_cb`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::{FLOAT4OID, FLOAT8OID};
use sift_agg_vexpr::jsonb_check_ops::{
    StripCheckedCtx, expr_typeof_checked, is_numeric_cast_type, query_has_jsonb_srf,
    resolve_var_level_rte, rte_numeric_path_checked, rte_typeof_path_checked,
    strip_checked_srfs_query,
};
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::guard::cstr_or_empty;
use crate::ile_pg_entry;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_apv_ffi::ast_bridge::PgAstBridge;
use crate::r3_core_ffi::host_cb::{pg_children, pg_op};

use super::pg_leaf::{
    MutAction, TAG_COERCE_VIA_IO, TAG_FUNCEXPR, TAG_VAR, copy_object, cstr_ref, ile_op,
    ile_op_bool, ile_op_ptr, ile_op_raw, list_append, list_append_int, list_len, list_nth,
    node_tag, nodes_equal, ptr_u64, tree_mutate, u64_ptr,
};
use super::safety::planned_expr_may_raise_after_impl;
use crate::abi::consts::RTE_RELATION;

const ACCESS_SHARE_LOCK: u64 = 1;
const NO_LOCK: u64 = 0;
const SIFT_AGG_JVIRT_VATT: i32 = 3 << 13;
const SIFT_AGG_JVIRT_SPAN: i32 = 1024;
const SIFT_AGG_JF8_VATT: i32 = SIFT_AGG_JVIRT_VATT + 2 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JB_VATT: i32 = SIFT_AGG_JVIRT_VATT + 3 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JPRES_VATT: i32 = SIFT_AGG_JVIRT_VATT + 4 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JINT_VATT: i32 = SIFT_AGG_JVIRT_VATT + 6 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JMEMBER_VATT: i32 = SIFT_AGG_JVIRT_VATT + 7 * SIFT_AGG_JVIRT_SPAN;

/// Internal walker state for exact JSONB path qualification (formerly `ExactQueryCx`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CExactQueryCx {
    pub target_relid: u32,
    pub ir: *mut c_void,
    pub ops: *const c_void,
    pub cs: *const c_void,
    pub stack: *mut c_void,
    pub allow_float_arith: bool,
    pub bad: bool,
}

const JPI_NULL: u64 = 0;
const JPI_STRING: u64 = 1;
const JPI_NUMERIC: u64 = 2;
const JPI_BOOL: u64 = 3;
const JPI_AND: u64 = 4;
const JPI_OR: u64 = 5;
const JPI_NOT: u64 = 6;
const JPI_IS_UNKNOWN: u64 = 7;
const JPI_EQUAL: u64 = 8;
const JPI_NOT_EQUAL: u64 = 9;
const JPI_LESS: u64 = 10;
const JPI_GREATER: u64 = 11;
const JPI_LE: u64 = 12;
const JPI_GE: u64 = 13;
const JPI_ANY_ARRAY: u64 = 21;
const JPI_ANY_KEY: u64 = 22;
const JPI_ANY: u64 = 24;
const JPI_KEY: u64 = 25;
const JPI_CURRENT: u64 = 26;
const JPI_ROOT: u64 = 27;
const JPI_FILTER: u64 = 29;
const JPI_EXISTS: u64 = 30;
const JPI_TYPE: u64 = 31;
const JPI_STARTS_WITH: u64 = 41;
const JSONPATH_OID: u32 = 4072;

fn jpi_raises(v: &mut [u64; 8]) -> Result<bool, SiftError> {
    let mut a = [0u64; 8];
    let mut b = [0u64; 8];
    let ty = ile_op_raw(324, &[4, ptr_u64(v.as_ptr())])?[0];
    match ty {
        JPI_ROOT | JPI_CURRENT | JPI_KEY | JPI_ANY_ARRAY | JPI_ANY_KEY | JPI_ANY | JPI_NULL
        | JPI_STRING | JPI_NUMERIC | JPI_BOOL => {}
        JPI_AND | JPI_OR | JPI_EQUAL | JPI_NOT_EQUAL | JPI_LESS | JPI_GREATER | JPI_LE | JPI_GE
        | JPI_STARTS_WITH => {
            ile_op(
                324,
                &[
                    3,
                    ptr_u64(v.as_ptr()),
                    ptr_u64(a.as_mut_ptr()),
                    ptr_u64(b.as_mut_ptr()),
                ],
            )?;
            if jpi_raises(&mut a)? || jpi_raises(&mut b)? {
                return Ok(true);
            }
        }
        JPI_NOT | JPI_IS_UNKNOWN | JPI_EXISTS | JPI_FILTER => {
            ile_op(324, &[2, ptr_u64(v.as_ptr()), ptr_u64(a.as_mut_ptr())])?;
            if jpi_raises(&mut a)? {
                return Ok(true);
            }
        }
        _ => return Ok(true),
    }
    Ok(
        ile_op_bool(324, &[1, ptr_u64(v.as_ptr()), ptr_u64(a.as_mut_ptr())])?
            && jpi_raises(&mut a)?,
    )
}

pub(crate) fn jsp_raises_const(path_const: *const c_void) -> Result<bool, SiftError> {
    let mut v = [0u64; 8];
    if !ile_op_bool(324, &[0, ptr_u64(path_const), ptr_u64(v.as_mut_ptr())])? {
        return Ok(true);
    }
    jpi_raises(&mut v)
}

fn jpi_str_eq(v: &[u64; 8], want: &[u8]) -> Result<bool, SiftError> {
    let w = ile_op_raw(324, &[4, ptr_u64(v.as_ptr())])?;
    let len = w[3] as usize;
    if len != want.len() || w[2] == 0 {
        return Ok(false);
    }
    // SAFETY: `jspGetString` returned `len` readable bytes inside `JsonPath`.
    let bytes = unsafe { core::slice::from_raw_parts(u64_ptr::<u8>(w[2]), len) };
    Ok(bytes == want)
}

fn jpi_is_current_type(v: &[u64; 8]) -> Result<bool, SiftError> {
    let w = ile_op_raw(324, &[4, ptr_u64(v.as_ptr())])?;
    if w[0] != JPI_CURRENT {
        return Ok(false);
    }
    let mut nxt = [0u64; 8];
    if !ile_op_bool(324, &[1, ptr_u64(v.as_ptr()), ptr_u64(nxt.as_mut_ptr())])? {
        return Ok(false);
    }
    let nw = ile_op_raw(324, &[4, ptr_u64(nxt.as_ptr())])?;
    Ok(nw[0] == JPI_TYPE && nw[1] == 0)
}

fn jpi_type_cmp(cmp: &[u64; 8], op: u64, want: &[u8]) -> Result<bool, SiftError> {
    if ile_op_raw(324, &[4, ptr_u64(cmp.as_ptr())])?[0] != op {
        return Ok(false);
    }
    let mut l = [0u64; 8];
    let mut r = [0u64; 8];
    ile_op(
        324,
        &[
            3,
            ptr_u64(cmp.as_ptr()),
            ptr_u64(l.as_mut_ptr()),
            ptr_u64(r.as_mut_ptr()),
        ],
    )?;
    let lw = ile_op_raw(324, &[4, ptr_u64(l.as_ptr())])?;
    let rw = ile_op_raw(324, &[4, ptr_u64(r.as_ptr())])?;
    if jpi_is_current_type(&l)? && rw[0] == JPI_STRING && rw[1] == 0 {
        jpi_str_eq(&r, want)
    } else if jpi_is_current_type(&r)? && lw[0] == JPI_STRING && lw[1] == 0 {
        jpi_str_eq(&l, want)
    } else {
        Ok(false)
    }
}

pub(crate) fn jp_const_numeric_impl(
    n: *const c_void,
    path: *const c_void,
) -> Result<bool, SiftError> {
    if n.is_null() || node_tag(n)? != super::pg_leaf::TAG_CONST {
        return Ok(false);
    }
    let kv = pg_op(11, ptr_u64(n), 0, 0)?;
    if (kv >> 32) != 0 || (kv as u32) != JSONPATH_OID {
        return Ok(false);
    }
    let mut v = [0u64; 8];
    if !ile_op_bool(324, &[0, ptr_u64(n), ptr_u64(v.as_mut_ptr())])? {
        return Ok(false);
    }
    let plen = list_len(path)?;
    let mut matched = 0i32;
    let mut next = [0u64; 8];
    let mut more = false;
    while ile_op_bool(324, &[1, ptr_u64(v.as_ptr()), ptr_u64(next.as_mut_ptr())])? {
        more = true;
        let nw = ile_op_raw(324, &[4, ptr_u64(next.as_ptr())])?;
        if nw[0] != JPI_KEY || matched >= plen {
            break;
        }
        let want_p = ile_op_ptr(14, &[ptr_u64(list_nth(path, matched)?)])?.cast();
        let Some(want) = cstr_ref(want_p) else {
            return Ok(false);
        };
        if !jpi_str_eq(&next, want.as_bytes())? {
            return Ok(false);
        }
        matched += 1;
        v = next;
        more = false;
    }
    if !more {
        return Ok(false);
    }
    let mut nw = ile_op_raw(324, &[4, ptr_u64(next.as_ptr())])?;
    if nw[0] == JPI_ANY_KEY && (matched + 1 == plen || plen == 0) {
        let cur = next;
        if !ile_op_bool(324, &[1, ptr_u64(cur.as_ptr()), ptr_u64(next.as_mut_ptr())])? {
            return Ok(false);
        }
        nw = ile_op_raw(324, &[4, ptr_u64(next.as_ptr())])?;
    } else if matched != plen || plen == 0 {
        return Ok(false);
    }
    if nw[0] != JPI_FILTER || nw[1] != 0 {
        return Ok(false);
    }
    let mut flt = [0u64; 8];
    ile_op(324, &[2, ptr_u64(next.as_ptr()), ptr_u64(flt.as_mut_ptr())])?;
    let fty = ile_op_raw(324, &[4, ptr_u64(flt.as_ptr())])?[0];
    let (op, node) = if fty == JPI_AND {
        (JPI_NOT_EQUAL, flt)
    } else if fty == JPI_NOT {
        let mut or_nd = [0u64; 8];
        ile_op(
            324,
            &[2, ptr_u64(flt.as_ptr()), ptr_u64(or_nd.as_mut_ptr())],
        )?;
        if ile_op_raw(324, &[4, ptr_u64(or_nd.as_ptr())])?[0] != JPI_OR {
            return Ok(false);
        }
        (JPI_EQUAL, or_nd)
    } else {
        return Ok(false);
    };
    let mut a = [0u64; 8];
    let mut b = [0u64; 8];
    ile_op(
        324,
        &[
            3,
            ptr_u64(node.as_ptr()),
            ptr_u64(a.as_mut_ptr()),
            ptr_u64(b.as_mut_ptr()),
        ],
    )?;
    Ok(
        (jpi_type_cmp(&a, op, b"number")? && jpi_type_cmp(&b, op, b"null")?)
            || (jpi_type_cmp(&a, op, b"null")? && jpi_type_cmp(&b, op, b"number")?),
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jsonb_check_jp_numeric(
    n: *const c_void,
    path: *const c_void,
) -> bool {
    ile_pg_entry!(false, { jp_const_numeric_impl(n, path) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jsonb_check_rte_conjs(rte: *const c_void) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), { ile_op_ptr(125, &[16, ptr_u64(rte)]) })
}

fn numeric_cast_path(
    p: *mut c_void,
    n: *mut c_void,
    col: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    if !matches!(node_tag(n)?, TAG_COERCE_VIA_IO | TAG_FUNCEXPR) {
        return Ok(false);
    }
    let et = pg_op(6, ptr_u64(n), 0, 0)? as u32;
    if !is_numeric_cast_type(et) {
        return Ok(false);
    }
    ile_op_bool(226, &[2, ptr_u64(p), ptr_u64(n), ptr_u64(col)])
}

fn walk_fact_numeric_paths(
    p: *mut c_void,
    n: *mut c_void,
    leaves: &mut *mut c_void,
    found: &mut bool,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    // SAFETY: zeroed `CSiftAggCol`.
    let mut col: CSiftAggCol = unsafe { core::mem::zeroed() };
    if numeric_cast_path(p, n, &mut col)? {
        *leaves = ile_op_ptr(40, &[ptr_u64(*leaves), 2, (col.jleaf - 1) as i64 as u64])?;
        *found = true;
    }
    for ch in pg_children(ptr_u64(n), 0, 0, false)? {
        walk_fact_numeric_paths(p, u64_ptr(ch), leaves, found)?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fact_numeric_paths(p: *mut c_void) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        let pw = ile_op_raw(226, &[0, ptr_u64(p)])?;
        let p1 = ile_op_raw(226, &[1, ptr_u64(p)])?;
        if pw[2] == 0 || p1[1] == 0 || (pw[6] & 2) == 0 {
            return Ok(ptr::null_mut());
        }
        let root = u64_ptr::<c_void>(pw[0]);
        let rel = u64_ptr::<c_void>(pw[1]);
        let relid = pw[3] as u32;
        let ix = u64_ptr::<c_void>(pw[4]);
        let ops = pw[5];
        let is_table = (pw[6] & 1) != 0;
        let rw = ile_op_raw(204, &[ptr_u64(rel)])?;
        let br = u64_ptr::<c_void>(rw[6]);
        let mut leaves_bms: *mut c_void = ptr::null_mut();
        let mut min_cast_cost = 1e100f64;
        for i in 0..list_len(br)? {
            let riw = ile_op_raw(19, &[ptr_u64(list_nth(br, i)?)])?;
            if (riw[6] & 1) != 0 {
                continue;
            }
            let mut found = false;
            walk_fact_numeric_paths(p, u64_ptr(riw[0]), &mut leaves_bms, &mut found)?;
            if found {
                let qc = ile_op_raw(224, &[3, riw[0], ptr_u64(root)])?;
                min_cast_cost = min_cast_cost.min(f64::from_bits(qc[0]) + f64::from_bits(qc[1]));
            }
        }
        if leaves_bms.is_null() {
            return Ok(ptr::null_mut());
        }
        if !ix.is_null() {
            let ixw = ile_op_raw(37, &[ptr_u64(ix), 21])?;
            let indpred = u64_ptr::<c_void>(ixw[1]);
            if !indpred.is_null() {
                if ixw[2] == 0 {
                    ile_op(23, &[ptr_u64(leaves_bms), 5])?;
                    return Ok(ptr::null_mut());
                }
                for j in 0..list_len(indpred)? {
                    let pred = copy_object(list_nth(indpred, j)?)?;
                    ile_op(40, &[ptr_u64(pred), 0, 1, rw[0]])?;
                    let mut matched = false;
                    for i in 0..list_len(br)? {
                        let riw = ile_op_raw(19, &[ptr_u64(list_nth(br, i)?)])?;
                        if (riw[6] & 1) != 0
                            || pg_op(8, riw[0], 0, 0)? != 0
                            || planned_expr_may_raise_after_impl(
                                root,
                                u64_ptr(riw[0]),
                                ptr::null_mut(),
                            )?
                            || !nodes_equal(u64_ptr(riw[0]), pred)?
                        {
                            continue;
                        }
                        let qc = ile_op_raw(224, &[3, riw[0], ptr_u64(root)])?;
                        if f64::from_bits(qc[0]) + f64::from_bits(qc[1]) < min_cast_cost {
                            matched = true;
                            break;
                        }
                    }
                    if !matched {
                        ile_op(23, &[ptr_u64(leaves_bms), 5])?;
                        return Ok(ptr::null_mut());
                    }
                }
            }
        }
        let host = ile_op_ptr(125, &[12, u64::from(relid), ACCESS_SHARE_LOCK])?;
        let mut out_l: *mut c_void = ptr::null_mut();
        if ile_op_bool(
            226,
            &[
                3,
                ops,
                0,
                ptr_u64(host),
                u64::from(is_table),
                ptr_u64(leaves_bms),
            ],
        )? {
            let mut leaf = ile_op(23, &[ptr_u64(leaves_bms), 4, (-1i64) as u64])? as i64 as i32;
            while leaf >= 0 {
                out_l = list_append_int(out_l, leaf)?;
                leaf = ile_op(23, &[ptr_u64(leaves_bms), 4, i64::from(leaf) as u64])? as i64 as i32;
            }
        }
        ile_op(125, &[13, ptr_u64(host), NO_LOCK])?;
        ile_op(23, &[ptr_u64(leaves_bms), 5])?;
        Ok(out_l)
    })
}

fn guarded_numeric_path(spec: &CSiftAggSpec, c: &CSiftAggCol) -> Result<bool, SiftError> {
    if !is_numeric_cast_type(c.typid) || c.jleaf <= 0 || c.jtype {
        return Ok(false);
    }
    ile_op_bool(
        38,
        &[
            ptr_u64(spec.exact_numeric_paths),
            9,
            i64::from(c.jleaf - 1) as u64,
        ],
    )
}

pub(crate) fn json_check_safe_impl(
    p: *const c_void,
    c: *const CSiftAggCol,
) -> Result<bool, SiftError> {
    if p.is_null() || c.is_null() {
        return Ok(false);
    }
    let pw = ile_op_raw(226, &[0, ptr_u64(p)])?;
    if (pw[6] & 2) == 0 {
        return Ok(false);
    }
    let p1 = ile_op_raw(226, &[1, ptr_u64(p)])?;
    // SAFETY: `p1[0]` is `&p->spec`, `c` is valid.
    let (spec, col) = unsafe { (&*u64_ptr::<CSiftAggSpec>(p1[0]), &*c) };
    if guarded_numeric_path(spec, col)? {
        return Ok(true);
    }
    let schema = pw[7];
    if (col.typid != FLOAT8OID && col.typid != FLOAT4OID) || schema == 0 {
        return Ok(false);
    }
    let is_table = (pw[6] & 1) != 0;
    let ix = u64_ptr::<c_void>(pw[4]);
    let mut heap_att: i16 = 0;
    let mut leaf: i32 = -1;
    let mut path: *mut c_void = ptr::null_mut();
    let ncols = ile_op_raw(226, &[8, schema, 0])?[0] as i32;
    if col.jmember > 0 {
        if col.jleaf <= 0 || col.jleaf > ncols {
            return Ok(false);
        }
        leaf = col.jleaf - 1;
        path = ile_op_ptr(226, &[4, p1[0], i64::from(col.jmember) as u64])?;
        heap_att = if is_table {
            col.attno as i16
        } else {
            let iks = ile_op_raw(37, &[ptr_u64(ix), 21])?[4];
            // SAFETY: `col.attno - 1` is valid index key (`IndexOptInfo.indexkeys` is `int *`).
            unsafe { *u64_ptr::<i32>(iks).add((col.attno - 1) as usize) as i16 }
        };
    } else if col.jleaf > 0 && !col.jtype && col.jleaf <= ncols {
        let dw = ile_op_raw(226, &[8, schema, (col.jleaf - 1) as u64])?;
        leaf = col.jleaf - 1;
        let d_att = dw[1] as i64 as i16;
        heap_att = if is_table {
            d_att
        } else {
            let iks = ile_op_raw(37, &[ptr_u64(ix), 21])?[4];
            // SAFETY: `d_att - 1` is valid index key (`IndexOptInfo.indexkeys` is `int *`).
            unsafe { *u64_ptr::<i32>(iks).add((d_att - 1) as usize) as i16 }
        };
        if let Some(ps) = cstr_ref(u64_ptr(dw[3])) {
            if let Some(pos) = ps.find('.') {
                let mut rest = ps[pos + 1..].as_bytes().to_vec();
                rest.push(0);
                let s = ile_op_ptr(13, &[ptr_u64(rest.as_ptr())])?;
                path = list_append(ptr::null_mut(), s)?;
            }
        }
    }
    if path.is_null() || heap_att <= 0 {
        return Ok(false);
    }
    let rel_id = ile_op_raw(204, &[pw[1]])?[0];
    let rte = ile_op_ptr(207, &[pw[0], rel_id])?;
    if (pg_op(22, ptr_u64(rte), 0, 1)? & 0xff) as u32 != RTE_RELATION {
        return Ok(false);
    }
    let mut h = PgAstBridge;
    if !rte_numeric_path_checked(&mut h, ptr_u64(rte), heap_att, ptr_u64(path))? {
        return Ok(false);
    }
    let host = ile_op_ptr(125, &[12, pw[3], ACCESS_SHARE_LOCK])?;
    let paths_bms = ile_op_ptr(40, &[i64::from(leaf) as u64, 1])?;
    let exact = ile_op_bool(
        226,
        &[
            3,
            pw[5],
            0,
            ptr_u64(host),
            u64::from(is_table),
            ptr_u64(paths_bms),
        ],
    )?;
    ile_op(23, &[ptr_u64(paths_bms), 5])?;
    ile_op(125, &[13, ptr_u64(host), NO_LOCK])?;
    Ok(exact)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_check_safe(p: *const c_void, c: *const CSiftAggCol) -> bool {
    ile_pg_entry!(false, { json_check_safe_impl(p, c) })
}

fn json_check_vatt_safe_impl(p: *const c_void, attno: i32) -> Result<bool, SiftError> {
    if p.is_null() {
        return Ok(false);
    }
    // SAFETY: zeroed `CSiftAggCol`.
    let mut c: CSiftAggCol = unsafe { core::mem::zeroed() };
    let p1 = ile_op_raw(226, &[1, ptr_u64(p)])?;
    if attno >= SIFT_AGG_JMEMBER_VATT {
        ile_op(226, &[5, p1[0], i64::from(attno) as u64, ptr_u64(&mut c)])?;
    } else if (SIFT_AGG_JF8_VATT..SIFT_AGG_JB_VATT).contains(&attno) {
        let leaf = (attno - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN;
        let schema = ile_op_raw(226, &[0, ptr_u64(p)])?[7];
        if schema == 0 || leaf < 0 {
            return Ok(false);
        }
        let dw = ile_op_raw(226, &[8, schema, leaf as u64])?;
        if leaf >= dw[0] as i32 {
            return Ok(false);
        }
        ile_op(
            226,
            &[
                6,
                i64::from(attno) as u64,
                dw[1],
                u64::from(FLOAT8OID),
                0,
                ptr_u64(&mut c),
            ],
        )?;
    } else {
        return Ok(false);
    }
    json_check_safe_impl(p, &c)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_check_vatt_safe(p: *const c_void, attno: c_int) -> bool {
    ile_pg_entry!(false, { json_check_vatt_safe_impl(p, attno) })
}

pub(crate) fn quiet_param_impl(n: *const c_void) -> Result<*mut c_void, SiftError> {
    ile_op_ptr(
        36,
        &[
            0,
            1,
            pg_op(6, ptr_u64(n), 0, 0)?,
            pg_op(6, ptr_u64(n), 0, 1)?,
            pg_op(6, ptr_u64(n), 0, 2)?,
        ],
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_quiet_param(n: *const c_void) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), { quiet_param_impl(n) })
}

#[inline]
const fn vatt_raises(attno: i32) -> bool {
    (attno >= SIFT_AGG_JF8_VATT && attno < SIFT_AGG_JPRES_VATT) || attno >= SIFT_AGG_JINT_VATT
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_strip_safe_json_casts(
    p: *mut c_void,
    node: *mut c_void,
) -> *mut c_void {
    ile_pg_entry!(node, {
        if p.is_null() || node.is_null() {
            return Ok(node);
        }
        let spec_p = u64_ptr::<CSiftAggSpec>(ile_op_raw(226, &[1, ptr_u64(p)])?[0]);
        tree_mutate(node, false, 0, |n| {
            match node_tag(n)? {
                TAG_VAR => {
                    let vatt = i32::from(((pg_op(10, ptr_u64(n), 0, 0)? >> 16) & 0xffff) as i16);
                    if (vatt >= SIFT_AGG_JMEMBER_VATT || vatt_raises(vatt))
                        && json_check_vatt_safe_impl(p, vatt)?
                    {
                        return Ok(MutAction::Replace(quiet_param_impl(n)?));
                    }
                }
                TAG_FUNCEXPR | TAG_COERCE_VIA_IO => {
                    // SAFETY: `spec_p` is valid for `p`.
                    let spec = unsafe { &*spec_p };
                    let mut col: CSiftAggCol = unsafe { core::mem::zeroed() };
                    if !spec.exact_numeric_paths.is_null()
                        && numeric_cast_path(p, n, &mut col)?
                        && guarded_numeric_path(spec, &col)?
                    {
                        return Ok(MutAction::Replace(quiet_param_impl(n)?));
                    }
                    let jv = ile_op_ptr(226, &[7, ptr_u64(p), ptr_u64(n)])?;
                    if node_tag(jv)? == TAG_VAR {
                        let vatt =
                            i32::from(((pg_op(10, ptr_u64(jv), 0, 0)? >> 16) & 0xffff) as i16);
                        if json_check_vatt_safe_impl(p, vatt)? {
                            return Ok(MutAction::Replace(quiet_param_impl(n)?));
                        }
                    }
                }
                _ => {}
            }
            Ok(MutAction::Recurse)
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_var_level_rte(
    v: *const c_void,
    stack: *mut *mut c_void,
) -> *const c_void {
    ile_pg_entry!(ptr::null(), {
        let mut h = PgAstBridge;
        // SAFETY: `stack` is writable.
        let mut stk = unsafe { ptr_u64(*stack) };
        let rte = resolve_var_level_rte(&mut h, ptr_u64(v), &mut stk)?;
        unsafe { *stack = u64_ptr(stk) };
        Ok(u64_ptr::<c_void>(rte).cast_const())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_jsonb_rte_path_checked(
    rte: *const c_void,
    attno: i16,
    path: *const c_void,
    want_type: *const c_char,
) -> bool {
    ile_pg_entry!(false, {
        if want_type.is_null() {
            return Ok(false);
        }
        let mut h = PgAstBridge;
        // SAFETY: `want_type` is valid C string.
        rte_typeof_path_checked(&mut h, ptr_u64(rte), attno, ptr_u64(path), unsafe {
            cstr_or_empty(want_type)
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_jsonb_expr_typeof_checked(
    root: *mut c_void,
    fact: *const c_void,
    fact_varno: u32,
    expr: *const c_void,
    want_type: *const c_char,
) -> bool {
    ile_pg_entry!(false, {
        if want_type.is_null() {
            return Ok(false);
        }
        let fact_relid = ile_op_raw(204, &[ptr_u64(fact)])?[0] as u32;
        let mut h = PgAstBridge;
        // SAFETY: `want_type` is valid C string.
        expr_typeof_checked(
            &mut h,
            ptr_u64(root),
            fact_relid,
            fact_varno,
            ptr_u64(expr),
            unsafe { cstr_or_empty(want_type) },
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_has_jsonb_srf(q: *const c_void) -> bool {
    ile_pg_entry!(false, {
        let mut h = PgAstBridge;
        query_has_jsonb_srf(&mut h, ptr_u64(q))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_strip_checked_jsonb_srfs(
    q: *mut c_void,
    stack: *const c_void,
    owner: *const c_void,
    body: *const c_void,
    cte_name: *const c_char,
) {
    ile_pg_entry!((), {
        let mut h = PgAstBridge;
        let cx = StripCheckedCtx {
            owner: ptr_u64(owner),
            body: ptr_u64(body),
            cte_name: ptr_u64(cte_name),
        };
        strip_checked_srfs_query(&mut h, ptr_u64(q), ptr_u64(stack), &cx)
    })
}
