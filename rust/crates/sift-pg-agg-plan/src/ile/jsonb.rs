//! Rust implementation of `agg_exec_jsonb.c` (`jsonb_check`, `jsonb_exact`,
//! `jsonb_exact_safe`, and `IleExactBridge` replacing `sift_jsonb_exact_pg_cb`).

use super::native;
use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
use crate::ile::leaf;
use crate::plan::host::client::bitmap;
use crate::plan::host::pg::bms_free;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::abi::consts::SIFT_AGG_JVIRT_SPAN;
use sift_pg_base::abi::consts::SIFT_AGG_JVIRT_VATT;

use sift_abi::pg::{FLOAT4OID, FLOAT8OID};
use sift_agg_vexpr::jsonb_check::StripCheckedCtx;
use sift_agg_vexpr::jsonb_check::expr_typeof_checked;
use sift_agg_vexpr::jsonb_check::is_numeric_cast_type;
use sift_agg_vexpr::jsonb_check::query_has_jsonb_srf;
use sift_agg_vexpr::jsonb_check::resolve_var_level_rte;
use sift_agg_vexpr::jsonb_check::rte_numeric_path_checked;
use sift_agg_vexpr::jsonb_check::rte_typeof_path_checked;
use sift_agg_vexpr::jsonb_check::strip_checked_srfs_query;
use sift_host::SiftError;

use crate::guard::cstr_or_empty;
use crate::hooks::{pg_children_iter, pg_op};
use crate::ile_pg_entry;
use crate::plan::bridge::ast::PgAstBridge;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

use super::safety::planned_expr_may_raise_after_impl;
use crate::abi::consts::RTE_RELATION;
use crate::ile::pg::MutAction;
use crate::ile::pg::TAG_COERCE_VIA_IO;
use crate::ile::pg::TAG_FUNCEXPR;
use crate::ile::pg::TAG_VAR;
use crate::ile::pg::copy_object;
use crate::ile::pg::cstr_ref;
use crate::ile::pg::list_append;
use crate::ile::pg::list_append_int;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::nodes_equal;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::tree_mutate;
use crate::ile::pg::u64_ptr;

use crate::abi::consts::SIFT_AGG_JB_VATT;
use crate::abi::consts::SIFT_AGG_JF8_VATT;
use crate::abi::consts::SIFT_AGG_JINT_VATT;
use crate::abi::consts::SIFT_AGG_JMEMBER_VATT;
use crate::abi::consts::SIFT_AGG_JPRES_VATT;

/// Internal walker state for exact JSONB path qualification (formerly `ExactQueryCx`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CExactQueryCx {
    pub target_relid: u32,
    pub ir: *mut c_void,
    pub ops: *const c_void,
    pub cs: *const c_void,
    pub stack: *mut sift_abi::PgList,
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
    let ty = native::jsonpath_raw(
        4,
        ptr_u64(v.as_ptr()),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?[0];
    match ty {
        JPI_ROOT | JPI_CURRENT | JPI_KEY | JPI_ANY_ARRAY | JPI_ANY_KEY | JPI_ANY | JPI_NULL
        | JPI_STRING | JPI_NUMERIC | JPI_BOOL => {}
        JPI_AND | JPI_OR | JPI_EQUAL | JPI_NOT_EQUAL | JPI_LESS | JPI_GREATER | JPI_LE | JPI_GE
        | JPI_STARTS_WITH => {
            leaf::json_args(
                v.as_ptr().cast(),
                a.as_mut_ptr().cast(),
                b.as_mut_ptr().cast(),
            )?;
            if jpi_raises(&mut a)? || jpi_raises(&mut b)? {
                return Ok(true);
            }
        }
        JPI_NOT | JPI_IS_UNKNOWN | JPI_EXISTS | JPI_FILTER => {
            leaf::json_arg(v.as_ptr().cast(), a.as_mut_ptr().cast())?;
            if jpi_raises(&mut a)? {
                return Ok(true);
            }
        }
        _ => return Ok(true),
    }
    Ok(native::jsonpath_bool(
        1,
        ptr_u64(v.as_ptr()),
        (ptr_u64(a.as_mut_ptr())) as *mut _,
        core::ptr::null_mut(),
    )? && jpi_raises(&mut a)?)
}

pub fn jsp_raises_const(path_const: *const c_void) -> Result<bool, SiftError> {
    let mut v = [0u64; 8];
    if !native::jsonpath_bool(
        0,
        ptr_u64(path_const),
        (ptr_u64(v.as_mut_ptr())) as *mut _,
        core::ptr::null_mut(),
    )? {
        return Ok(true);
    }
    jpi_raises(&mut v)
}

