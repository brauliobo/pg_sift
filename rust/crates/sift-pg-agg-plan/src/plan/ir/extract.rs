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

use crate::c::sift_host_free;
use crate::plan::abi::ir::{SiftRsCatalog, SiftRsPathCost, SiftRsQueryIr};
use crate::plan::ir::builder::{
    SiftRsRelDesc, sift_rs_catalog_add_store, sift_rs_catalog_drop, sift_rs_catalog_new,
    sift_rs_query_ir_add_const_expr, sift_rs_query_ir_add_cte, sift_rs_query_ir_add_existing_path,
    sift_rs_query_ir_add_node_expr, sift_rs_query_ir_add_qual, sift_rs_query_ir_add_rel,
    sift_rs_query_ir_add_sort_group, sift_rs_query_ir_add_target, sift_rs_query_ir_add_var_expr,
    sift_rs_query_ir_drop, sift_rs_query_ir_new,
};

use crate::ile::keys_src::sift_agg_rel_scannable;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::pg::planner::Request;
use crate::plan::bridge::support::leaf_q;
use crate::plan::bridge::support::list_len;
use crate::plan::bridge::support::list_nth;
use crate::plan::bridge::support::node_kind;
use crate::plan::bridge::support::sift_pg_cost_params;
use crate::plan::bridge::support::sift_pg_path_disabled_nodes;
use crate::plan::bridge::support::sift_pg_plan_caps;
use crate::plan::bridge::support::strip_relabel_node;

pub use crate::plan::consts::AGG_REFUSE_WHERE_WORD as AGG_REFUSE_WHERE;
pub use crate::plan::consts::F_JSONB_TYPEOF;
pub use crate::plan::consts::{
    CMD_SELECT, CMD_UTILITY, F_DATE_PART_TEXT_DATE, F_DATE_PART_TEXT_TIMESTAMP,
    F_DATE_PART_TEXT_TIMESTAMPTZ, F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ,
    F_DATE_TRUNC_TEXT_TIMESTAMP, F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT,
    F_EXTRACT_TEXT_DATE, F_EXTRACT_TEXT_TIMESTAMP, F_EXTRACT_TEXT_TIMESTAMPTZ,
    F_JSONB_ARRAY_LENGTH, F_JSONB_EXISTS, F_JSONB_OBJECT_FIELD, F_JSONB_OBJECT_FIELD_TEXT,
    F_TIMESTAMP_DATE, RELOPT_JOINREL, RTE_RELATION_WORD as RTE_RELATION,
    RTE_SUBQUERY_WORD as RTE_SUBQUERY,
};

pub const SIFT_QFLAG_HAS_AGGS: u32 = 1 << 0;
pub const SIFT_QFLAG_HAS_WINDOWS: u32 = 1 << 1;
pub const SIFT_QFLAG_HAS_SRFS: u32 = 1 << 2;
pub const SIFT_QFLAG_HAS_RLS: u32 = 1 << 3;
pub const SIFT_QFLAG_HAS_ROW_MARKS: u32 = 1 << 4;
pub const SIFT_QFLAG_HAS_MODIFYING_CTE: u32 = 1 << 5;
pub const SIFT_QFLAG_HAS_DISTINCT_ON: u32 = 1 << 6;
pub const SIFT_QFLAG_HAS_SUBLINKS: u32 = 1 << 7;
pub const SIFT_QFLAG_SERIALIZABLE: u32 = 1 << 8;
pub const SIFT_QFLAG_FORCE_AGG: u32 = 1 << 9;
pub const SIFT_QFLAG_IS_UTILITY: u32 = 1 << 12;

pub const PG_CK_NUMBER: u8 = 0;
pub const PG_CK_PLAIN: u8 = 1;
pub const PG_CK_LOCAL: u8 = 2;
pub const PG_CK_UTC: u8 = 3;
pub use crate::plan::qual::normalize::CELL_ALL as ALL_CELLS;
pub use sift_abi::agg::CELL_DAY as SIFT_AGG_CELL_DAY;
pub use sift_abi::agg::CELL_MONTH as SIFT_AGG_CELL_MONTH;
pub use sift_abi::agg::CELL_YEAR as SIFT_AGG_CELL_YEAR;

