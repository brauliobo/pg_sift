use super::key_rels::{Rel, Root};
use super::native;
use super::safety::{index_complete_impl, query_has_rls_root_impl, rel_security_ok_impl};
use super::util::{rel_owned_impl, rel_row_frac_impl};
use crate::abi::consts::{
    ACCESS_SHARE_LOCK, NO_LOCK, RELKIND_MATVIEW, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RTE_RELATION,
};
use crate::hooks::{pg_fields, sift_rs_table_spec_prune_adjust};
use crate::ile::leaf;
use crate::ile::pg::{TAG_INDEX_ONLY_SCAN, TAG_INDEX_SCAN, TAG_SEQ_SCAN, list_len, node_tag, pg_globals, u64_ptr};
use crate::ile_pg_entry;
use crate::pg::NodeOpt;
use crate::pg::node_ptr;
use crate::pg::planner_node;
use crate::plan::abi::rewrite::CSiftAggCostIn;
use crate::plan::consts::SIFT_OPEN_OPS;
use crate::plan::pb::cost_scan::{open_cost_rs, scan_cost, spec_ncols_read_rs};
use crate::plan::pb::cost_share::off_key_sel_rs;
use crate::plan::pb::host_ref;
use crate::plan::pb::price::table_prune_rs;
use crate::plan::pb::price_bytes::{export_in_lists_cost, scan_price_rs};
use crate::plan::pb::range::range_join_prune_rs;
use crate::plan::qual::batch::bq_runs_pg;
use crate::plan::rewrites::plan::index_owned_impl;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;
use sift_pg_agg_exec::shared::fields;
pub use sift_pg_agg_exec::shared::ile_keys_src::CSiftAggRelSource;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, borrow::PgSet, pg_try_call, planner};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{self as sys, PlanState};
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
        for ix in crate::pg::planner_oids(&(ixs as *mut sift_abi::PgNode)).iter() {
            if leaf::access_method(u64::from(ix))? as u32 == col_am && !native::relation_bool(10, u64::from(ix), 0)? {
                found = true;
                break;
            }
        }
    }
    if !found && rm[1] == RELKIND_PARTITIONED_TABLE {
        let chs = native::relation_ptr(5, u64::from(relid), 0)?;
        for ch in crate::pg::planner_oids(&(chs as *mut sift_abi::PgNode)).iter() {
            if rel_scannable_impl(ch)? {
                found = true;
                break;
            }
        }
    }
    leaf::close_relation(rel)?;
    Ok(found)
}
fn rel_is_tbl(root: Root<'_>, rel: Rel<'_>) -> Result<bool, SiftError> {
    let Some(rte) = root.rte(rel.relid()) else { return Ok(false) };
    rel_owned_impl(rte.relid(), true)
}
pub fn rel_has_source_impl(root: Root<'_>, rel: Rel<'_>) -> Result<bool, SiftError> {
    if rel_is_tbl(root, rel)? {
        return Ok(true);
    }
    for index in rel.indexlist().of::<sys::IndexOptInfo>() {
        if index_owned_impl(Some(index))? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn base_rel_ok_impl(planner: Root<'_>, relation: Rel<'_>) -> Result<bool, SiftError> {
    let (root, rel) =
        (planner.as_ptr().cast::<sift_abi::HostPlannerInfo>(), relation.as_ptr().cast::<HostRelOptInfo>());
    let rw = fields::relation((rel).cast());
    let r2 = native::rel_facts_raw(rel)?;
    if rw[0] != 0
        || rw[1] != 0
        || r2[5] != 0
        || query_has_rls_root_impl(planner_node(&root.cast()))?
        || !rel_security_ok_impl(crate::pg::required_node(&root.cast())?, planner_node(&rel.cast()))?
    {
        return Ok(false);
    }
    let rti = native::rel_info_raw(rel as *mut _)?[0];
    let rte = native::rte_ptr(root as *mut _, rti)?;
    let rfl = native_ast::rte_flags(rte.cast())?;
    let stored =
        (rfl & 0xff) as u32 == RTE_RELATION && matches!(((rfl >> 8) & 0xff) as u32, RELKIND_RELATION | RELKIND_MATVIEW);
    let inh = ((rfl >> 16) & 1) != 0;
    let has_ts = ((rfl >> 18) & 1) != 0;
    Ok(stored && !inh && !has_ts && rel_has_source_impl(planner, relation)?)
}
pub unsafe extern "C" fn sift_agg_base_rel_ok(root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo) -> bool {
    // SAFETY: C caller provides the live planner and relation.
    ile_pg_entry!(false, {
        let (root_ref, rel_ref) = unsafe { (planner::live(root)?, planner::live(rel)?) };
        base_rel_ok_impl(root_ref, rel_ref)
    })
}

fn qual_cols(rel: Rel<'_>, key: i16, filter_only: bool) -> Result<PgSet<'_>, SiftError> {
    let fl_low = native::constants_raw()?[0] as i64 as i32;
    let mut cols =
        if key > 0 { native::change_ptr((i32::from(key) - fl_low) as i64 as u64, 1, 0, 0)? } else { ptr::null_mut() };
    for clause in rel.baserestrictinfo().of::<sys::RestrictInfo>() {
        let clause = clause.clause().map_or(ptr::null_mut(), |clause| clause.as_ptr().cast());
        cols = native::attributes_ptr(clause, u64::from(rel.relid()), cols as *mut _)?;
    }
    if !filter_only {
        let exprs = node_ptr(native::rel_paths_raw(rel.as_ptr().cast())?[1]);
        cols = native::attributes_ptr(exprs, u64::from(rel.relid()), cols)?;
    }
    Ok(unsafe { PgSet::from_raw(cols.cast()) })
}
pub extern "C" fn sift_agg_table_lead(relid: u32) -> i16 {
    ile_pg_entry!(0, { table_lead_impl(relid) })
}
fn tbl_scan_price(root: Root<'_>, rel: Rel<'_>, relid: u32, ncols_read: i32) -> Result<(f64, f64), SiftError> {
    let rw = native::rel_info_raw(rel.as_ptr().cast::<PgNode>())?;
    let r2 = native::rel_facts_raw(rel.as_ptr().cast::<PgNode>())?;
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
        row_frac: rel_row_frac_impl(relid)?,
        groups: 1.0,
        f_join: 0.0,
        ncols_read,
        natts: r2[0] as i32,
    };
    Ok((open, scan_cost(&ci).total))
}
pub(crate) fn source_price(
    root: Root<'_>,
    rel: Rel<'_>,
    sr: &CSiftAggRelSource,
    key: i16,
    filter_only: bool,
) -> Result<(f64, f64), SiftError> {
    if sr.is_table {
        tbl_scan_price(root, rel, sr.reloid, qual_cols(rel, key, filter_only)?.iter().count() as i32)
    } else {
        let price = |rel: Rel<'_>| {
            // SAFETY: the index of a source stays live while the source is priced.
            let index = unsafe { PgRef::from_raw(sr.ix.cast()) };
            scan_price_rs(host_ref(Some(root)), host_ref(Some(rel)), index, key, None)
        };
        if !filter_only {
            return price(rel);
        }
        planner::without_targets(rel, price)
    }
}
pub unsafe extern "C" fn sift_agg_source_scan_price(
    root: *mut HostPlannerInfo,
    rel: *mut HostRelOptInfo,
    s: *const CSiftAggRelSource,
    key: i16,
    open: *mut f64,
    total: *mut f64,
) {
    ile_pg_entry!((), {
        // SAFETY: C caller provides live inputs and writable `open`/`total`.
        unsafe {
            (*open, *total) = source_price(planner::live(root)?, planner::live(rel)?, &*s, key, false)?;
        }
        Ok(())
    })
}
pub(crate) fn table_qual_cost_impl(
    root: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    relid: u32,
    clauses: PgListRef<'_, Node>,
) -> Result<f64, SiftError> {
    if clauses.is_empty() {
        return Ok(0.0);
    }
    let heap = native::close_ptr(0, u64::from(relid), NO_LOCK as u64)?;
    let mut inp: SiftAggInputC = FromZeros::new_zeroed();
    leaf::init_table((&raw mut inp).cast(), heap)?;
    leaf::close_table(heap, NO_LOCK as u64)?;
    let mut per = 0.0f64;
    for clause in clauses.iter().flatten() {
        // SAFETY: `SiftAggInputC` and `CSiftAggInput` are identical C-ABI layouts of `SiftAggInput`.
        let inp_ref = unsafe { &*(&raw const inp).cast() };
        if bq_runs_pg(inp_ref, crate::plan::join::pg::u64_p(clause.as_ptr()))? {
            per += planner::eval_cost(root, clause)?.1;
        }
    }
    Ok(per)
}
pub(crate) fn table_spec_cost_impl(
    planner_info: Root<'_>,
    relation: Rel<'_>,
    relid: u32,
    sp: &CSiftAggSpec,
    groups: f64,
) -> Result<(f64, f64), SiftError> {
    let (root, rel) = (planner_info.as_ptr().cast::<sift_abi::HostPlannerInfo>(), relation.as_ptr().cast::<PgNode>());
    // SAFETY: the spec holds its lists and extension as long as it lives.
    unsafe {
        let lead = table_lead_impl(relid)?;
        let rw = native::rel_info_raw(rel as *mut _)?;
        let r2 = native::rel_facts_raw(rel)?;
        let g = pg_globals()?;
        let mut ci = CSiftAggCostIn {
            open: open_cost_rs(host_ref(Some(planner_info)), host_ref(Some(relation)), sp, relid, true)?,
            qual_row: table_qual_cost_impl(planner_info, relid, PgListRef::from_raw(sp.vqual.cast()))?,
            tuples: f64::from_bits(rw[4]),
            rows: f64::from_bits(rw[5]),
            pages: f64::from(rw[1] as u32),
            f_prune: prune_fraction(planner_info, &rw, lead)?,
            row_frac: rel_row_frac_impl(relid)?,
            groups,
            f_join: 0.0,
            ncols_read: spec_ncols_read_rs(sp)?,
            natts: r2[0] as i32,
        };
        let granules = (ci.tuples.max(1.0) / g.granule_rows).ceil().max(1.0);
        let mut jrs = 1.0f64;
        if !sp.ext.is_null() && (*sp.ext).ndims > 0 {
            let (planner, base) = (PgRef::from_raw(root), PgRef::from_raw(rel.cast()));
            jrs = range_join_prune_rs(planner, base, None, sp, None, granules)?;
            ci.qual_row += export_in_lists_cost(None, PgListRef::from_raw(crate::pg::node_ptr(rw[6]).cast()))?;
        }
        let off_sel = if sp.key_runs > 0.0 {
            off_key_sel_rs(PgRef::from_raw(root), PgRef::from_raw(rel.cast()), lead, jrs)?
        } else {
            1.0
        };
        (ci.f_prune, ci.rows) = sift_rs_table_spec_prune_adjust(
            ci.tuples,
            granules,
            jrs,
            sp.key_runs as i32,
            sp.key_share,
            off_sel,
            (ci.f_prune, ci.rows),
        );
        let cost = scan_cost(&ci);
        Ok((cost.startup, cost.total))
    }
}
pub unsafe extern "C" fn sift_agg_table_spec_cost(
    root: *mut HostPlannerInfo,
    rel: *mut PgNode,
    relid: u32,
    spec: *const CSiftAggSpec,
    groups: f64,
    startup: *mut f64,
    total: *mut f64,
) {
    ile_pg_entry!((), {
        // SAFETY: C caller provides live inputs and writable `startup`/`total`.
        unsafe {
            let (root, rel) = (planner::live(root)?, planner::live(rel)?);
            (*startup, *total) = table_spec_cost_impl(root, rel, relid, &*spec, groups)?;
        }
        Ok(())
    })
}

pub(crate) fn rel_sources_vec(planner: Root<'_>, relation: Rel<'_>) -> Result<Vec<CSiftAggRelSource>, SiftError> {
    let (root, rel) =
        (planner.as_ptr().cast::<sift_abi::HostPlannerInfo>(), relation.as_ptr().cast::<HostRelOptInfo>());
    let ixs = u64_ptr::<c_void>(native::rel_paths_raw(rel as *mut _)?[0]);
    let cap = (1 + list_len(planner_node(&ixs.cast()))).max(1) as usize;
    let mut out = Vec::with_capacity(cap);
    let rti = native::rel_info_raw(rel as *mut _)?[0] as u32;
    let rte = native::rte_ptr(root as *mut _, u64::from(rti))?;
    let heapoid = pg_fields::relid(planner_node(&rte.cast())) as u32;
    if rel_is_tbl(planner, relation)? {
        let heap = native::close_ptr(0, u64::from(heapoid), ACCESS_SHARE_LOCK as u64)?;
        let mut dst = CSiftAggRelSource {
            reloid: heapoid,
            heapoid,
            is_table: true,
            scan_relid: rti,
            ix: ptr::null_mut(),
            part_att: ptr::null(),
            input: FromZeros::new_zeroed(),
        };
        leaf::init_table((&raw mut dst.input).cast(), heap)?;
        leaf::close_table(heap, NO_LOCK as u64)?;
        out.push(dst);
    }
    // SAFETY: `ixs` is null or a live PostgreSQL `List` of `IndexOptInfo` nodes.
    for ix in crate::plan::host::client::list_ptrs(ixs.cast()) {
        if out.len() == cap {
            break;
        }
        if !index_owned_impl(unsafe { PgRef::from_raw(ix.cast()) })? {
            continue;
        }
        let ixoid = native::index_info_raw(ix as *mut _)?[1] as u32;
        let mut dst = CSiftAggRelSource {
            reloid: ixoid,
            heapoid,
            is_table: false,
            scan_relid: rti,
            ix: ix.cast(),
            part_att: ptr::null(),
            input: FromZeros::new_zeroed(),
        };
        leaf::init_index((&raw mut dst.input).cast(), ix)?;
        out.push(dst);
    }
    Ok(out)
}
pub fn rel_sources<'pg>((root, rel): (Root<'pg>, Rel<'pg>)) -> Result<&'pg [CSiftAggRelSource], SiftError> {
    let sources = rel_sources_vec(root, rel)?;
    let context = unsafe { sift_pg_base::pg::context(ptr::null_mut()) };
    Ok(context.alloc_slice(&sources)?)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_open(
    reloid: u32,
    is_table: bool,
    lm: c_int,
    in_out: *mut SiftAggInputC,
) -> *mut sift_abi::HostRel {
    ile_pg_entry!(ptr::null_mut(), {
        let rel = native::close_ptr(if is_table { 0 } else { 2 }, u64::from(reloid), lm as i64 as u64)?;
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
pub unsafe extern "C" fn sift_agg_source_close(rel: *mut sift_abi::HostRel, is_table: bool, lm: c_int) {
    let rel: *mut PgNode = rel.cast();
    ile_pg_entry!((), {
        native::close(if is_table { 1 } else { 3 }, rel, lm as i64 as u64)?;
        Ok(())
    })
}
pub(crate) fn source_enter_impl(
    source: &sift_abi::HostRel,
    is_table: bool,
    snap: &sift_abi::HostSnap,
) -> Result<(), SiftError> {
    let source: *mut PgNode = source.as_ptr().cast();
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
    leaf::predicate_lock(heap, snap.as_ptr())?;
    if !is_table {
        leaf::close_table(heap, NO_LOCK as u64)?;
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_enter(
    source: *mut sift_abi::HostRel,
    is_table: bool,
    snap: *mut sift_abi::HostSnap,
) {
    ile_pg_entry!((), {
        let source = unsafe { source.as_ref() }.ok_or_else(|| SiftError::invariant("scan has no relation"))?;
        let snap = unsafe { snap.as_ref() }.ok_or_else(|| SiftError::invariant("scan has no snapshot"))?;
        source_enter_impl(source, is_table, snap)
    })
}
pub unsafe extern "C" fn sift_agg_plan_scan_quals(
    ps: *const PgNode,
    conds: *mut *mut PgNode,
    pred: *mut *mut PgNode,
) -> bool {
    unsafe {
        ile_pg_entry!(false, {
            let plan = u64_ptr::<c_void>(native::state_raw(ps.cast_mut(), 2, 0, ptr::null_mut(), 0)?[0]);
            match node_tag(planner_node(&plan.cast())) {
                TAG_SEQ_SCAN => {
                    let qual = u64_ptr::<c_void>(native::state_raw(plan.cast(), 0, 0, ptr::null_mut(), 0)?[3]);
                    *conds = qual.cast();
                    *pred = ptr::null_mut();
                    Ok(true)
                }
                TAG_INDEX_SCAN | TAG_INDEX_ONLY_SCAN => {
                    let w = native::state_raw(ps.cast_mut(), 3, 0, ptr::null_mut(), 0)?;
                    *conds = u64_ptr(w[0]);
                    *pred = u64_ptr(w[1]);
                    Ok(true)
                }
                _ => Ok(false),
            }
        })
    }
}
fn rescan_child_impl(node: PgRef<'_, PlanState>, child: PgRef<'_, PlanState>) -> Result<(), SiftError> {
    let (node, child) = (node.as_ptr().cast::<PgNode>(), child.as_ptr().cast::<PgNode>());
    let n_chg = node_ptr(native::state_raw(node, 2, 0, ptr::null_mut(), 0)?[1]);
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
    node: *mut sift_pg_sys::pg::PlanState,
    child: *mut sift_pg_sys::pg::PlanState,
) {
    // SAFETY: C caller provides two live plan states.
    ile_pg_entry!((), {
        let (node_ref, child_ref) = unsafe { (planner::live(node)?, planner::live(child)?) };
        rescan_child_impl(node_ref, child_ref)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_rescan_propagate(node: crate::pg::NodeOpt<'_>) {
    ile_pg_entry!((), {
        let w = native::state_raw(node.as_ptr(), 4, 0, ptr::null_mut(), 0)?;
        let ps = u64_ptr::<c_void>(w.first().copied().unwrap_or(0));
        let cps = u64_ptr::<c_void>(w.get(1).copied().unwrap_or(0));
        for item in crate::plan::host::client::list_ptrs(cps.cast()) {
            // SAFETY: the parent state and its children are live plan states.
            let (ps_ref, item_ref) = unsafe { (planner::live(ps)?, planner::live(item)?) };
            rescan_child_impl(ps_ref, item_ref)?;
        }
        Ok(())
    })
}
pub use super::unique_key::*;
pub use crate::abi::sift_types::CSiftAggKey;
pub fn source_usable(source: &CSiftAggRelSource) -> Result<bool, SiftError> {
    Ok(source.is_table || index_complete_impl(planner_node(&source.ix.cast()))?)
}
pub(crate) fn table_lead_impl(relid: u32) -> Result<i16, SiftError> {
    let Some(lead) = super::util::order_callback(relid, true, |ops| ops.lead_att)? else { return Ok(0) };
    // SAFETY: the operation takes the oid of any table of its store.
    unsafe { pg_try_call(|| lead(relid, true) as i16) }
}
pub(crate) fn plan_bind_impl(p: NodeOpt<'_>, s: &CSiftAggRelSource, rel: NodeOpt<'_>) -> Result<bool, SiftError> {
    native::json_bool(9, p.as_ptr(), ptr::from_ref(s), rel.as_ptr(), 0, 0, 0)
}
fn prune_fraction(root: Root<'_>, relation: &[u64; 8], lead: i16) -> Result<f64, SiftError> {
    // SAFETY: the facts of the relation name its restrictions.
    let clauses = unsafe { PgListRef::from_raw(u64_ptr(relation[6])) };
    table_prune_rs(host_ref(Some(root)), relation[0] as u32, clauses, lead)
}
