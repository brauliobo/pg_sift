//! Rust replacement for `plan_extract.c`:
//! PG path disabled comparisons, single-pass `QueryIr` + `StoreCatalogSnapshot`
//! extraction, calendar grain & `date_trunc` extraction, fact compilation, and
//! DISTINCT / semi-scope rewrite helpers.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::planner_ir_ffi::ir_builder::{
    SiftRsRelDesc, sift_rs_catalog_add_store, sift_rs_catalog_drop, sift_rs_catalog_new,
    sift_rs_query_ir_add_const_expr, sift_rs_query_ir_add_cte, sift_rs_query_ir_add_existing_path,
    sift_rs_query_ir_add_node_expr, sift_rs_query_ir_add_qual, sift_rs_query_ir_add_rel,
    sift_rs_query_ir_add_sort_group, sift_rs_query_ir_add_target, sift_rs_query_ir_add_var_expr,
    sift_rs_query_ir_drop, sift_rs_query_ir_new,
};
use crate::planner_ir_ffi::qual_jsonb_ffi::{
    sift_rs_calendar_grain_step, sift_rs_calendar_grain_unit, sift_rs_date_trunc_unit,
};
use crate::planner_ir_ffi::{SiftRsCatalog, SiftRsPathCost, SiftRsQueryIr};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::{
    SiftPmLeafArgs, leaf_op, leaf_q, list_len, list_nth, node_kind, pg_str_eq_ci,
    sift_agg_rel_scannable, sift_agg_utc_zone, sift_pg_cost_params, sift_pg_path_disabled_nodes,
    sift_pg_plan_caps, strip_relabel_node,
};

pub(super) const CMD_SELECT: u64 = 1;
pub(super) const CMD_UTILITY: u64 = 6;
pub(super) const RTE_RELATION: u64 = 0;
pub(super) const RTE_SUBQUERY: u64 = 1;
pub(super) const RELOPT_JOINREL: u64 = 1;
pub(super) const AGG_REFUSE_WHERE: u64 = 3;

pub(super) const SIFT_QFLAG_HAS_AGGS: u32 = 1 << 0;
pub(super) const SIFT_QFLAG_HAS_WINDOWS: u32 = 1 << 1;
pub(super) const SIFT_QFLAG_HAS_SRFS: u32 = 1 << 2;
pub(super) const SIFT_QFLAG_HAS_RLS: u32 = 1 << 3;
pub(super) const SIFT_QFLAG_HAS_ROW_MARKS: u32 = 1 << 4;
pub(super) const SIFT_QFLAG_HAS_MODIFYING_CTE: u32 = 1 << 5;
pub(super) const SIFT_QFLAG_HAS_DISTINCT_ON: u32 = 1 << 6;
pub(super) const SIFT_QFLAG_HAS_SUBLINKS: u32 = 1 << 7;
pub(super) const SIFT_QFLAG_SERIALIZABLE: u32 = 1 << 8;
pub(super) const SIFT_QFLAG_FORCE_AGG: u32 = 1 << 9;
pub(super) const SIFT_QFLAG_IS_UTILITY: u32 = 1 << 12;

pub(super) const PG_CK_NUMBER: u8 = 0;
pub(super) const PG_CK_PLAIN: u8 = 1;
pub(super) const PG_CK_LOCAL: u8 = 2;
pub(super) const PG_CK_UTC: u8 = 3;
pub(super) const SIFT_AGG_CELL_DAY: i32 = 0x1;
pub(super) const SIFT_AGG_CELL_MONTH: i32 = 0x2;
pub(super) const SIFT_AGG_CELL_YEAR: i32 = 0x4;
pub(super) const ALL_CELLS: i32 = SIFT_AGG_CELL_DAY | SIFT_AGG_CELL_MONTH | SIFT_AGG_CELL_YEAR;