fn jpi_str_eq(v: &[u64; 8], want: &[u8]) -> Result<bool, SiftError> {
    let w = native::jsonpath_raw(
        4,
        ptr_u64(v.as_ptr()),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?;
    let len = w[3] as usize;
    if len != want.len() || w[2] == 0 {
        return Ok(false);
    }
    // SAFETY: `jspGetString` returned `len` readable bytes inside `JsonPath`.
    let bytes = unsafe { core::slice::from_raw_parts(u64_ptr::<u8>(w[2]), len) };
    Ok(bytes == want)
}

fn jpi_is_current_type(v: &[u64; 8]) -> Result<bool, SiftError> {
    let w = native::jsonpath_raw(
        4,
        ptr_u64(v.as_ptr()),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?;
    if w[0] != JPI_CURRENT {
        return Ok(false);
    }
    let mut nxt = [0u64; 8];
    if !native::jsonpath_bool(
        1,
        ptr_u64(v.as_ptr()),
        (ptr_u64(nxt.as_mut_ptr())) as *mut _,
        core::ptr::null_mut(),
    )? {
        return Ok(false);
    }
    let nw = native::jsonpath_raw(
        4,
        ptr_u64(nxt.as_ptr()),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?;
    Ok(nw[0] == JPI_TYPE && nw[1] == 0)
}

fn jpi_type_cmp(cmp: &[u64; 8], op: u64, want: &[u8]) -> Result<bool, SiftError> {
    if native::jsonpath_raw(
        4,
        ptr_u64(cmp.as_ptr()),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?[0]
        != op
    {
        return Ok(false);
    }
    let mut l = [0u64; 8];
    let mut r = [0u64; 8];
    leaf::json_args(
        cmp.as_ptr().cast(),
        l.as_mut_ptr().cast(),
        r.as_mut_ptr().cast(),
    )?;
    let lw = native::jsonpath_raw(
        4,
        ptr_u64(l.as_ptr()),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?;
    let rw = native::jsonpath_raw(
        4,
        ptr_u64(r.as_ptr()),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?;
    if jpi_is_current_type(&l)? && rw[0] == JPI_STRING && rw[1] == 0 {
        jpi_str_eq(&r, want)
    } else if jpi_is_current_type(&r)? && lw[0] == JPI_STRING && lw[1] == 0 {
        jpi_str_eq(&l, want)
    } else {
        Ok(false)
    }
}

pub fn jp_const_numeric_impl(
    n: *const c_void,
    path: *const sift_abi::PgList,
) -> Result<bool, SiftError> {
    if n.is_null() || node_tag(n)? != crate::ile::pg::TAG_CONST {
        return Ok(false);
    }
    let kv = pg_op(11, ptr_u64(n), 0, 0)?;
    if (kv >> 32) != 0 || (kv as u32) != JSONPATH_OID {
        return Ok(false);
    }
    let mut v = [0u64; 8];
    if !native::jsonpath_bool(
        0,
        ptr_u64(n),
        (ptr_u64(v.as_mut_ptr())) as *mut _,
        core::ptr::null_mut(),
    )? {
        return Ok(false);
    }
    let plen = list_len(path.cast())?;
    let mut matched = 0i32;
    let mut next = [0u64; 8];
    let mut more = false;
    while native::jsonpath_bool(
        1,
        ptr_u64(v.as_ptr()),
        (ptr_u64(next.as_mut_ptr())) as *mut _,
        core::ptr::null_mut(),
    )? {
        more = true;
        let nw = native::jsonpath_raw(
            4,
            ptr_u64(next.as_ptr()),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )?;
        if nw[0] != JPI_KEY || matched >= plen {
            break;
        }
        let want_p =
            native::string_value_ptr((ptr_u64(list_nth(path.cast(), matched)?)) as *mut _)?.cast();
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
    let mut nw = native::jsonpath_raw(
        4,
        ptr_u64(next.as_ptr()),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?;
    if nw[0] == JPI_ANY_KEY && (matched + 1 == plen || plen == 0) {
        let cur = next;
        if !native::jsonpath_bool(
            1,
            ptr_u64(cur.as_ptr()),
            (ptr_u64(next.as_mut_ptr())) as *mut _,
            core::ptr::null_mut(),
        )? {
            return Ok(false);
        }
        nw = native::jsonpath_raw(
            4,
            ptr_u64(next.as_ptr()),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )?;
    } else if matched != plen || plen == 0 {
        return Ok(false);
    }
    if nw[0] != JPI_FILTER || nw[1] != 0 {
        return Ok(false);
    }
    let mut flt = [0u64; 8];
    leaf::json_arg(next.as_ptr().cast(), flt.as_mut_ptr().cast())?;
    let fty = native::jsonpath_raw(
        4,
        ptr_u64(flt.as_ptr()),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?[0];
    let (op, node) = if fty == JPI_AND {
        (JPI_NOT_EQUAL, flt)
    } else if fty == JPI_NOT {
        let mut or_nd = [0u64; 8];
        leaf::json_arg(flt.as_ptr().cast(), or_nd.as_mut_ptr().cast())?;
        if native::jsonpath_raw(
            4,
            ptr_u64(or_nd.as_ptr()),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )?[0]
            != JPI_OR
        {
            return Ok(false);
        }
        (JPI_EQUAL, or_nd)
    } else {
        return Ok(false);
    };
    let mut a = [0u64; 8];
    let mut b = [0u64; 8];
    leaf::json_args(
        node.as_ptr().cast(),
        a.as_mut_ptr().cast(),
        b.as_mut_ptr().cast(),
    )?;
    Ok(
        (jpi_type_cmp(&a, op, b"number")? && jpi_type_cmp(&b, op, b"null")?)
            || (jpi_type_cmp(&a, op, b"null")? && jpi_type_cmp(&b, op, b"number")?),
    )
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
    native::json_bool(2, ptr_u64(p), ptr_u64(n), ptr_u64(col), 0, 0, 0)
}

fn walk_fact_numeric_paths(
    p: *mut c_void,
    n: *mut c_void,
    leaves: &mut *mut sift_abi::PgBitmapset,
    found: &mut bool,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    // SAFETY: zeroed `CSiftAggCol`.
    let mut col: CSiftAggCol = unsafe { core::mem::zeroed() };
    if numeric_cast_path(p, n, &mut col)? {
        *leaves = native::change_ptr(ptr_u64(*leaves), 2, (col.jleaf - 1) as i64 as u64, 0)?.cast();
        *found = true;
    }
    for ch in pg_children_iter(ptr_u64(n), 0, 0, false)? {
        walk_fact_numeric_paths(p, u64_ptr(ch), leaves, found)?;
    }
    Ok(())
}

pub unsafe extern "C" fn sift_agg_fact_numeric_paths(p: *mut c_void) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        let pw = native::json_raw(0, ptr_u64(p), 0, 0, 0, 0, 0)?;
        let p1 = native::json_raw(1, ptr_u64(p), 0, 0, 0, 0, 0)?;
        if pw[2] == 0 || p1[1] == 0 || (pw[6] & 2) == 0 {
            return Ok(ptr::null_mut());
        }
        let root = u64_ptr::<c_void>(pw[0]);
        let rel = u64_ptr::<c_void>(pw[1]);
        let relid = pw[3] as u32;
        let ix = u64_ptr::<c_void>(pw[4]);
        let ops = pw[5];
        let is_table = (pw[6] & 1) != 0;
        let rw = native::rel_info_raw(rel as *mut _)?;
        let br = u64_ptr::<c_void>(rw[6]);
        let mut leaves_bms = ptr::null_mut();
        let mut min_cast_cost = 1e100f64;
        for i in 0..list_len(br)? {
            let riw = native::restriction_raw((ptr_u64(list_nth(br, i)?)) as *mut _)?;
            if (riw[6] & 1) != 0 {
                continue;
            }
            let mut found = false;
            walk_fact_numeric_paths(p, u64_ptr(riw[0]), &mut leaves_bms, &mut found)?;
            if found {
                let qc = native::scan_cost_raw(3, riw[0], ptr_u64(root), 0, 0, 0, 0)?;
                min_cast_cost = min_cast_cost.min(f64::from_bits(qc[0]) + f64::from_bits(qc[1]));
            }
        }
        if leaves_bms.is_null() {
            return Ok(ptr::null_mut());
        }
        if !ix.is_null() {
            let ixw = fields::index(ptr_u64(ix));
            let indpred = u64_ptr::<c_void>(ixw[1]);
            if !indpred.is_null() {
                if ixw[2] == 0 {
                    bms_free(leaves_bms.cast())?;
                    return Ok(ptr::null_mut());
                }
                for j in 0..list_len(indpred)? {
                    let pred = copy_object(list_nth(indpred, j)?)?;
                    leaf::change_vars(pred, 1, rw[0])?;
                    let mut matched = false;
                    for i in 0..list_len(br)? {
                        let riw = native::restriction_raw((ptr_u64(list_nth(br, i)?)) as *mut _)?;
                        if (riw[6] & 1) != 0
                            || pg_op(8, riw[0], 0, 0)? != 0
                            || planned_expr_may_raise_after_impl(
                                root.cast(),
                                u64_ptr(riw[0]),
                                ptr::null_mut(),
                            )?
                            || !nodes_equal(u64_ptr(riw[0]), pred)?
                        {
                            continue;
                        }
                        let qc = native::scan_cost_raw(3, riw[0], ptr_u64(root), 0, 0, 0, 0)?;
                        if f64::from_bits(qc[0]) + f64::from_bits(qc[1]) < min_cast_cost {
                            matched = true;
                            break;
                        }
                    }
                    if !matched {
                        bms_free(leaves_bms.cast())?;
                        return Ok(ptr::null_mut());
                    }
                }
            }
        }
        let host = native::relation_ptr(12, u64::from(relid), ACCESS_SHARE_LOCK as u64)?;
        let mut out_l: *mut c_void = ptr::null_mut();
        if native::json_bool(
            3,
            ops,
            0,
            ptr_u64(host),
            u64::from(is_table),
            ptr_u64(leaves_bms),
            0,
        )? {
            let mut leaf = bitmap(leaves_bms).next(-1);
            while leaf >= 0 {
                out_l = list_append_int(out_l.cast(), leaf)?.cast();
                leaf = bitmap(leaves_bms).next(leaf);
            }
        }
        leaf::unlock_relation(host, NO_LOCK as u64)?;
        bms_free(leaves_bms.cast())?;
        Ok(out_l)
    })
}

fn guarded_numeric_path(spec: &CSiftAggSpec, c: &CSiftAggCol) -> Result<bool, SiftError> {
    if !is_numeric_cast_type(c.typid) || c.jleaf <= 0 || c.jtype {
        return Ok(false);
    }
    native::expression_bool(
        ptr_u64(spec.exact_numeric_paths),
        9,
        i64::from(c.jleaf - 1) as u64,
    )
}

pub fn json_check_safe_impl(p: *const c_void, c: *const CSiftAggCol) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if p.is_null() || c.is_null() {
            return Ok(false);
        }
        let pw = native::json_raw(0, ptr_u64(p), 0, 0, 0, 0, 0)?;
        if (pw[6] & 2) == 0 {
            return Ok(false);
        }
        let p1 = native::json_raw(1, ptr_u64(p), 0, 0, 0, 0, 0)?;
        let (spec, col) = (&*u64_ptr::<CSiftAggSpec>(p1[0]), &*c);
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
        let mut path: *mut sift_abi::PgList = ptr::null_mut();
        let ncols = native::json_raw(8, schema, 0, 0, 0, 0, 0)?[0] as i32;
        if col.jmember > 0 {
            if col.jleaf <= 0 || col.jleaf > ncols {
                return Ok(false);
            }
            leaf = col.jleaf - 1;
            path = native::json_ptr(4, p1[0], i64::from(col.jmember) as u64, 0, 0, 0, 0)?.cast();
            heap_att = if is_table {
                col.attno as i16
            } else {
                let iks = fields::index(ptr_u64(ix))[4];
                *u64_ptr::<i32>(iks).add((col.attno - 1) as usize) as i16
            };
        } else if col.jleaf > 0 && !col.jtype && col.jleaf <= ncols {
            let dw = native::json_raw(8, schema, (col.jleaf - 1) as u64, 0, 0, 0, 0)?;
            leaf = col.jleaf - 1;
            let d_att = dw[1] as i64 as i16;
            heap_att = if is_table {
                d_att
            } else {
                let iks = fields::index(ptr_u64(ix))[4];
                *u64_ptr::<i32>(iks).add((d_att - 1) as usize) as i16
            };
            if let Some(ps) = cstr_ref(u64_ptr(dw[3])) {
                if let Some(pos) = ps.find('.') {
                    let mut rest = ps[pos + 1..].as_bytes().to_vec();
                    rest.push(0);
                    let s = native::string_ptr((ptr_u64(rest.as_ptr())) as *mut _)?;
                    path = list_append(ptr::null_mut(), s)?;
                }
            }
        }
        if path.is_null() || heap_att <= 0 {
            return Ok(false);
        }
        let rel_id = native::rel_info_raw((pw[1]) as *mut _)?[0];
        let rte = native::rte_ptr((pw[0]) as *mut _, rel_id)?;
        if (pg_op(22, ptr_u64(rte), 0, 1)? & 0xff) as u32 != RTE_RELATION {
            return Ok(false);
        }
        let mut h = PgAstBridge;
        if !rte_numeric_path_checked(&mut h, ptr_u64(rte), heap_att, ptr_u64(path))? {
            return Ok(false);
        }
        let host = native::relation_ptr(12, pw[3], ACCESS_SHARE_LOCK as u64)?;
        let paths_bms = native::change_ptr(i64::from(leaf) as u64, 1, 0, 0)?;
        let exact = native::json_bool(
            3,
            pw[5],
            0,
            ptr_u64(host),
            u64::from(is_table),
            ptr_u64(paths_bms),
            0,
        )?;
        bms_free(paths_bms)?;
        leaf::unlock_relation(host, NO_LOCK as u64)?;
        Ok(exact)
    }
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
    let p1 = native::json_raw(1, ptr_u64(p), 0, 0, 0, 0, 0)?;
    if attno >= SIFT_AGG_JMEMBER_VATT {
        leaf::member_column(p1[0], i64::from(attno) as u64, (&raw mut c).cast())?;
    } else if (SIFT_AGG_JF8_VATT..SIFT_AGG_JB_VATT).contains(&attno) {
        let leaf = (attno - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN;
        let schema = native::json_raw(0, ptr_u64(p), 0, 0, 0, 0, 0)?[7];
        if schema == 0 || leaf < 0 {
            return Ok(false);
        }
        let dw = native::json_raw(8, schema, leaf as u64, 0, 0, 0, 0)?;
        if leaf >= dw[0] as i32 {
            return Ok(false);
        }
        leaf::virtual_column(
            i64::from(attno) as u64,
            dw[1],
            FLOAT8OID,
            0,
            (&raw mut c).cast(),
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

pub fn quiet_param_impl(n: *const c_void) -> Result<*mut c_void, SiftError> {
    native::parameter_ptr(
        0,
        1,
        pg_op(6, ptr_u64(n), 0, 0)?,
        pg_op(6, ptr_u64(n), 0, 1)?,
        pg_op(6, ptr_u64(n), 0, 2)?,
    )
}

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
        let spec_p = u64_ptr::<CSiftAggSpec>(native::json_raw(1, ptr_u64(p), 0, 0, 0, 0, 0)?[0]);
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
                    let jv = native::json_ptr(7, ptr_u64(p), ptr_u64(n), 0, 0, 0, 0)?;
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

pub unsafe fn sift_agg_var_level_rte(v: *const c_void, stack: *mut *mut c_void) -> *const c_void {
    ile_pg_entry!(ptr::null(), {
        let mut h = PgAstBridge;
        // SAFETY: `stack` is writable.
        let mut stk = unsafe { ptr_u64(*stack) };
        let rte = resolve_var_level_rte(&mut h, ptr_u64(v), &mut stk)?;
        unsafe { *stack = u64_ptr(stk) };
        Ok(u64_ptr::<c_void>(rte).cast_const())
    })
}

pub unsafe fn sift_agg_jsonb_rte_path_checked(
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
    root: *mut sift_abi::HostPlannerInfo,
    fact: *const c_void,
    fact_varno: u32,
    expr: *const c_void,
    want_type: *const c_char,
) -> bool {
    ile_pg_entry!(false, {
        if want_type.is_null() {
            return Ok(false);
        }
        let fact_relid = native::rel_info_raw(fact as *mut _)?[0] as u32;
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

pub unsafe extern "C" fn sift_agg_has_jsonb_srf(q: *const c_void) -> bool {
    ile_pg_entry!(false, {
        let mut h = PgAstBridge;
        query_has_jsonb_srf(&mut h, ptr_u64(q))
    })
}

pub unsafe fn sift_agg_strip_checked_jsonb_srfs(
    q: *mut c_void,
    stack: *const c_void,
    owner: *const c_void,
    body: *const c_void,
    cte_name: *const c_char,
) {
    ile_pg_entry!((), {
        strip_srfs(
            ptr_u64(q),
            ptr_u64(stack),
            ptr_u64(owner),
            ptr_u64(body),
            ptr_u64(cte_name),
        )
    })
}

pub(crate) fn strip_srfs(
    q: u64,
    stack: u64,
    owner: u64,
    body: u64,
    cte_name: u64,
) -> Result<(), sift_host::SiftError> {
    let cx = StripCheckedCtx {
        owner,
        body,
        cte_name,
    };
    strip_checked_srfs_query(&mut PgAstBridge, q, stack, &cx)
}
