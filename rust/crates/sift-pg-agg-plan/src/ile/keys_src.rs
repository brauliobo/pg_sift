//! Rust implementation of `source_rel` and `unique_key` migrated from
//! `src/host_pg/agg_exec_inset_keys.c`.

use super::native;
use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
use crate::ile::leaf;
use crate::plan::host::client::bitmap;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_agg_exec::shared::fields;
pub use sift_pg_agg_exec::shared::ile_keys_src::CSiftAggRelSource;

use sift_host::SiftError;

use crate::hooks::pg_op;
use crate::hooks::sift_rs_table_spec_prune_adjust;
use crate::ile_pg_entry;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;

use super::safety::{index_complete_impl, query_has_rls_root_impl, rel_security_ok_impl};
use super::util::{sift_agg_rel_owned, sift_agg_rel_row_frac};
use crate::ile::pg::TAG_INDEX_ONLY_SCAN;
use crate::ile::pg::TAG_INDEX_SCAN;
use crate::ile::pg::TAG_SEQ_SCAN;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::pg_alloc_in;
use crate::ile::pg::pg_globals;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::u64_ptr;

use crate::plan::abi::rewrite::CSiftAggCostIn;
use crate::plan::consts::SIFT_OPEN_OPS;

/* ---- 1. source_rel ---- */

pub(crate) fn rel_scannable_impl(relid: u32) -> Result<bool, SiftError> {
    let col_am = native::catalog_raw()?[1] as u32;
    if native::relation_bool(8, u64::from(relid), 0)? {
        return Ok(true);
    }
    let rel = native::relation_ptr(0, u64::from(relid), 0)?;
    if rel.is_null() {
        return Ok(false);
    }
    let rm = native::relation_raw(14, ptr_u64(rel), 0)?;
    let mut found = false;
    if rm[0] != 0 && col_am != 0 {
        let ixs = native::relation_ptr(2, ptr_u64(rel), 0)?;
        for i in 0..list_len(ixs)? {
            let ix = crate::plan::host::client::list_oid(ixs.cast(), i as i64);
            if leaf::access_method(ix)? as u32 == col_am && !native::relation_bool(10, ix, 0)? {
                found = true;
                break;
            }
        }
    }
    if !found && rm[1] == RELKIND_PARTITIONED_TABLE {
        let chs = native::relation_ptr(5, u64::from(relid), 0)?;
        for i in 0..list_len(chs)? {
            let ch = crate::plan::host::client::list_oid(chs.cast(), i as i64) as u32;
            if rel_scannable_impl(ch)? {
                found = true;
                break;
            }
        }
    }
    leaf::close_relation(rel)?;
    Ok(found)
}

pub unsafe extern "C" fn sift_agg_rel_scannable(relid: u32) -> bool {
    ile_pg_entry!(false, { rel_scannable_impl(relid) })
}

fn rel_is_tbl(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    let rti = native::rel_info_raw(rel as *mut _)?[0];
    let rte = native::rte_ptr(root as *mut _, rti)?;
    let oid = pg_op(22, ptr_u64(rte), 0, 2)? as u32;
    // SAFETY: calls our own `sift_agg_rel_owned`.
    Ok(unsafe { sift_agg_rel_owned(oid, true) })
}