pub(super) const F_TIMEZONE_TEXT_TIMESTAMPTZ: u32 = 1159;
pub(super) const F_DATE_PART_TEXT_TIMESTAMPTZ: u32 = 1171;
pub(super) const F_TIMESTAMPTZ_DATE: u32 = 1174;
pub(super) const F_DATE_TIMESTAMPTZ: u32 = 1178;
pub(super) const F_DATE_TRUNC_TEXT_TIMESTAMPTZ: u32 = 1217;
pub(super) const F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT: u32 = 1284;
pub(super) const F_DATE_PART_TEXT_DATE: u32 = 1384;
pub(super) const F_DATE_TRUNC_TEXT_TIMESTAMP: u32 = 2020;
pub(super) const F_DATE_PART_TEXT_TIMESTAMP: u32 = 2021;
pub(super) const F_TIMESTAMP_DATE: u32 = 2024;
pub(super) const F_DATE_TIMESTAMP: u32 = 2029;
pub(super) const F_JSONB_ARRAY_LENGTH: u32 = 3207;
pub(super) const F_JSONB_TYPEOF: u32 = 3210;
pub(super) const F_JSONB_OBJECT_FIELD_TEXT: u32 = 3214;
pub(super) const F_JSONB_OBJECT_FIELD: u32 = 3478;
pub(super) const F_JSONB_EXISTS: u32 = 4047;
pub(super) const F_EXTRACT_TEXT_DATE: u32 = 6199;
pub(super) const F_EXTRACT_TEXT_TIMESTAMP: u32 = 6202;
pub(super) const F_EXTRACT_TEXT_TIMESTAMPTZ: u32 = 6203;

/* ---- 1. PG path disabled comparators ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pg_path_more_disabled(a: *const c_void, b: *const c_void) -> bool {
    // SAFETY: `sift_pg_path_disabled_nodes` is infallible and accepts null.
    unsafe { sift_pg_path_disabled_nodes(a) > sift_pg_path_disabled_nodes(b) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pg_path_less_disabled(a: *const c_void, b: *const c_void) -> bool {
    // SAFETY: `sift_pg_path_disabled_nodes` is infallible and accepts null.
    unsafe { sift_pg_path_disabled_nodes(a) < sift_pg_path_disabled_nodes(b) }
}

/* ---- 2. Single-Pass QueryIr + Catalog Extractor ---- */

fn extract_list_node_expr(
    ir: *mut SiftRsQueryIr,
    nid: u32,
    spec: (u32, u8, u8, u32, usize),
    al: *const c_void,
    next_pg_id: &mut u32,
    depth: c_int,
) -> Result<u32, SiftError> {
    let (typid, kind, sub, opno, max_args) = spec;
    let mut args = [0u32; 8];
    let n = (list_len(al) as usize).min(max_args.min(8));
    for (i, slot) in args.iter_mut().enumerate().take(n) {
        *slot = extract_expr_ir(ir, list_nth(al, i as c_int), next_pg_id, depth + 1)?;
    }
    // SAFETY: `ir` is valid.
    Ok(unsafe {
        sift_rs_query_ir_add_node_expr(
            ir,
            nid,
            typid,
            0,
            0.0,
            kind,
            sub,
            opno,
            args.as_ptr(),
            n as u32,
            0,
        )
    })
}

