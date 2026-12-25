//! Rust implementation of `source_rel` and `unique_key` migrated from
//! `src/host_pg/agg_exec_inset_keys.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::ile_pg_entry;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_agv_ffi::keys_src::sift_rs_table_spec_prune_adjust;
use crate::r3_core_ffi::host_cb::pg_op;
use crate::r3_f1_ws_ffi::abi_src::SiftAggInputC;

use super::pg_leaf::{
    ile_op, ile_op_bool, ile_op_f64, ile_op_ptr, ile_op_raw, list_len, list_nth, node_tag,
    pg_alloc_in, pg_globals, ptr_u64, u64_ptr,
};
use super::safety::{index_complete_impl, query_has_rls_root_impl, rel_security_ok_impl};
use super::util::{sift_agg_rel_owned, sift_agg_rel_row_frac};

const SIFT_OPEN_OPS: f64 = 40_000.0;
const ACCESS_SHARE_LOCK: u64 = 1;
const NO_LOCK: u64 = 0;
const RTE_RELATION: u32 = 0;
const RELKIND_RELATION: u32 = b'r' as u32;
const RELKIND_MATVIEW: u32 = b'm' as u32;
const RELKIND_PARTITIONED_TABLE: u64 = b'p' as u64;
const TAG_SEQ_SCAN: i32 = 77;
const TAG_INDEX_SCAN: i32 = 78;
const TAG_INDEX_ONLY_SCAN: i32 = 79;

/// C-ABI mirror of `SiftAggCostIn` (`src/agg/cost/cost.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct CSiftAggCostIn {
    open: f64,
    qual_row: f64,
    tuples: f64,
    rows: f64,
    pages: f64,
    f_prune: f64,
    row_frac: f64,
    groups: f64,
    f_join: f64,
    ncols_read: c_int,
    natts: c_int,
}

/// C-ABI mirror of `SiftAggRelSource` (`src/agg/source_rel.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRelSource {
    pub reloid: u32,
    pub heapoid: u32,
    pub is_table: bool,
    pub scan_relid: u32,
    pub input: SiftAggInputC,
    pub ix: *mut c_void,
    pub part_att: *const i16,
}

/// C-ABI mirror of `SiftAggKey` (`src/agg/unique_key.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggKey {
    pub expr: *const c_void,
    pub opno: u32,
    pub collid: u32,
    pub null_safe: bool,
}

/* ---- 1. source_rel ---- */