pub fn rel_has_source_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    if rel_is_tbl(root, rel)? {
        return Ok(true);
    }
    let ixs = u64_ptr::<c_void>(native::rel_paths_raw(rel as *mut _)?[0]);
    for i in 0..list_len(ixs)? {
        if native::scan_cost_bool(0, ptr_u64(list_nth(ixs, i)?), 0, 0, 0, 0, 0)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub unsafe fn sift_agg_rel_has_source(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> bool {
    ile_pg_entry!(false, { rel_has_source_impl(root, rel) })
}

pub fn base_rel_ok_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    let rw = fields::relation(ptr_u64(rel));
    let r2 = native::join_path_raw(0, ptr_u64(rel), 0, 0, 0, 0, 0, 0, 0)?;
    if rw[0] != 0
        || rw[1] != 0
        || r2[5] != 0
        || query_has_rls_root_impl(root)?
        || !rel_security_ok_impl(root, rel)?
    {
        return Ok(false);
    }
    let rti = native::rel_info_raw(rel as *mut _)?[0];
    let rte = native::rte_ptr(root as *mut _, rti)?;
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
pub unsafe extern "C" fn sift_agg_base_rel_ok(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> bool {
    ile_pg_entry!(false, { base_rel_ok_impl(root, rel) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_usable(s: *const CSiftAggRelSource) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: caller provides valid `s`.
        let sr = unsafe { &*s };
        Ok(sr.is_table || index_complete_impl(sr.ix.cast())?)
    })
}

fn qual_cols(rel: *mut c_void, key: i16) -> Result<*mut c_void, SiftError> {
    let fl_low = native::constants_raw()?[0] as i64 as i32;
    let mut cols = if key > 0 {
        native::change_ptr((i32::from(key) - fl_low) as i64 as u64, 1, 0, 0)?
    } else {
        ptr::null_mut()
    };
    let rw = native::rel_info_raw(rel as *mut _)?;
    let br = u64_ptr::<c_void>(rw[6]);
    for i in 0..list_len(br)? {
        let cl = native::restriction_raw((ptr_u64(list_nth(br, i)?)) as *mut _)?[0];
        cols = native::attributes_ptr(cl as *mut _, rw[0], cols as *mut _)?;
    }
    Ok(cols)
}

fn table_lead_impl(relid: u32) -> Result<i16, SiftError> {
    Ok(native::scan_cost(4, u64::from(relid), 0, 0, 0, 0, 0)? as i64 as i16)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_table_lead(relid: u32) -> i16 {
    ile_pg_entry!(0, { table_lead_impl(relid) })
}

fn tbl_scan_price(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    relid: u32,
    cols: *const sift_abi::PgBitmapset,
) -> Result<(f64, f64), SiftError> {
    let rw = native::rel_info_raw(rel as *mut _)?;
    let r2 = native::join_path_raw(0, ptr_u64(rel), 0, 0, 0, 0, 0, 0, 0)?;
    let lead = table_lead_impl(relid)?;
    let g = pg_globals()?;
    let open = SIFT_OPEN_OPS * g.cpu_operator_cost;
    let ci = CSiftAggCostIn {
        open,
        qual_row: 0.0,
        tuples: f64::from_bits(rw[4]),
        rows: f64::from_bits(rw[5]),
        pages: f64::from(rw[1] as u32),
        f_prune: prune_fraction(root, &rw, lead)?,
        // SAFETY: calls our own `sift_agg_rel_row_frac`.
        row_frac: unsafe { sift_agg_rel_row_frac(relid) },
        groups: 1.0,
        f_join: 0.0,
        ncols_read: bitmap(cols).count() as c_int,
        natts: r2[0] as c_int,
    };
    let res = native::scan_cost_raw(1, ptr_u64(&ci), 0, 0, 0, 0, 0)?;
    Ok((open, f64::from_bits(res[1])))
}

fn source_price_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    s: *const CSiftAggRelSource,
    key: i16,
    filter_only: bool,
    open: &mut f64,
    total: *mut f64,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid `s`.
    let sr = unsafe { &*s };
    let (opn, tot) = if sr.is_table {
        let mut cols = qual_cols(rel, key)?;
        if !filter_only {
            let rti = native::rel_info_raw(rel as *mut _)?[0];
            let exprs = native::rel_paths_raw(rel as *mut _)?[1];
            cols = native::attributes_ptr(exprs as *mut _, rti, cols as *mut _)?;
        }
        tbl_scan_price(root, rel, sr.reloid, cols.cast())?
    } else {
        let w = native::scan_cost_raw(
            2,
            ptr_u64(root),
            ptr_u64(rel),
            ptr_u64(sr.ix),
            i64::from(key) as u64,
            0,
            u64::from(filter_only),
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
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    s: *const CSiftAggRelSource,
    key: i16,
    open: *mut f64,
    total: *mut f64,
) {
    ile_pg_entry!((), {
        source_price_impl(root, rel, s, key, false, unsafe { &mut *(open) }, total)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_filter_price(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    s: *const CSiftAggRelSource,
    key: i16,
    open: *mut f64,
    total: *mut f64,
) {
    ile_pg_entry!((), {
        source_price_impl(root, rel, s, key, true, unsafe { &mut *(open) }, total)
    })
}

fn table_qual_cost_impl(
    root: *mut sift_abi::HostPlannerInfo,
    relid: u32,
    vqual: *const sift_abi::PgList,
) -> Result<f64, SiftError> {
    if vqual.is_null() {
        return Ok(0.0);
    }
    let heap = native::close_ptr(0, u64::from(relid), NO_LOCK as u64)?;
    // SAFETY: zeroed `SiftAggInputC`.
    let mut inp: SiftAggInputC = unsafe { core::mem::zeroed() };
    leaf::init_table((&raw mut inp).cast(), heap)?;
    leaf::close_table(heap, NO_LOCK as u64)?;
    let mut per = 0.0f64;
    for i in 0..list_len(vqual.cast())? {
        let cl = list_nth(vqual.cast(), i)?;
        if native::scan_cost_bool(7, ptr_u64(&inp), ptr_u64(cl), 0, 0, 0, 0)? {
            let qc = native::scan_cost_raw(3, ptr_u64(cl), ptr_u64(root), 0, 0, 0, 0)?;
            per += f64::from_bits(qc[1]);
        }
    }
    Ok(per)
}

pub unsafe extern "C" fn sift_agg_table_qual_cost(
    root: *mut sift_abi::HostPlannerInfo,
    relid: u32,
    vqual: *const sift_abi::PgList,
) -> f64 {
    ile_pg_entry!(0.0, { table_qual_cost_impl(root, relid, vqual) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_table_spec_cost(
    root: *mut sift_abi::HostPlannerInfo,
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
        let rw = native::rel_info_raw(rel as *mut _)?;
        let r2 = native::join_path_raw(0, ptr_u64(rel), 0, 0, 0, 0, 0, 0, 0)?;
        let g = pg_globals()?;
        let mut ci = CSiftAggCostIn {
            open: native::scan_cost_f64(
                5,
                1,
                ptr_u64(root),
                ptr_u64(rel),
                ptr_u64(spec),
                u64::from(relid),
                0,
            )?,
            qual_row: table_qual_cost_impl(root, relid, sp.vqual.cast())?,
            tuples: f64::from_bits(rw[4]),
            rows: f64::from_bits(rw[5]),
            pages: f64::from(rw[1] as u32),
            f_prune: prune_fraction(root, &rw, lead)?,
            // SAFETY: calls our own `sift_agg_rel_row_frac`.
            row_frac: unsafe { sift_agg_rel_row_frac(relid) },
            groups,
            f_join: 0.0,
            ncols_read: leaf::columns_read(spec.cast())? as c_int,
            natts: r2[0] as c_int,
        };
        let granules = (ci.tuples.max(1.0) / g.granule_rows).ceil().max(1.0);
        let mut jrs = 1.0f64;
        if !sp.ext.is_null() {
            // SAFETY: `sp.ext` is valid when non-null.
            if unsafe { (*sp.ext).ndims } > 0 {
                jrs = native::scan_cost_f64(
                    5,
                    2,
                    ptr_u64(root),
                    ptr_u64(rel),
                    ptr_u64(spec),
                    granules.to_bits(),
                    0,
                )?;
                ci.qual_row += native::scan_cost_f64(5, 3, rw[6], 0, 0, 0, 0)?;
            }
        }
        let off_sel = if sp.key_runs > 0.0 {
            native::scan_cost_f64(
                5,
                4,
                ptr_u64(root),
                ptr_u64(rel),
                i64::from(lead) as u64,
                jrs.to_bits(),
                0,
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
        let res = native::scan_cost_raw(1, ptr_u64(&ci), 0, 0, 0, 0, 0)?;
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
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    n_out: *mut c_int,
) -> *mut CSiftAggRelSource {
    ile_pg_entry!(ptr::null_mut(), {
        let ixs = u64_ptr::<c_void>(native::rel_paths_raw(rel as *mut _)?[0]);
        let cap = (1 + list_len(ixs)?).max(1) as usize;
        let out = pg_alloc_in(
            ptr::null_mut(),
            cap * core::mem::size_of::<CSiftAggRelSource>(),
            true,
        )?
        .cast::<CSiftAggRelSource>();
        let rti = native::rel_info_raw(rel as *mut _)?[0] as u32;
        let rte = native::rte_ptr(root as *mut _, u64::from(rti))?;
        let heapoid = pg_op(22, ptr_u64(rte), 0, 2)? as u32;
        let mut n = 0usize;
        if rel_is_tbl(root, rel)? {
            let heap = native::close_ptr(0, u64::from(heapoid), ACCESS_SHARE_LOCK as u64)?;
            // SAFETY: `n < cap` and `out` is zero-initialized.
            let dst = unsafe { &mut *out.add(n) };
            dst.reloid = heapoid;
            dst.heapoid = heapoid;
            dst.is_table = true;
            dst.scan_relid = rti;
            leaf::init_table((&raw mut dst.input).cast(), heap)?;
            leaf::close_table(heap, NO_LOCK as u64)?;
            n += 1;
        }
        for i in 0..list_len(ixs)? {
            if n == cap {
                break;
            }
            let ix = list_nth(ixs, i)?;
            if !native::scan_cost_bool(0, ptr_u64(ix), 0, 0, 0, 0, 0)? {
                continue;
            }
            let ixoid = native::index_info_raw(ix as *mut _)?[1] as u32;
            // SAFETY: `n < cap`.
            let dst = unsafe { &mut *out.add(n) };
            dst.reloid = ixoid;
            dst.heapoid = heapoid;
            dst.is_table = false;
            dst.scan_relid = rti;
            dst.ix = ix.cast();
            leaf::init_index((&raw mut dst.input).cast(), ix)?;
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
        let rel = native::close_ptr(
            if is_table { 0 } else { 2 },
            u64::from(reloid),
            lm as i64 as u64,
        )?;
        if !in_out.is_null() {
            native::visibility(
                4,
                if is_table { 0 } else { 2 },
                ptr_u64(in_out),
                ptr_u64(rel),
                0,
                0,
                0,
                0,
                0,
                core::ptr::null_mut(),
            )?;
        }
        Ok(rel)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_close(rel: *mut c_void, is_table: bool, lm: c_int) {
    ile_pg_entry!((), {
        native::close(if is_table { 1 } else { 3 }, ptr_u64(rel), lm as i64 as u64)?;
        Ok(())
    })
}

pub unsafe extern "C" fn sift_agg_plan_bind(
    p: *mut c_void,
    s: *const CSiftAggRelSource,
    rel: *mut c_void,
) -> bool {
    ile_pg_entry!(false, {
        native::json_bool(9, ptr_u64(p), ptr_u64(s), ptr_u64(rel), 0, 0, 0)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_enter(
    source: *mut c_void,
    is_table: bool,
    snap: *mut sift_abi::HostSnap,
) {
    ile_pg_entry!((), {
        native::visibility(
            4,
            if is_table { 3 } else { 4 },
            ptr_u64(source),
            0,
            0,
            0,
            0,
            0,
            0,
            core::ptr::null_mut(),
        )?;
        if !native::visibility_bool(4, 5, 0, 0, 0, 0, 0, 0, 0, core::ptr::null_mut())? {
            return Ok(());
        }
        let heap = if is_table {
            source
        } else {
            let indrelid = native::relation_raw(14, ptr_u64(source), 0)?[3];
            native::close_ptr(0, indrelid, NO_LOCK as u64)?
        };
        leaf::predicate_lock(heap, snap)?;
        if !is_table {
            leaf::close_table(heap, NO_LOCK as u64)?;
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
        let plan = u64_ptr::<c_void>(native::state_raw(ptr_u64(ps), 2, 0, 0, 0)?[0]);
        match node_tag(plan)? {
            TAG_SEQ_SCAN => {
                let qual = u64_ptr::<c_void>(native::state_raw(ptr_u64(plan), 0, 0, 0, 0)?[3]);
                // SAFETY: out pointers are writable.
                unsafe {
                    *conds = qual;
                    *pred = ptr::null_mut();
                }
                Ok(true)
            }
            TAG_INDEX_SCAN | TAG_INDEX_ONLY_SCAN => {
                let w = native::state_raw(ptr_u64(ps), 3, 0, 0, 0)?;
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

pub fn rescan_child_impl(node: *mut c_void, child: *mut c_void) -> Result<(), SiftError> {
    let n_chg = native::state_raw(ptr_u64(node), 2, 0, 0, 0)?[1];
    if n_chg != 0 {
        leaf::change_params(child, n_chg)?;
    }
    if native::state_raw(ptr_u64(child), 2, 0, 0, 0)?[1] == 0 {
        leaf::rescan(child)?;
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
        let w = native::state_raw(ptr_u64(node), 4, 0, 0, 0)?;
        let ps = u64_ptr::<c_void>(w[0]);
        let cps = u64_ptr::<c_void>(w[1]);
        for i in 0..list_len(cps)? {
            rescan_child_impl(ps, list_nth(cps, i)?)?;
        }
        Ok(())
    })
}

pub use super::unique_key::*;
use crate::abi::consts::{
    RELKIND_MATVIEW, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RTE_RELATION,
};
pub use crate::abi::sift_types::CSiftAggKey;

fn prune_fraction(
    root: *mut sift_abi::HostPlannerInfo,
    relation: &[u64; 8],
    lead: i16,
) -> Result<f64, SiftError> {
    native::scan_cost_f64(
        5,
        0,
        ptr_u64(root),
        relation[0],
        relation[6],
        i64::from(lead) as u64,
        0,
    )
}