pub(super) fn extract_expr_ir(
    ir: *mut SiftRsQueryIr,
    node: *const c_void,
    next_pg_id: &mut u32,
    depth: i32,
) -> Result<u32, SiftError> {
    let nid = *next_pg_id;
    *next_pg_id += 1;
    if node.is_null() || depth > 16 {
        // SAFETY: `ir` is valid.
        return Ok(unsafe {
            sift_rs_query_ir_add_const_expr(ir, nid, 0, 0, 0, 0.0, ptr::null(), 0)
        });
    }
    let node = strip_relabel_node(node);
    match node_kind(node) {
        1 => {
            let mut vi = [0u64; 6];
            let _ = leaf_q(2, node, vi.as_mut_ptr().cast(), 3);
            // SAFETY: `ir` is valid.
            Ok(unsafe {
                sift_rs_query_ir_add_var_expr(
                    ir,
                    nid,
                    vi[3] as u32,
                    vi[4] as i64 as i32,
                    vi[5] as u32,
                    0,
                    vi[0] as u32,
                    vi[1] as i64 as i16,
                    vi[2] as u16,
                )
            })
        }
        2 => {
            let mut c = [0u64; 4];
            let _ = leaf_q(2, node, c.as_mut_ptr().cast(), 0);
            let typ = c[1] as u32;
            if c[0] != 0 {
                // SAFETY: `ir` is valid.
                return Ok(unsafe {
                    sift_rs_query_ir_add_const_expr(ir, nid, typ, 0, 0, 0.0, ptr::null(), 0)
                });
            }
            if typ == BOOLOID {
                // SAFETY: `ir` is valid.
                return Ok(unsafe {
                    sift_rs_query_ir_add_const_expr(
                        ir,
                        nid,
                        typ,
                        1,
                        i64::from(c[3] != 0),
                        0.0,
                        ptr::null(),
                        0,
                    )
                });
            }
            if matches!(
                typ,
                INT2OID | INT4OID | DATEOID | INT8OID | TIMESTAMPOID | TIMESTAMPTZOID
            ) {
                // SAFETY: `ir` is valid.
                return Ok(unsafe {
                    sift_rs_query_ir_add_const_expr(
                        ir,
                        nid,
                        typ,
                        2,
                        c[3] as i64,
                        0.0,
                        ptr::null(),
                        0,
                    )
                });
            }
            if typ == FLOAT8OID {
                // SAFETY: `ir` is valid.
                return Ok(unsafe {
                    sift_rs_query_ir_add_const_expr(
                        ir,
                        nid,
                        typ,
                        3,
                        0,
                        f64::from_bits(c[3]),
                        ptr::null(),
                        0,
                    )
                });
            }
            if typ == TEXTOID {
                let mut a = SiftPmLeafArgs::default();
                a.i[0] = 14;
                a.u[0] = c[2];
                leaf_op(6, &mut a)?;
                let sp = a.u[0] as usize as *mut c_char;
                // SAFETY: `sp` is a valid C string from `TextDatumGetCString`.
                let len = unsafe { CStr::from_ptr(sp) }.to_bytes().len();
                // SAFETY: `ir` and `sp` are valid.
                let id =
                    unsafe { sift_rs_query_ir_add_const_expr(ir, nid, typ, 4, 0, 0.0, sp, len) };
                // SAFETY: `sp` was palloc'd.
                unsafe { sift_host_free(sp.cast()) };
                return Ok(id);
            }
            // SAFETY: `ir` is valid.
            Ok(unsafe { sift_rs_query_ir_add_const_expr(ir, nid, typ, 0, 0, 0.0, ptr::null(), 0) })
        }
        6 => {
            let mut pa = [0u64; 3];
            let _ = leaf_q(2, node, pa.as_mut_ptr().cast(), 4);
            // SAFETY: `ir` is valid.
            Ok(unsafe {
                sift_rs_query_ir_add_node_expr(
                    ir,
                    nid,
                    pa[0] as u32,
                    0,
                    0.0,
                    5,
                    pa[1] as u8,
                    pa[2] as u32,
                    ptr::null(),
                    0,
                    0,
                )
            })
        }
        7 => {
            let mut nt = [0u64; 2];
            let _ = leaf_q(2, node, nt.as_mut_ptr().cast(), 5);
            let arg = extract_expr_ir(ir, nt[0] as usize as *const c_void, next_pg_id, depth + 1)?;
            // SAFETY: `ir` is valid.
            Ok(unsafe {
                sift_rs_query_ir_add_node_expr(
                    ir,
                    nid,
                    BOOLOID,
                    0,
                    0.0,
                    4,
                    u8::from(nt[1] != 0),
                    0,
                    &arg,
                    1,
                    0,
                )
            })
        }
        8 => {
            let mut be = [0u64; 2];
            let _ = leaf_q(2, node, be.as_mut_ptr().cast(), 6);
            let spec = (BOOLOID, 3, be[0] as u8, 0, 8);
            extract_list_node_expr(
                ir,
                nid,
                spec,
                be[1] as usize as *const c_void,
                next_pg_id,
                depth,
            )
        }
        9 => {
            let mut ar = [0u64; 5];
            let _ = leaf_q(2, node, ar.as_mut_ptr().cast(), 7);
            let al = ar[1] as usize as *const c_void;
            let mut args = [0u32; 4];
            let mut n = 0usize;
            for i in 0..list_len(al) {
                if n >= args.len() {
                    break;
                }
                let mut te = [0u64; 5];
                let _ = leaf_q(4, list_nth(al, i), te.as_mut_ptr().cast(), 2);
                if te[2] == 0 {
                    args[n] = extract_expr_ir(
                        ir,
                        te[0] as usize as *const c_void,
                        next_pg_id,
                        depth + 1,
                    )?;
                    n += 1;
                }
            }
            // SAFETY: `ir` is valid.
            Ok(unsafe {
                sift_rs_query_ir_add_node_expr(
                    ir,
                    nid,
                    ar[2] as u32,
                    0,
                    0.0,
                    6,
                    if ar[3] != 0 { 0 } else { 13 },
                    ar[4] as u32,
                    args.as_ptr(),
                    n as u32,
                    0,
                )
            })
        }
        4 => {
            let mut oi = [0u64; 4];
            let _ = leaf_q(2, node, oi.as_mut_ptr().cast(), 2);
            let spec = (oi[2] as u32, 1, 0, oi[0] as u32, 2);
            let al = oi[3] as usize as *const c_void;
            extract_list_node_expr(ir, nid, spec, al, next_pg_id, depth)
        }
        3 => {
            let mut fi = [0u64; 5];
            let _ = leaf_q(2, node, fi.as_mut_ptr().cast(), 1);
            let fid = fi[0] as u32;
            let builtin = match fid {
                F_DATE_TRUNC_TEXT_TIMESTAMP
                | F_DATE_TRUNC_TEXT_TIMESTAMPTZ
                | F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT => 1,
                F_JSONB_OBJECT_FIELD_TEXT => 3,
                F_JSONB_OBJECT_FIELD => 4,
                F_JSONB_TYPEOF => 5,
                F_JSONB_EXISTS => 6,
                F_JSONB_ARRAY_LENGTH => 7,
                _ => 0,
            };
            let al = fi[4] as usize as *const c_void;
            let mut args = [0u32; 4];
            let n = (list_len(al) as usize).min(args.len());
            for (i, slot) in args.iter_mut().enumerate().take(n) {
                *slot = extract_expr_ir(ir, list_nth(al, i as c_int), next_pg_id, depth + 1)?;
            }
            // SAFETY: `ir` is valid.
            Ok(unsafe {
                sift_rs_query_ir_add_node_expr(
                    ir,
                    nid,
                    fi[1] as u32,
                    0,
                    0.0,
                    0,
                    builtin,
                    fid,
                    args.as_ptr(),
                    n as u32,
                    0,
                )
            })
        }
        _ => {
            let mut et = SiftPmLeafArgs::default();
            et.i[0] = 5;
            et.p[0] = node.cast_mut();
            leaf_op(6, &mut et)?;
            // SAFETY: `ir` is valid.
            Ok(unsafe {
                sift_rs_query_ir_add_node_expr(
                    ir,
                    nid,
                    et.u[0] as u32,
                    0,
                    0.0,
                    7,
                    0,
                    0,
                    ptr::null(),
                    0,
                    0,
                )
            })
        }
    }
}

