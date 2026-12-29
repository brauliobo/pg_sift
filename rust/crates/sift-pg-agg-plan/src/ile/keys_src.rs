use super::native;
use super::safety::{index_complete_impl, query_has_rls_root_impl, rel_security_ok_impl};
use super::util::{sift_agg_rel_owned, sift_agg_rel_row_frac};
use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
use crate::hooks::{pg_fields, sift_rs_table_spec_prune_adjust};
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_INDEX_ONLY_SCAN, TAG_INDEX_SCAN, TAG_SEQ_SCAN, list_len, list_nth, node_tag, pg_alloc_in,
    pg_globals, u64_ptr,
};
use crate::ile_pg_entry;
use crate::plan::abi::rewrite::CSiftAggCostIn;
use crate::plan::consts::SIFT_OPEN_OPS;
use crate::plan::host::client::bitmap;
use core::ffi::{c_int, c_void};
use core::{mem, ptr};
use sift_abi::{HostRelOptInfo, PgList};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;
use sift_pg_agg_exec::shared::fields;
pub use sift_pg_agg_exec::shared::ile_keys_src::CSiftAggRelSource;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::crt::host_cb as native_ast;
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
    let rm = native::relation_raw(14, rel, 0)?;
    let mut found = false;
    if rm[0] != 0 && col_am != 0 {
        let ixs = native::relation_ptr(2, rel, 0)?;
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
fn rel_is_tbl(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    let rti = native::rel_info_raw(rel as *mut _)?[0];
    let rte = native::rte_ptr(root as *mut _, rti)?;
    let oid = pg_fields::relid(rte.cast()) as u32;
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
    for i in 0..list_len(ixs.cast_const().cast())? {
        if native::scan_cost_bool(
            0,
            list_nth(ixs.cast_const().cast(), i)?,
            ptr::null_mut(),
            0,
            0,
            0,
            0,
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn base_rel_ok_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    let rw = fields::relation((rel).cast());
    let r2 = native::join_path_raw(0, rel, 0, 0, 0, 0, 0, 0, 0)?;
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
    let rfl = native_ast::rte_flags(rte.cast())?;
    let stored = (rfl & 0xff) as u32 == RTE_RELATION
        && matches!(
            ((rfl >> 8) & 0xff) as u32,
            RELKIND_RELATION | RELKIND_MATVIEW
        );
    let inh = ((rfl >> 16) & 1) != 0;
    let has_ts = ((rfl >> 18) & 1) != 0;
    Ok(stored && !inh && !has_ts && rel_has_source_impl(root, rel)?)
}
pub unsafe extern "C" fn sift_agg_base_rel_ok(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> bool {
    ile_pg_entry!(false, { base_rel_ok_impl(root, rel) })
}
pub unsafe extern "C" fn sift_agg_source_usable(s: *const CSiftAggRelSource) -> bool {
    ile_pg_entry!(false, { source_usable(unsafe { &*s }) })
}
fn qual_cols(rel: *mut sift_abi::PgNode, key: i16) -> Result<*mut sift_abi::PgNode, SiftError> {
    let fl_low = native::constants_raw()?[0] as i64 as i32;
    let mut cols = if key > 0 {
        native::change_ptr((i32::from(key) - fl_low) as i64 as u64, 1, 0, 0)?
    } else {
        ptr::null_mut()
    };
    let rw = native::rel_info_raw(rel as *mut _)?;
    let br = u64_ptr::<c_void>(rw[6]);
    for i in 0..list_len(br.cast_const().cast())? {
        let cl = native::restriction_raw(list_nth(br.cast_const().cast(), i)?)?[0] as usize
            as *mut sift_abi::PgNode;
        cols = native::attributes_ptr(cl, rw[0], cols as *mut _)?;
    }
    Ok(cols)
}
pub unsafe extern "C" fn sift_agg_table_lead(relid: u32) -> i16 {
    ile_pg_entry!(0, { table_lead_impl(relid) })
}
fn tbl_scan_price(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::PgNode,
    relid: u32,
    cols: *const sift_abi::PgBitmapset,
) -> Result<(f64, f64), SiftError> {
    let rw = native::rel_info_raw(rel as *mut _)?;
    let r2 = native::join_path_raw(0, rel, 0, 0, 0, 0, 0, 0, 0)?;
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
        row_frac: unsafe { sift_agg_rel_row_frac(relid) },
        groups: 1.0,
        f_join: 0.0,
        ncols_read: bitmap(cols).count() as i32,
        natts: r2[0] as i32,
    };
    let res = native::scan_cost_raw(
        1,
        (&raw const ci).cast_mut().cast::<sift_abi::PgNode>(),
        ptr::null_mut(),
        0,
        0,
        0,
        0,
    )?;
    Ok((open, f64::from_bits(res[1])))
}
pub(super) fn source_price(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::PgNode,
    sr: &CSiftAggRelSource,
    key: i16,
    filter_only: bool,
) -> Result<(f64, f64), SiftError> {
    if sr.is_table {
        let mut cols = qual_cols(rel, key)?;
        if !filter_only {
            let rti = native::rel_info_raw(rel as *mut _)?[0];
            let exprs = native::rel_paths_raw(rel as *mut _)?[1] as usize as *mut sift_abi::PgNode;
            cols = native::attributes_ptr(exprs, rti, cols as *mut _)?;
        }
        tbl_scan_price(root, rel, sr.reloid, cols.cast())
    } else {
        let w = native::scan_cost_raw(
            2,
            root,
            rel,
            sr.ix,
            i64::from(key) as u64,
            0,
            u64::from(filter_only),
        )?;
        Ok((f64::from_bits(w[0]), f64::from_bits(w[1])))
    }
}
pub unsafe extern "C" fn sift_agg_source_scan_price(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut HostRelOptInfo,
    s: *const CSiftAggRelSource,
    key: i16,
    open: *mut f64,
    total: *mut f64,
) {
    let rel: *mut sift_abi::PgNode = rel.cast();
    ile_pg_entry!((), {
        unsafe {
            (*open, *total) = source_price(root, rel, &*s, key, false)?;
        }
        Ok(())
    })
}
fn table_qual_cost_impl(
    root: *mut sift_abi::HostPlannerInfo,
    relid: u32,
    vqual: *const PgList,
) -> Result<f64, SiftError> {
    if vqual.is_null() {
        return Ok(0.0);
    }
    let heap = native::close_ptr(0, u64::from(relid), NO_LOCK as u64)?;
    let mut inp: SiftAggInputC = FromZeros::new_zeroed();
    leaf::init_table((&raw mut inp).cast(), heap)?;
    leaf::close_table(heap, NO_LOCK as u64)?;
    let mut per = 0.0f64;
    for i in 0..list_len(vqual.cast())? {
        let cl = list_nth(vqual.cast(), i)?;
        if native::scan_cost_bool(
            7,
            (&raw const inp).cast_mut().cast::<sift_abi::PgNode>(),
            cl,
            0,
            0,
            0,
            0,
        )? {
            let qc = native::scan_cost_raw(3, cl, root.cast(), 0, 0, 0, 0)?;
            per += f64::from_bits(qc[1]);
        }
    }
    Ok(per)
}
pub unsafe extern "C" fn sift_agg_table_spec_cost(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::PgNode,
    relid: u32,
    spec: *const CSiftAggSpec,
    groups: f64,
    startup: *mut f64,
    total: *mut f64,
) {
    unsafe {
        ile_pg_entry!((), {
            let sp = &*spec;
            let lead = table_lead_impl(relid)?;
            let rw = native::rel_info_raw(rel as *mut _)?;
            let r2 = native::join_path_raw(0, rel, 0, 0, 0, 0, 0, 0, 0)?;
            let g = pg_globals()?;
            let mut ci = CSiftAggCostIn {
                open: native::scan_cost_f64(
                    5,
                    1,
                    root.cast(),
                    rel,
                    spec.cast_mut().cast::<sift_abi::PgNode>(),
                    u64::from(relid),
                    0,
                )?,
                qual_row: table_qual_cost_impl(root, relid, sp.vqual.cast())?,
                tuples: f64::from_bits(rw[4]),
                rows: f64::from_bits(rw[5]),
                pages: f64::from(rw[1] as u32),
                f_prune: prune_fraction(root, &rw, lead)?,
                row_frac: sift_agg_rel_row_frac(relid),
                groups,
                f_join: 0.0,
                ncols_read: leaf::columns_read(spec.cast())? as i32,
                natts: r2[0] as i32,
            };
            let granules = (ci.tuples.max(1.0) / g.granule_rows).ceil().max(1.0);
            let mut jrs = 1.0f64;
            if !sp.ext.is_null() {
                if (*sp.ext).ndims > 0 {
                    jrs = native::scan_cost_f64(
                        5,
                        2,
                        root.cast(),
                        rel,
                        spec.cast_mut().cast::<sift_abi::PgNode>(),
                        granules.to_bits(),
                        0,
                    )?;
                    ci.qual_row += native::scan_cost_f64(
                        5,
                        3,
                        rw[6] as usize as *mut sift_abi::PgNode,
                        0,
                        0,
                        0,
                        0,
                    )?;
                }
            }
            let off_sel = if sp.key_runs > 0.0 {
                native::scan_cost_f64(
                    5,
                    4,
                    root.cast(),
                    rel,
                    i64::from(lead) as u64,
                    jrs.to_bits(),
                    0,
                )?
            } else {
                1.0
            };
            sift_rs_table_spec_prune_adjust(
                sift_pg_agg_exec::group::keys_src::SiftRsTableSpecPruneAdjustArgs {
                    tuples: ci.tuples,
                    granules,
                    join_range_share: jrs,
                    key_runs: sp.key_runs as i32,
                    key_share: sp.key_share,
                    off_key_sel: off_sel,
                    f_prune_io: &mut ci.f_prune,
                    rows_io: &mut ci.rows,
                },
            );
            let res = native::scan_cost_raw(
                1,
                (&raw const ci).cast_mut().cast::<sift_abi::PgNode>(),
                ptr::null_mut(),
                0,
                0,
                0,
                0,
            )?;
            *startup = f64::from_bits(res[0]);
            *total = f64::from_bits(res[1]);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_agg_rel_sources_alloc(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    n_out: *mut c_int,
) -> *mut CSiftAggRelSource {
    ile_pg_entry!(ptr::null_mut(), {
        let (sources, count) = rel_sources(root, rel)?;
        unsafe { *n_out = count as i32 };
        Ok(sources)
    })
}
pub(crate) fn rel_sources(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<(*mut CSiftAggRelSource, usize), SiftError> {
    unsafe {
        let ixs = u64_ptr::<c_void>(native::rel_paths_raw(rel as *mut _)?[0]);
        let cap = (1 + list_len(ixs.cast_const().cast())?).max(1) as usize;
        let out = pg_alloc_in(
            ptr::null_mut(),
            cap * mem::size_of::<CSiftAggRelSource>(),
            true,
        )?
        .cast::<CSiftAggRelSource>();
        let rti = native::rel_info_raw(rel as *mut _)?[0] as u32;
        let rte = native::rte_ptr(root as *mut _, u64::from(rti))?;
        let heapoid = pg_fields::relid(rte.cast()) as u32;
        let mut n = 0usize;
        if rel_is_tbl(root, rel)? {
            let heap = native::close_ptr(0, u64::from(heapoid), ACCESS_SHARE_LOCK as u64)?;
            let dst = &mut *out.add(n);
            dst.reloid = heapoid;
            dst.heapoid = heapoid;
            dst.is_table = true;
            dst.scan_relid = rti;
            leaf::init_table((&raw mut dst.input).cast(), heap)?;
            leaf::close_table(heap, NO_LOCK as u64)?;
            n += 1;
        }
        for i in 0..list_len(ixs.cast_const().cast())? {
            if n == cap {
                break;
            }
            let ix = list_nth(ixs.cast_const().cast(), i)?;
            if !native::scan_cost_bool(0, ix, ptr::null_mut(), 0, 0, 0, 0)? {
                continue;
            }
            let ixoid = native::index_info_raw(ix as *mut _)?[1] as u32;
            let dst = &mut *out.add(n);
            dst.reloid = ixoid;
            dst.heapoid = heapoid;
            dst.is_table = false;
            dst.scan_relid = rti;
            dst.ix = ix.cast();
            leaf::init_index((&raw mut dst.input).cast(), ix)?;
            n += 1;
        }
        Ok((out, n))
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_open(
    reloid: u32,
    is_table: bool,
    lm: c_int,
    in_out: *mut SiftAggInputC,
) -> *mut sift_abi::HostRel {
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
                in_out.cast(),
                rel,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                ptr::null_mut(),
            )?;
        }
        Ok(rel.cast())
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_close(
    rel: *mut sift_abi::HostRel,
    is_table: bool,
    lm: c_int,
) {
    let rel: *mut sift_abi::PgNode = rel.cast();
    ile_pg_entry!((), {
        native::close(if is_table { 1 } else { 3 }, rel, lm as i64 as u64)?;
        Ok(())
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_enter(
    source: *mut sift_abi::HostRel,
    is_table: bool,
    snap: *mut sift_abi::HostSnap,
) {
    let source: *mut sift_abi::PgNode = source.cast();
    ile_pg_entry!((), {
        native::visibility(
            4,
            if is_table { 3 } else { 4 },
            source,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            0,
            ptr::null_mut(),
        )?;
        if !native::visibility_bool(
            4,
            5,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            0,
            ptr::null_mut(),
        )? {
            return Ok(());
        }
        let heap = if is_table {
            source
        } else {
            let indrelid = native::relation_raw(14, source, 0)?[3];
            native::close_ptr(0, indrelid, NO_LOCK as u64)?
        };
        leaf::predicate_lock(heap, snap)?;
        if !is_table {
            leaf::close_table(heap, NO_LOCK as u64)?;
        }
        Ok(())
    })
}
pub unsafe extern "C" fn sift_agg_plan_scan_quals(
    ps: *const sift_abi::PgNode,
    conds: *mut *mut sift_abi::PgNode,
    pred: *mut *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        ile_pg_entry!(false, {
            let plan = u64_ptr::<c_void>(
                native::state_raw(ps.cast_mut().cast(), 2, 0, ptr::null_mut(), 0)?[0],
            );
            match node_tag(plan.cast_const().cast())? {
                TAG_SEQ_SCAN => {
                    let qual = u64_ptr::<c_void>(
                        native::state_raw(plan.cast(), 0, 0, ptr::null_mut(), 0)?[3],
                    );
                    *conds = qual.cast();
                    *pred = ptr::null_mut();
                    Ok(true)
                }
                TAG_INDEX_SCAN | TAG_INDEX_ONLY_SCAN => {
                    let w = native::state_raw(ps.cast_mut().cast(), 3, 0, ptr::null_mut(), 0)?;
                    *conds = u64_ptr(w[0]);
                    *pred = u64_ptr(w[1]);
                    Ok(true)
                }
                _ => Ok(false),
            }
        })
    }
}
pub fn rescan_child_impl(
    node: *mut sift_abi::PgNode,
    child: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let n_chg =
        native::state_raw(node, 2, 0, ptr::null_mut(), 0)?[1] as usize as *mut sift_abi::PgNode;
    if !n_chg.is_null() {
        leaf::change_params(child, n_chg)?;
    }
    if native::state_raw(child, 2, 0, ptr::null_mut(), 0)?[1] == 0 {
        leaf::rescan(child)?;
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rescan_child(
    node: *mut sift_abi::handles::PlanState,
    child: *mut sift_abi::handles::PlanState,
) {
    let node: *mut sift_abi::PgNode = node.cast();
    let child: *mut sift_abi::PgNode = child.cast();
    ile_pg_entry!((), { rescan_child_impl(node, child) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rescan_propagate(node: *mut sift_abi::PgNode) {
    ile_pg_entry!((), {
        let w = native::state_raw(node.cast(), 4, 0, ptr::null_mut(), 0)?;
        let ps = u64_ptr::<c_void>(w.first().copied().unwrap_or(0));
        let cps = u64_ptr::<c_void>(w.get(1).copied().unwrap_or(0));
        for i in 0..list_len(cps.cast_const().cast())? {
            rescan_child_impl(ps.cast(), list_nth(cps.cast_const().cast(), i)?)?;
        }
        Ok(())
    })
}
pub use super::unique_key::*;
use crate::abi::consts::{
    RELKIND_MATVIEW, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RTE_RELATION,
};
pub use crate::abi::sift_types::CSiftAggKey;
pub(super) fn source_usable(source: &CSiftAggRelSource) -> Result<bool, SiftError> {
    Ok(source.is_table || index_complete_impl(source.ix.cast())?)
}
fn table_lead_impl(relid: u32) -> Result<i16, SiftError> {
    Ok(native::scan_cost(4, u64::from(relid), ptr::null_mut(), 0, 0, 0, 0)? as i64 as i16)
}
pub(crate) fn plan_bind_impl(
    p: *mut sift_abi::PgNode,
    s: *const CSiftAggRelSource,
    rel: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    native::json_bool(9, p, s.cast_mut().cast::<sift_abi::PgNode>(), rel, 0, 0, 0)
}
fn prune_fraction(
    root: *mut sift_abi::HostPlannerInfo,
    relation: &[u64; 8],
    lead: i16,
) -> Result<f64, SiftError> {
    native::scan_cost_f64(
        5,
        0,
        root.cast(),
        relation[0],
        relation[6],
        i64::from(lead) as u64,
        0,
    )
}
pub unsafe fn sift_agg_rel_scannable(relid: u32) -> bool {
    ile_pg_entry!(false, { rel_scannable_impl(relid) })
}
pub unsafe fn sift_agg_table_qual_cost(
    root: *mut sift_abi::HostPlannerInfo,
    relid: u32,
    vqual: *const PgList,
) -> Result<f64, sift_host::SiftError> {
    table_qual_cost_impl(root, relid, vqual)
}
pub unsafe fn sift_agg_plan_bind(
    p: *mut sift_abi::PgNode,
    s: *const CSiftAggRelSource,
    rel: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    plan_bind_impl(p, s, rel)
}