pub const F_TIMEZONE_TEXT_TIMESTAMPTZ: u32 = 1159;
#[allow(unused_imports)]
pub use crate::abi::consts::F_TIMESTAMPTZ_DATE;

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
    al: *const sift_abi::PgList,
    next_pg_id: &mut u32,
    depth: c_int,
) -> Result<u32, SiftError> {
    let (typid, kind, sub, opno, max_args) = spec;
    let mut args = [0u32; 8];
    let n = (list_len(al.cast()) as usize).min(max_args.min(8));
    for (i, slot) in args.iter_mut().enumerate().take(n) {
        *slot = extract_expr_ir(ir, list_nth(al.cast(), i as c_int), next_pg_id, depth + 1)?;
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

pub fn extract_expr_ir(
    ir: *mut SiftRsQueryIr,
    node: *const c_void,
    next_pg_id: &mut u32,
    depth: i32,
) -> Result<u32, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let nid = *next_pg_id;
        *next_pg_id += 1;
        if node.is_null() || depth > 16 {
            return Ok(sift_rs_query_ir_add_const_expr(
                ir,
                nid,
                0,
                0,
                0,
                0.0,
                ptr::null(),
                0,
            ));
        }
        let node = strip_relabel_node(node);
        match node_kind(node) {
            1 => {
                let mut vi = [0u64; 6];
                let _ = leaf_q(2, node, vi.as_mut_ptr().cast(), 3);
                Ok(sift_rs_query_ir_add_var_expr(
                    ir,
                    nid,
                    vi[3] as u32,
                    vi[4] as i64 as i32,
                    vi[5] as u32,
                    0,
                    vi[0] as u32,
                    vi[1] as i64 as i16,
                    vi[2] as u16,
                ))
            }
            2 => {
                let mut c = [0u64; 4];
                let _ = leaf_q(2, node, c.as_mut_ptr().cast(), 0);
                let typ = c[1] as u32;
                if c[0] != 0 {
                    return Ok(sift_rs_query_ir_add_const_expr(
                        ir,
                        nid,
                        typ,
                        0,
                        0,
                        0.0,
                        ptr::null(),
                        0,
                    ));
                }
                if typ == BOOLOID {
                    return Ok(sift_rs_query_ir_add_const_expr(
                        ir,
                        nid,
                        typ,
                        1,
                        i64::from(c[3] != 0),
                        0.0,
                        ptr::null(),
                        0,
                    ));
                }
                if matches!(
                    typ,
                    INT2OID | INT4OID | DATEOID | INT8OID | TIMESTAMPOID | TIMESTAMPTZOID
                ) {
                    return Ok(sift_rs_query_ir_add_const_expr(
                        ir,
                        nid,
                        typ,
                        2,
                        c[3] as i64,
                        0.0,
                        ptr::null(),
                        0,
                    ));
                }
                if typ == FLOAT8OID {
                    return Ok(sift_rs_query_ir_add_const_expr(
                        ir,
                        nid,
                        typ,
                        3,
                        0,
                        f64::from_bits(c[3]),
                        ptr::null(),
                        0,
                    ));
                }
                if typ == TEXTOID {
                    let mut a = planner::TextDatumGetCstring::default();

                    a.value0 = c[2];
                    a.execute()?;
                    let sp = a.value0 as usize as *mut c_char;
                    let len = CStr::from_ptr(sp).to_bytes().len();
                    let id = sift_rs_query_ir_add_const_expr(ir, nid, typ, 4, 0, 0.0, sp, len);
                    sift_host_free(sp);
                    return Ok(id);
                }
                Ok(sift_rs_query_ir_add_const_expr(
                    ir,
                    nid,
                    typ,
                    0,
                    0,
                    0.0,
                    ptr::null(),
                    0,
                ))
            }
            6 => {
                let mut pa = [0u64; 3];
                let _ = leaf_q(2, node, pa.as_mut_ptr().cast(), 4);
                Ok(sift_rs_query_ir_add_node_expr(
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
                ))
            }
            7 => {
                let mut nt = [0u64; 2];
                let _ = leaf_q(2, node, nt.as_mut_ptr().cast(), 5);
                let arg =
                    extract_expr_ir(ir, nt[0] as usize as *const c_void, next_pg_id, depth + 1)?;
                Ok(sift_rs_query_ir_add_node_expr(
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
                ))
            }
            8 => {
                let mut be = [0u64; 2];
                let _ = leaf_q(2, node, be.as_mut_ptr().cast(), 6);
                let spec = (BOOLOID, 3, be[0] as u8, 0, 8);
                extract_list_node_expr(
                    ir,
                    nid,
                    spec,
                    be[1] as usize as *const sift_abi::PgList,
                    next_pg_id,
                    depth,
                )
            }
            9 => {
                let mut ar = [0u64; 5];
                let _ = leaf_q(2, node, ar.as_mut_ptr().cast(), 7);
                let al = ar[1] as usize as *const sift_abi::PgList;
                let mut args = [0u32; 4];
                let mut n = 0usize;
                for i in 0..list_len(al.cast()) {
                    if n >= args.len() {
                        break;
                    }
                    let mut te = [0u64; 5];
                    let _ = leaf_q(4, list_nth(al.cast(), i), te.as_mut_ptr().cast(), 2);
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
                Ok(sift_rs_query_ir_add_node_expr(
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
                ))
            }
            4 => {
                let mut oi = [0u64; 4];
                let _ = leaf_q(2, node, oi.as_mut_ptr().cast(), 2);
                let spec = (oi[2] as u32, 1, 0, oi[0] as u32, 2);
                let al = oi[3] as usize as *const sift_abi::PgList;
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
                let al = fi[4] as usize as *const sift_abi::PgList;
                let mut args = [0u32; 4];
                let n = (list_len(al.cast()) as usize).min(args.len());
                for (i, slot) in args.iter_mut().enumerate().take(n) {
                    *slot = extract_expr_ir(
                        ir,
                        list_nth(al.cast(), i as c_int),
                        next_pg_id,
                        depth + 1,
                    )?;
                }
                Ok(sift_rs_query_ir_add_node_expr(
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
                ))
            }
            _ => {
                let mut et = planner::ExprType::default();

                et.arg0 = node.cast_mut();
                et.execute()?;
                Ok(sift_rs_query_ir_add_node_expr(
                    ir,
                    nid,
                    et.value0 as u32,
                    0,
                    0.0,
                    7,
                    0,
                    0,
                    ptr::null(),
                    0,
                    0,
                ))
            }
        }
    }
}

pub fn cstr_len(p: *const c_char) -> usize {
    if p.is_null() {
        0
    } else {
        // SAFETY: `p` is a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(p) }.to_bytes().len()
    }
}

pub fn extract_query_ir_impl(
    root: *const sift_abi::HostPlannerInfo,
    parse: *const c_void,
    rel: *const c_void,
    hook_stage: u8,
    upper_kind: u8,
    catalog_out: *mut *mut SiftRsCatalog,
) -> Result<*mut SiftRsQueryIr, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let caps = sift_pg_plan_caps();
        let cost_params = sift_pg_cost_params();
        let mut rinfo = [0u64; 5];
        let _ = leaf_q(4, root.cast(), rinfo.as_mut_ptr().cast(), 3);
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
        let ir = sift_rs_query_ir_new(hook_stage, upper_kind, qlevel, qflags, &caps, &cost_params);
        let cat = sift_rs_catalog_new();
        let mut next_pg_id = 1u32;

        let res = (|| -> Result<(), SiftError> {
            if !q.is_null() {
                let rtable = qi[2] as usize as *const sift_abi::PgList;
                let sra_sz = rinfo[2] as usize;
                let sra = rinfo[3] as usize as *const *const c_void;
                let nrte = list_len(rtable.cast());
                for i in 0..nrte {
                    let rte = list_nth(rtable.cast(), i);
                    let mut ri = [0u64; 7];
                    let _ = leaf_q(4, rte, ri.as_mut_ptr().cast(), 1);
                    let rti = (i + 1) as u32;
                    let srel = if !sra.is_null() && (rti as usize) < sra_sz {
                        *sra.add(rti as usize)
                    } else {
                        ptr::null()
                    };
                    let mut desc: SiftRsRelDesc = core::mem::zeroed();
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
                    if ri[0] == RTE_RELATION
                        && desc.rel_oid != 0
                        && sift_agg_rel_scannable(desc.rel_oid)
                    {
                        let idx_id = sift_rs_catalog_add_store(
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
                        );
                        desc.has_sift_source = true;
                        desc.sift_source_oid = desc.rel_oid;
                        desc.sift_index_id = idx_id;
                    }
                    let name = ri[4] as usize as *const c_char;
                    let cname = ri[5] as usize as *const c_char;
                    let _ = sift_rs_query_ir_add_rel(
                        ir,
                        &desc,
                        name,
                        cstr_len(name),
                        cname,
                        cstr_len(cname),
                    );
                }
                let ctes = qi[4] as usize as *const sift_abi::PgList;
                for i in 0..list_len(ctes.cast()) {
                    let mut ci = [0u64; 5];
                    let _ = leaf_q(4, list_nth(ctes.cast(), i), ci.as_mut_ptr().cast(), 5);
                    let cq = ci[4] as usize as *const c_void;
                    let (mut has_scan, mut dim_like) = (false, false);
                    if !cq.is_null() && node_kind(cq) == 11 {
                        let mut bqi = [0u64; 8];
                        let _ = leaf_q(4, cq, bqi.as_mut_ptr().cast(), 0);
                        dim_like = (bqi[1] & 1024) == 0 && (bqi[1] & 8192) == 0;
                        let brt = bqi[2] as usize as *const sift_abi::PgList;
                        for j in 0..list_len(brt.cast()) {
                            let mut bri = [0u64; 7];
                            let _ = leaf_q(4, list_nth(brt.cast(), j), bri.as_mut_ptr().cast(), 1);
                            if bri[0] == RTE_RELATION && sift_agg_rel_scannable(bri[1] as u32) {
                                has_scan = true;
                                break;
                            }
                        }
                    }
                    let cname = ci[0] as usize as *const c_char;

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
                let tlist = qi[3] as usize as *const sift_abi::PgList;
                for i in 0..list_len(tlist.cast()) {
                    let mut te = [0u64; 5];
                    let _ = leaf_q(4, list_nth(tlist.cast(), i), te.as_mut_ptr().cast(), 2);
                    let eid =
                        extract_expr_ir(ir, te[0] as usize as *const c_void, &mut next_pg_id, 0)?;
                    let tname = te[4] as usize as *const c_char;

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
                let gcl = qi[5] as usize as *const sift_abi::PgList;
                for i in 0..list_len(gcl.cast()) {
                    let mut sg = [0u64; 5];
                    let _ = leaf_q(4, list_nth(gcl.cast(), i), sg.as_mut_ptr().cast(), 6);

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
            if !rel.is_null() {
                let mut sr = [0u64; 12];
                let _ = leaf_q(4, rel, sr.as_mut_ptr().cast(), 4);
                let bris = sr[7] as usize as *const sift_abi::PgList;
                for i in 0..list_len(bris.cast()) {
                    let mut rii = [0u64; 3];
                    let _ = leaf_q(4, list_nth(bris.cast(), i), rii.as_mut_ptr().cast(), 7);
                    let eid =
                        extract_expr_ir(ir, rii[0] as usize as *const c_void, &mut next_pg_id, 0)?;
                    let qid = next_pg_id;
                    next_pg_id += 1;
                    let _ = sift_rs_query_ir_add_qual(
                        ir,
                        qid,
                        eid,
                        rii[1],
                        false,
                        rii[2] != 0,
                        i as u32,
                    );
                }
                let plist = sr[8] as usize as *const sift_abi::PgList;
                for i in 0..list_len(plist.cast()) {
                    let path = list_nth(plist.cast(), i);
                    let mut pti = [0u64; 6];
                    let _ = leaf_q(4, path, pti.as_mut_ptr().cast(), 8);
                    let pk = node_kind(path);
                    let pid = next_pg_id;
                    next_pg_id += 1;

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
            Ok(())
        })();

        if let Err(e) = res {
            sift_rs_query_ir_drop(ir);
            sift_rs_catalog_drop(cat);

            return Err(e);
        }
        if !catalog_out.is_null() {
            *catalog_out = cat;
        } else {
            sift_rs_catalog_drop(cat);
        }
        Ok(ir)
    }
}

pub unsafe fn sift_pg_extract_query_ir(
    root: *const sift_abi::HostPlannerInfo,
    parse: *const c_void,
    rel: *const c_void,
    hook_stage: u8,
    upper_kind: u8,
    catalog_out: *mut *mut SiftRsCatalog,
) -> *mut SiftRsQueryIr {
    let mut out = ptr::null_mut();
    crate::plan::bridge::support::pg_call(|| {
        out = extract_query_ir_impl(root, parse, rel, hook_stage, upper_kind, catalog_out)?;
        Ok(())
    });
    out
}

pub use crate::plan::ir::extract_grain::*;