pub(super) fn cstr_len(p: *const c_char) -> usize {
    if p.is_null() {
        0
    } else {
        // SAFETY: `p` is a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(p) }.to_bytes().len()
    }
}

pub(super) fn extract_query_ir_impl(
    root: *const c_void,
    parse: *const c_void,
    rel: *const c_void,
    hook_stage: u8,
    upper_kind: u8,
    catalog_out: *mut *mut SiftRsCatalog,
) -> Result<*mut SiftRsQueryIr, SiftError> {
    // SAFETY: PG version/cost getters are infallible.
    let caps = unsafe { sift_pg_plan_caps() };
    let cost_params = unsafe { sift_pg_cost_params() };
    let mut rinfo = [0u64; 5];
    let _ = leaf_q(4, root, rinfo.as_mut_ptr().cast(), 3);
    let q = if !parse.is_null() {
        parse
    } else {
        rinfo[0] as usize as *const c_void
    };
    let qlevel = rinfo[1] as u16;
    let mut qflags = 0u32;
    let mut qi = [0u64; 8];
    let mut agg_scope = false;
    if !q.is_null() {
        let _ = leaf_q(4, q, qi.as_mut_ptr().cast(), 0);
        let fl = qi[1];
        agg_scope = (fl & 65536) != 0;
        if qi[0] == CMD_UTILITY {
            qflags |= SIFT_QFLAG_IS_UTILITY;
        }
        if (fl & 1024) != 0 {
            qflags |= SIFT_QFLAG_HAS_AGGS;
        }
        if (fl & 16) != 0 {
            qflags |= SIFT_QFLAG_HAS_WINDOWS;
        }
        if (fl & 4096) != 0 {
            qflags |= SIFT_QFLAG_HAS_SRFS;
        }
        if (fl & 512) != 0 {
            qflags |= SIFT_QFLAG_HAS_RLS;
        }
        if (fl & 1) != 0 {
            qflags |= SIFT_QFLAG_HAS_ROW_MARKS;
        }
        if (fl & 2) != 0 {
            qflags |= SIFT_QFLAG_HAS_MODIFYING_CTE;
        }
        if (fl & 2048) != 0 {
            qflags |= SIFT_QFLAG_HAS_DISTINCT_ON;
        }
        if (fl & 8) != 0 {
            qflags |= SIFT_QFLAG_HAS_SUBLINKS;
        }
        if (fl & 16384) != 0 {
            qflags |= SIFT_QFLAG_SERIALIZABLE;
        }
        if (fl & 131072) != 0 {
            qflags |= SIFT_QFLAG_FORCE_AGG;
        }
    }
    // SAFETY: `caps` and `cost_params` are valid.
    let ir = unsafe {
        sift_rs_query_ir_new(hook_stage, upper_kind, qlevel, qflags, &caps, &cost_params)
    };
    let cat = sift_rs_catalog_new();
    let mut next_pg_id = 1u32;

    let res = (|| -> Result<(), SiftError> {
        if !q.is_null() {
            let rtable = qi[2] as usize as *const c_void;
            let sra_sz = rinfo[2] as usize;
            let sra = rinfo[3] as usize as *const *const c_void;
            let nrte = list_len(rtable);
            for i in 0..nrte {
                let rte = list_nth(rtable, i);
                let mut ri = [0u64; 7];
                let _ = leaf_q(4, rte, ri.as_mut_ptr().cast(), 1);
                let rti = (i + 1) as u32;
                let srel = if !sra.is_null() && (rti as usize) < sra_sz {
                    // SAFETY: `rti < simple_rel_array_size`.
                    unsafe { *sra.add(rti as usize) }
                } else {
                    ptr::null()
                };
                // SAFETY: POD zero init.
                let mut desc: SiftRsRelDesc = unsafe { core::mem::zeroed() };
                desc.rti = rti;
                desc.rte_kind = (ri[0] as u8).min(8);
                desc.rel_oid = if ri[0] == RTE_RELATION {
                    ri[1] as u32
                } else {
                    0
                };
                desc.is_inh_parent = (ri[2] & 4) != 0;
                desc.has_security_barrier = (ri[2] & 8) != 0;
                desc.has_tablesample = (ri[2] & 16) != 0;
                desc.cte_levelsup = ri[3] as u16;
                if !srel.is_null() {
                    let mut sr = [0u64; 12];
                    let _ = leaf_q(4, srel, sr.as_mut_ptr().cast(), 4);
                    desc.pg_rows = f64::from_bits(sr[0]);
                    desc.pg_tuples = f64::from_bits(sr[1]);
                    desc.pg_pages = f64::from_bits(sr[2]);
                    desc.allvis_frac = f64::from_bits(sr[3]);
                    desc.reltarget_width = sr[4] as i64 as i32;
                    desc.is_partitioned = sr[5] != 0;
                    desc.lateral_relid_mask = sr[11];
                    let ctp = sr[6] as usize as *const c_void;
                    if !ctp.is_null() {
                        let mut cpi = [0u64; 6];
                        let _ = leaf_q(4, ctp, cpi.as_mut_ptr().cast(), 8);
                        desc.cheapest_cost = SiftRsPathCost {
                            disabled_nodes: cpi[4] as i64 as i32,
                            startup: f64::from_bits(cpi[2]),
                            total: f64::from_bits(cpi[3]),
                        };
                    }
                }
                // SAFETY: pure lookup.
                if ri[0] == RTE_RELATION
                    && desc.rel_oid != 0
                    && unsafe { sift_agg_rel_scannable(desc.rel_oid) }
                {
                    // SAFETY: `cat` is valid.
                    let idx_id = unsafe {
                        sift_rs_catalog_add_store(
                            cat,
                            desc.rel_oid,
                            desc.rel_oid,
                            false,
                            true,
                            agg_scope,
                            agg_scope,
                            if desc.pg_tuples > 0.0 {
                                desc.pg_tuples
                            } else {
                                1.0
                            },
                            1,
                            ptr::null(),
                            ptr::null(),
                            0,
                        )
                    };
                    desc.has_sift_source = true;
                    desc.sift_source_oid = desc.rel_oid;
                    desc.sift_index_id = idx_id;
                }
                let name = ri[4] as usize as *const c_char;
                let cname = ri[5] as usize as *const c_char;
                // SAFETY: `ir`, `desc`, `name`, `cname` are valid.
                let _ = unsafe {
                    sift_rs_query_ir_add_rel(
                        ir,
                        &desc,
                        name,
                        cstr_len(name),
                        cname,
                        cstr_len(cname),
                    )
                };
            }
            let ctes = qi[4] as usize as *const c_void;
            for i in 0..list_len(ctes) {
                let mut ci = [0u64; 5];
                let _ = leaf_q(4, list_nth(ctes, i), ci.as_mut_ptr().cast(), 5);
                let cq = ci[4] as usize as *const c_void;
                let (mut has_scan, mut dim_like) = (false, false);
                if !cq.is_null() && node_kind(cq) == 11 {
                    let mut bqi = [0u64; 8];
                    let _ = leaf_q(4, cq, bqi.as_mut_ptr().cast(), 0);
                    dim_like = (bqi[1] & 1024) == 0 && (bqi[1] & 8192) == 0;
                    let brt = bqi[2] as usize as *const c_void;
                    for j in 0..list_len(brt) {
                        let mut bri = [0u64; 7];
                        let _ = leaf_q(4, list_nth(brt, j), bri.as_mut_ptr().cast(), 1);
                        // SAFETY: pure lookup.
                        if bri[0] == RTE_RELATION
                            && unsafe { sift_agg_rel_scannable(bri[1] as u32) }
                        {
                            has_scan = true;
                            break;
                        }
                    }
                }
                let cname = ci[0] as usize as *const c_char;
                // SAFETY: `ir` and `cname` are valid.
                unsafe {
                    sift_rs_query_ir_add_cte(
                        ir,
                        cname,
                        cstr_len(cname),
                        ci[1] != 0,
                        ci[2] as u8,
                        ci[3] as u32,
                        dim_like,
                        false,
                        has_scan,
                        false,
                        false,
                        100.0,
                    );
                }
            }
            let tlist = qi[3] as usize as *const c_void;
            for i in 0..list_len(tlist) {
                let mut te = [0u64; 5];
                let _ = leaf_q(4, list_nth(tlist, i), te.as_mut_ptr().cast(), 2);
                let eid = extract_expr_ir(ir, te[0] as usize as *const c_void, &mut next_pg_id, 0)?;
                let tname = te[4] as usize as *const c_char;
                // SAFETY: `ir` and `tname` are valid.
                unsafe {
                    sift_rs_query_ir_add_target(
                        ir,
                        te[1] as i64 as i16,
                        eid,
                        te[2] != 0,
                        te[3] as u32,
                        tname,
                        cstr_len(tname),
                    );
                }
            }
            let gcl = qi[5] as usize as *const c_void;
            for i in 0..list_len(gcl) {
                let mut sg = [0u64; 5];
                let _ = leaf_q(4, list_nth(gcl, i), sg.as_mut_ptr().cast(), 6);
                // SAFETY: `ir` is valid.
                unsafe {
                    sift_rs_query_ir_add_sort_group(
                        ir,
                        0,
                        sg[0] as u32,
                        false,
                        0,
                        sg[1] as u32,
                        sg[2] as u32,
                        false,
                        sg[3] != 0,
                        sg[4] != 0,
                    );
                }
            }
        }
        if !rel.is_null() {
            let mut sr = [0u64; 12];
            let _ = leaf_q(4, rel, sr.as_mut_ptr().cast(), 4);
            let bris = sr[7] as usize as *const c_void;
            for i in 0..list_len(bris) {
                let mut rii = [0u64; 3];
                let _ = leaf_q(4, list_nth(bris, i), rii.as_mut_ptr().cast(), 7);
                let eid =
                    extract_expr_ir(ir, rii[0] as usize as *const c_void, &mut next_pg_id, 0)?;
                let qid = next_pg_id;
                next_pg_id += 1;
                // SAFETY: `ir` is valid.
                let _ = unsafe {
                    sift_rs_query_ir_add_qual(ir, qid, eid, rii[1], false, rii[2] != 0, i as u32)
                };
            }
            let plist = sr[8] as usize as *const c_void;
            for i in 0..list_len(plist) {
                let path = list_nth(plist, i);
                let mut pti = [0u64; 6];
                let _ = leaf_q(4, path, pti.as_mut_ptr().cast(), 8);
                let pk = node_kind(path);
                let pid = next_pg_id;
                next_pg_id += 1;
                // SAFETY: `ir` is valid.
                unsafe {
                    sift_rs_query_ir_add_existing_path(
                        ir,
                        pid,
                        pk == 14,
                        pti[5] != 0,
                        pk == 15,
                        SiftRsPathCost {
                            disabled_nodes: pti[4] as i64 as i32,
                            startup: f64::from_bits(pti[2]),
                            total: f64::from_bits(pti[3]),
                        },
                        f64::from_bits(pti[0]),
                    );
                }
            }
        }
        Ok(())
    })();

    if let Err(e) = res {
        // SAFETY: drop handles on error.
        unsafe {
            sift_rs_query_ir_drop(ir);
            sift_rs_catalog_drop(cat);
        }
        return Err(e);
    }
    if !catalog_out.is_null() {
        // SAFETY: `catalog_out` is writable.
        unsafe { *catalog_out = cat };
    } else {
        // SAFETY: caller doesn't want catalog.
        unsafe { sift_rs_catalog_drop(cat) };
    }
    Ok(ir)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pg_extract_query_ir(
    root: *const c_void,
    parse: *const c_void,
    rel: *const c_void,
    hook_stage: u8,
    upper_kind: u8,
    catalog_out: *mut *mut SiftRsCatalog,
) -> *mut SiftRsQueryIr {
    let mut out = ptr::null_mut();
    super::pg_call(|| {
        out = extract_query_ir_impl(root, parse, rel, hook_stage, upper_kind, catalog_out)?;
        Ok(())
    });
    out
}

pub use super::plan_extract_grain::*;