fn rel_scannable_impl(relid: u32) -> Result<bool, SiftError> {
    let col_am = ile_op_raw(107, &[])?[1] as u32;
    if ile_op_bool(125, &[8, u64::from(relid)])? {
        return Ok(true);
    }
    let rel = ile_op_ptr(125, &[0, u64::from(relid)])?;
    if rel.is_null() {
        return Ok(false);
    }
    let rm = ile_op_raw(125, &[14, ptr_u64(rel)])?;
    let mut found = false;
    if rm[0] != 0 && col_am != 0 {
        let ixs = ile_op_ptr(125, &[2, ptr_u64(rel)])?;
        for i in 0..list_len(ixs)? {
            let ix = ile_op(38, &[ptr_u64(ixs), 10, i as u64])?;
            if ile_op(125, &[9, ix])? as u32 == col_am && !ile_op_bool(125, &[10, ix])? {
                found = true;
                break;
            }
        }
    }
    if !found && rm[1] == RELKIND_PARTITIONED_TABLE {
        let chs = ile_op_ptr(125, &[5, u64::from(relid)])?;
        for i in 0..list_len(chs)? {
            let ch = ile_op(38, &[ptr_u64(chs), 10, i as u64])? as u32;
            if rel_scannable_impl(ch)? {
                found = true;
                break;
            }
        }
    }
    ile_op(125, &[1, ptr_u64(rel)])?;
    Ok(found)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rel_scannable(relid: u32) -> bool {
    ile_pg_entry!(false, { rel_scannable_impl(relid) })
}

fn rel_is_tbl(root: *mut c_void, rel: *mut c_void) -> Result<bool, SiftError> {
    let rti = ile_op_raw(204, &[ptr_u64(rel)])?[0];
    let rte = ile_op_ptr(207, &[ptr_u64(root), rti])?;
    let oid = pg_op(22, ptr_u64(rte), 0, 2)? as u32;
    // SAFETY: calls our own `sift_agg_rel_owned`.
    Ok(unsafe { sift_agg_rel_owned(oid, true) })
}

pub(crate) fn rel_has_source_impl(root: *mut c_void, rel: *mut c_void) -> Result<bool, SiftError> {
    if rel_is_tbl(root, rel)? {
        return Ok(true);
    }
    let ixs = u64_ptr::<c_void>(ile_op_raw(205, &[ptr_u64(rel)])?[0]);
    for i in 0..list_len(ixs)? {
        if ile_op_bool(224, &[0, ptr_u64(list_nth(ixs, i)?)])? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rel_has_source(root: *mut c_void, rel: *mut c_void) -> bool {
    ile_pg_entry!(false, { rel_has_source_impl(root, rel) })
}

pub(crate) fn base_rel_ok_impl(root: *mut c_void, rel: *mut c_void) -> Result<bool, SiftError> {
    let rw = ile_op_raw(37, &[ptr_u64(rel), 22])?;
    let r2 = ile_op_raw(225, &[0, ptr_u64(rel)])?;
    if rw[0] != 0
        || rw[1] != 0
        || r2[5] != 0
        || query_has_rls_root_impl(root)?
        || !rel_security_ok_impl(root, rel)?
    {
        return Ok(false);
    }
    let rti = ile_op_raw(204, &[ptr_u64(rel)])?[0];
    let rte = ile_op_ptr(207, &[ptr_u64(root), rti])?;
    let rfl = pg_op(22, ptr_u64(rte), 0, 1)?;
    let stored = (rfl & 0xff) as u32 == RTE_RELATION
        && matches!(
            ((rfl >> 8) & 0xff) as u32,
            RELKIND_RELATION | RELKIND_MATVIEW
        );
    let inh = ((rfl >> 16) & 1) != 0;
    let has_ts = ((rfl >> 18) & 1) != 0;
    Ok(stored && !inh && !has_ts && rel_has_source_impl(root, rel)?)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_base_rel_ok(root: *mut c_void, rel: *mut c_void) -> bool {
    ile_pg_entry!(false, { base_rel_ok_impl(root, rel) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_usable(s: *const CSiftAggRelSource) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: caller provides valid `s`.
        let sr = unsafe { &*s };
        Ok(sr.is_table || index_complete_impl(sr.ix)?)
    })
}

fn qual_cols(rel: *mut c_void, key: i16) -> Result<*mut c_void, SiftError> {
    let fl_low = ile_op_raw(28, &[])?[0] as i64 as i32;
    let mut cols = if key > 0 {
        ile_op_ptr(40, &[(i32::from(key) - fl_low) as i64 as u64, 1])?
    } else {
        ptr::null_mut()
    };
    let rw = ile_op_raw(204, &[ptr_u64(rel)])?;
    let br = u64_ptr::<c_void>(rw[6]);
    for i in 0..list_len(br)? {
        let cl = ile_op_raw(19, &[ptr_u64(list_nth(br, i)?)])?[0];
        cols = ile_op_ptr(24, &[cl, rw[0], ptr_u64(cols)])?;
    }
    Ok(cols)
}

fn table_lead_impl(relid: u32) -> Result<i16, SiftError> {
    Ok(ile_op(224, &[4, u64::from(relid)])? as i64 as i16)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_table_lead(relid: u32) -> i16 {
    ile_pg_entry!(0, { table_lead_impl(relid) })
}

fn tbl_scan_price(
    root: *mut c_void,
    rel: *mut c_void,
    relid: u32,
    cols: *const c_void,
) -> Result<(f64, f64), SiftError> {
    let rw = ile_op_raw(204, &[ptr_u64(rel)])?;
    let r2 = ile_op_raw(225, &[0, ptr_u64(rel)])?;
    let lead = table_lead_impl(relid)?;
    let g = pg_globals()?;
    let open = SIFT_OPEN_OPS * g.cpu_operator_cost;
    let ci = CSiftAggCostIn {
        open,
        qual_row: 0.0,
        tuples: f64::from_bits(rw[4]),
        rows: f64::from_bits(rw[5]),
        pages: f64::from(rw[1] as u32),
        f_prune: ile_op_f64(
            224,
            &[5, 0, ptr_u64(root), rw[0], rw[6], i64::from(lead) as u64],
        )?,
        // SAFETY: calls our own `sift_agg_rel_row_frac`.
        row_frac: unsafe { sift_agg_rel_row_frac(relid) },
        groups: 1.0,
        f_join: 0.0,
        ncols_read: ile_op(23, &[ptr_u64(cols), 3])? as c_int,
        natts: r2[0] as c_int,
    };
    let res = ile_op_raw(224, &[1, ptr_u64(&ci)])?;
    Ok((open, f64::from_bits(res[1])))
}

fn source_price_impl(
    root: *mut c_void,
    rel: *mut c_void,
    s: *const CSiftAggRelSource,
    key: i16,
    filter_only: bool,
    open: *mut f64,
    total: *mut f64,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid `s`.
    let sr = unsafe { &*s };
    let (opn, tot) = if sr.is_table {
        let mut cols = qual_cols(rel, key)?;
        if !filter_only {
            let rti = ile_op_raw(204, &[ptr_u64(rel)])?[0];
            let exprs = ile_op_raw(205, &[ptr_u64(rel)])?[1];
            cols = ile_op_ptr(24, &[exprs, rti, ptr_u64(cols)])?;
        }
        tbl_scan_price(root, rel, sr.reloid, cols)?
    } else {
        let w = ile_op_raw(
            224,
            &[
                2,
                ptr_u64(root),
                ptr_u64(rel),
                ptr_u64(sr.ix),
                i64::from(key) as u64,
                0,
                u64::from(filter_only),
            ],
        )?;
        (f64::from_bits(w[0]), f64::from_bits(w[1]))
    };
    // SAFETY: `open` and `total` are writable.
    unsafe {
        *open = opn;
        *total = tot;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_scan_price(
    root: *mut c_void,
    rel: *mut c_void,
    s: *const CSiftAggRelSource,
    key: i16,
    open: *mut f64,
    total: *mut f64,
) {
    ile_pg_entry!((), {
        source_price_impl(root, rel, s, key, false, open, total)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_filter_price(
    root: *mut c_void,
    rel: *mut c_void,
    s: *const CSiftAggRelSource,
    key: i16,
    open: *mut f64,
    total: *mut f64,
) {
    ile_pg_entry!((), {
        source_price_impl(root, rel, s, key, true, open, total)
    })
}

fn table_qual_cost_impl(
    root: *mut c_void,
    relid: u32,
    vqual: *const c_void,
) -> Result<f64, SiftError> {
    if vqual.is_null() {
        return Ok(0.0);
    }
    let heap = ile_op_ptr(411, &[0, u64::from(relid), NO_LOCK])?;
    // SAFETY: zeroed `SiftAggInputC`.
    let mut inp: SiftAggInputC = unsafe { core::mem::zeroed() };
    ile_op(416, &[4, 0, ptr_u64(&mut inp), ptr_u64(heap)])?;
    ile_op(411, &[1, ptr_u64(heap), NO_LOCK])?;
    let mut per = 0.0f64;
    for i in 0..list_len(vqual)? {
        let cl = list_nth(vqual, i)?;
        if ile_op_bool(224, &[7, ptr_u64(&inp), ptr_u64(cl)])? {
            let qc = ile_op_raw(224, &[3, ptr_u64(cl), ptr_u64(root)])?;
            per += f64::from_bits(qc[1]);
        }
    }
    Ok(per)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_table_qual_cost(
    root: *mut c_void,
    relid: u32,
    vqual: *const c_void,
) -> f64 {
    ile_pg_entry!(0.0, { table_qual_cost_impl(root, relid, vqual) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_table_spec_cost(
    root: *mut c_void,
    rel: *mut c_void,
    relid: u32,
    spec: *const CSiftAggSpec,
    groups: f64,
    startup: *mut f64,
    total: *mut f64,
) {
    ile_pg_entry!((), {
        // SAFETY: caller provides valid `spec`.
        let sp = unsafe { &*spec };
        let lead = table_lead_impl(relid)?;
        let rw = ile_op_raw(204, &[ptr_u64(rel)])?;
        let r2 = ile_op_raw(225, &[0, ptr_u64(rel)])?;
        let g = pg_globals()?;
        let mut ci = CSiftAggCostIn {
            open: ile_op_f64(
                224,
                &[
                    5,
                    1,
                    ptr_u64(root),
                    ptr_u64(rel),
                    ptr_u64(spec),
                    u64::from(relid),
                ],
            )?,
            qual_row: table_qual_cost_impl(root, relid, sp.vqual)?,
            tuples: f64::from_bits(rw[4]),
            rows: f64::from_bits(rw[5]),
            pages: f64::from(rw[1] as u32),
            f_prune: ile_op_f64(
                224,
                &[5, 0, ptr_u64(root), rw[0], rw[6], i64::from(lead) as u64],
            )?,
            // SAFETY: calls our own `sift_agg_rel_row_frac`.
            row_frac: unsafe { sift_agg_rel_row_frac(relid) },
            groups,
            f_join: 0.0,
            ncols_read: ile_op(224, &[6, ptr_u64(spec)])? as c_int,
            natts: r2[0] as c_int,
        };
        let granules = (ci.tuples.max(1.0) / g.granule_rows).ceil().max(1.0);
        let mut jrs = 1.0f64;
        if !sp.ext.is_null() {
            // SAFETY: `sp.ext` is valid when non-null.
            if unsafe { (*sp.ext).ndims } > 0 {
                jrs = ile_op_f64(
                    224,
                    &[
                        5,
                        2,
                        ptr_u64(root),
                        ptr_u64(rel),
                        ptr_u64(spec),
                        granules.to_bits(),
                    ],
                )?;
                ci.qual_row += ile_op_f64(224, &[5, 3, rw[6]])?;
            }
        }
        let off_sel = if sp.key_runs > 0.0 {
            ile_op_f64(
                224,
                &[
                    5,
                    4,
                    ptr_u64(root),
                    ptr_u64(rel),
                    i64::from(lead) as u64,
                    jrs.to_bits(),
                ],
            )?
        } else {
            1.0
        };
        // SAFETY: `&mut ci.f_prune` and `&mut ci.rows` are valid writable references.
        unsafe {
            sift_rs_table_spec_prune_adjust(
                ci.tuples,
                granules,
                jrs,
                sp.key_runs as c_int,
                sp.key_share,
                off_sel,
                &mut ci.f_prune,
                &mut ci.rows,
            );
        }
        let res = ile_op_raw(224, &[1, ptr_u64(&ci)])?;
        // SAFETY: `startup` and `total` are writable.
        unsafe {
            *startup = f64::from_bits(res[0]);
            *total = f64::from_bits(res[1]);
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rel_sources_alloc(
    root: *mut c_void,
    rel: *mut c_void,
    n_out: *mut c_int,
) -> *mut CSiftAggRelSource {
    ile_pg_entry!(ptr::null_mut(), {
        let ixs = u64_ptr::<c_void>(ile_op_raw(205, &[ptr_u64(rel)])?[0]);
        let cap = (1 + list_len(ixs)?).max(1) as usize;
        let out = pg_alloc_in(
            ptr::null_mut(),
            cap * core::mem::size_of::<CSiftAggRelSource>(),
            true,
        )?
        .cast::<CSiftAggRelSource>();
        let rti = ile_op_raw(204, &[ptr_u64(rel)])?[0] as u32;
        let rte = ile_op_ptr(207, &[ptr_u64(root), u64::from(rti)])?;
        let heapoid = pg_op(22, ptr_u64(rte), 0, 2)? as u32;
        let mut n = 0usize;
        if rel_is_tbl(root, rel)? {
            let heap = ile_op_ptr(411, &[0, u64::from(heapoid), ACCESS_SHARE_LOCK])?;
            // SAFETY: `n < cap` and `out` is zero-initialized.
            let dst = unsafe { &mut *out.add(n) };
            dst.reloid = heapoid;
            dst.heapoid = heapoid;
            dst.is_table = true;
            dst.scan_relid = rti;
            ile_op(416, &[4, 0, ptr_u64(&mut dst.input), ptr_u64(heap)])?;
            ile_op(411, &[1, ptr_u64(heap), NO_LOCK])?;
            n += 1;
        }
        for i in 0..list_len(ixs)? {
            if n == cap {
                break;
            }
            let ix = list_nth(ixs, i)?;
            if !ile_op_bool(224, &[0, ptr_u64(ix)])? {
                continue;
            }
            let ixoid = ile_op_raw(203, &[ptr_u64(ix)])?[1] as u32;
            // SAFETY: `n < cap`.
            let dst = unsafe { &mut *out.add(n) };
            dst.reloid = ixoid;
            dst.heapoid = heapoid;
            dst.is_table = false;
            dst.scan_relid = rti;
            dst.ix = ix;
            ile_op(416, &[4, 1, ptr_u64(&mut dst.input), ptr_u64(ix)])?;
            n += 1;
        }
        // SAFETY: `n_out` is writable.
        unsafe { *n_out = n as c_int };
        Ok(out)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_open(
    reloid: u32,
    is_table: bool,
    lm: c_int,
    in_out: *mut SiftAggInputC,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        let rel = ile_op_ptr(
            411,
            &[
                if is_table { 0 } else { 2 },
                u64::from(reloid),
                lm as i64 as u64,
            ],
        )?;
        if !in_out.is_null() {
            ile_op(
                416,
                &[
                    4,
                    if is_table { 0 } else { 2 },
                    ptr_u64(in_out),
                    ptr_u64(rel),
                ],
            )?;
        }
        Ok(rel)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_close(rel: *mut c_void, is_table: bool, lm: c_int) {
    ile_pg_entry!((), {
        ile_op(
            411,
            &[if is_table { 1 } else { 3 }, ptr_u64(rel), lm as i64 as u64],
        )?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_bind(
    p: *mut c_void,
    s: *const CSiftAggRelSource,
    rel: *mut c_void,
) -> bool {
    ile_pg_entry!(false, {
        ile_op_bool(226, &[9, ptr_u64(p), ptr_u64(s), ptr_u64(rel)])
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_enter(
    source: *mut c_void,
    is_table: bool,
    snap: *mut c_void,
) {
    ile_pg_entry!((), {
        ile_op(416, &[4, if is_table { 3 } else { 4 }, ptr_u64(source)])?;
        if !ile_op_bool(416, &[4, 5])? {
            return Ok(());
        }
        let heap = if is_table {
            source
        } else {
            let indrelid = ile_op_raw(125, &[14, ptr_u64(source)])?[3];
            ile_op_ptr(411, &[0, indrelid, NO_LOCK])?
        };
        ile_op(416, &[4, 6, ptr_u64(heap), ptr_u64(snap)])?;
        if !is_table {
            ile_op(411, &[1, ptr_u64(heap), NO_LOCK])?;
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_scan_quals(
    ps: *const c_void,
    conds: *mut *mut c_void,
    pred: *mut *mut c_void,
) -> bool {
    ile_pg_entry!(false, {
        let plan = u64_ptr::<c_void>(ile_op_raw(41, &[ptr_u64(ps), 2])?[0]);
        match node_tag(plan)? {
            TAG_SEQ_SCAN => {
                let qual = u64_ptr::<c_void>(ile_op_raw(41, &[ptr_u64(plan), 0])?[3]);
                // SAFETY: out pointers are writable.
                unsafe {
                    *conds = qual;
                    *pred = ptr::null_mut();
                }
                Ok(true)
            }
            TAG_INDEX_SCAN | TAG_INDEX_ONLY_SCAN => {
                let w = ile_op_raw(41, &[ptr_u64(ps), 3])?;
                // SAFETY: out pointers are writable.
                unsafe {
                    *conds = u64_ptr(w[0]);
                    *pred = u64_ptr(w[1]);
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    })
}

pub(crate) fn rescan_child_impl(node: *mut c_void, child: *mut c_void) -> Result<(), SiftError> {
    let n_chg = ile_op_raw(41, &[ptr_u64(node), 2])?[1];
    if n_chg != 0 {
        ile_op(416, &[4, 7, ptr_u64(child), n_chg])?;
    }
    if ile_op_raw(41, &[ptr_u64(child), 2])?[1] == 0 {
        ile_op(416, &[4, 8, ptr_u64(child)])?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rescan_child(node: *mut c_void, child: *mut c_void) {
    ile_pg_entry!((), { rescan_child_impl(node, child) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rescan_propagate(node: *mut c_void) {
    ile_pg_entry!((), {
        let w = ile_op_raw(41, &[ptr_u64(node), 4])?;
        let ps = u64_ptr::<c_void>(w[0]);
        let cps = u64_ptr::<c_void>(w[1]);
        for i in 0..list_len(cps)? {
            rescan_child_impl(ps, list_nth(cps, i)?)?;
        }
        Ok(())
    })
}

pub(crate) use super::unique_key::*;
