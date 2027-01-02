use super::*;
use crate::hooks;
use crate::pg::{NodeOpt, node_ptr, opt_abi, planner_node, required_node};
use crate::plan::fields::{child, set_fields, write_fields};
use crate::plan::host::client::{fd_get, fd_ptr, read};
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;

use crate::plan::host::scope::summary;
use crate::plan::host::{invoke, pg, snapshot};
use crate::plan::pb::{host_ref, planner_root, typed};
use core::ffi::{c_char, c_void};
use sift_abi::PgNode;
use sift_abi::ffi::CSiftConnStamp;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::{Node, PlannerInfo, RangeTblEntry};

unsafe extern "C" {
    fn InstrEndLoop(ins: *mut c_void);
}
pub(crate) type Entry<'a> = Option<PgRef<'a, RangeTblEntry>>;

pub(crate) fn planner_entry(root: Option<PgRef<'_, PlannerInfo>>, index: u64) -> Entry<'_> {
    let rti = u32::try_from(index).ok()?;
    if rti == 0 {
        return None;
    }
    root?.rte(rti)
}
pub(crate) fn table_entry(table: PgListRef<'_, Node>, index: u64) -> Entry<'_> {
    table.get(index.checked_sub(1)? as usize)?.cast()
}
pub fn path_info(a: Option<PgRef<'_, sys::Path>>) -> Result<[u64; 4], SiftError> {
    let node = a;
    let (code, sub, scan) = jpg_path_tag_and_sub(a);
    let pi = crate::plan::join::pg::u64_p(read::path_param(node));
    let par = crate::plan::join::pg::u64_p(read::path_parent(node));
    let ps = read::path_safe(node);
    let pa = read::path_aware(node);
    let pk = crate::plan::join::pg::u64_p(read::path_keys(node));
    let ptype = read::path_type(node);
    let rok = if par != 0 { read::relopt_reloptkind(planner_node(&node_ptr(par))) } else { 99 };
    let g6 = snapshot::immutable_tags();
    let is_upper = par != 0 && (rok == 4 || rok == 5); // RELOPT_UPPER_REL / OTHER_UPPER_REL
    Ok([
        code | (u64::from(scan) << 8)
            | (u64::from(pi != 0) << 9)
            | (u64::from(is_upper) << 10)
            | (u64::from(ps != 0) << 11)
            | (u64::from(pa != 0) << 12)
            | (u64::from(pk != 0) << 13)
            | (u64::from(rok == 0) << 14)
            | (u64::from(rok == 2) << 15)
            | (u64::from(ptype == g6.seq_scan) << 16)
            | (u64::from(ptype == g6.values_scan) << 17)
            | (u64::from(ptype == g6.index_only) << 18),
        sub,
        par,
        pi,
    ])
}
pub fn register_relation_oid(root: Option<PgRef<'_, sys::PlannerInfo>>, relid: u64) -> Result<(), SiftError> {
    if let Some(global) = root.and_then(|r| r.glob()).filter(|_| relid != 0) {
        let relations = global.relation_oids().as_ptr().cast();
        write_fields!(global, relationOids = pg::append_oid(relations, relid)?.cast());
    }
    Ok(())
}
pub fn path_children(a: Option<PgRef<'_, sys::Path>>) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let p = a.as_ptr().cast::<PgNode>();
    match node_tags(p, false).3 {
        14 => out[0] = child!(&p, AppendPath, subpaths).as_ptr() as u64,
        15 => out[0] = child!(&p, MergeAppendPath, subpaths).as_ptr() as u64,
        8 => out[0] = child!(&p, SubqueryScanPath, subpath).as_ptr() as u64,
        33 => {
            let path = required_node::<sys::RecursiveUnionPath>(&p)?;
            out = [path.leftpath().as_ptr() as u64, path.rightpath().as_ptr() as u64, 0, 0];
        }
        32 => {
            let [left, right] = required_node::<sys::SetOpPath>(&p)?.inputs();
            out = [left.as_ptr() as u64, right.as_ptr() as u64, 0, 0];
        }
        _ => {}
    }
    Ok(out)
}
pub fn index_path_clauses(a: Option<PgRef<'_, sys::IndexPath>>) -> Result<NodeOpt<'_>, SiftError> {
    let mut rinfos = ptr::null_mut();
    if let Some(path) = a {
        for ic in path.indexclauses().iter() {
            rinfos = pg::append(rinfos, fd_ptr(ic.as_ptr().cast(), FD_INDEXCLAUSE_RINFO))?;
        }
    }
    Ok(unsafe { PgRef::from_raw(rinfos) })
}
pub(crate) fn join_custom_path<'a>(
    kind: u64,
    rel: PgRef<'a, sys::RelOptInfo>,
    [startup, total, rows]: [f64; 3],
    private: PgListRef<'a, Node>,
    children: PgListRef<'a, sys::Path>,
    disabled: i32,
    parallel: bool,
    safe: bool,
    workers: i32,
) -> Result<pg::PathCandidate<'a>, SiftError> {
    // SAFETY: the join registry owns these method tables for the backend lifetime.
    let methods = unsafe { PgRef::from_raw(join_cb(17 + kind)?.cast()) };
    let path = crate::plan::rewrites::path_build::make_path_impl(
        Some(rel),
        methods,
        startup,
        total,
        rows,
        PgListRef::NIL,
        private,
        children,
    )?
    .parallelism(parallel, safe, workers);
    if disabled >= 0 {
        pg::set_disabled(path.path().as_ptr().cast(), i64::from(disabled))?;
    }
    summary::force_price(planner_node(&(path.path().as_ptr()).cast()))?;
    Ok(path)
}
pub fn custom_scan_plan<'pg>(
    b: u64,
    value0: PgListRef<'_, sift_pg_sys::Node>,
    value1: PgListRef<'_, sift_pg_sys::Node>,
    value2: u64,
    value3: PgListRef<'_, sift_pg_sys::Node>,
    value4: PgListRef<'_, sift_pg_sys::Node>,
    value5: PgListRef<'_, sift_pg_sys::Node>,
    value6: u64,
) -> Result<Option<PgRef<'pg, sys::CustomScan>>, SiftError> {
    let m = join_cb(21 + b)?;
    let cs = pg::make_node::<sys::CustomScan>(22)?;
    set_fields!(cs.as_ptr().cast(), Plan, targetlist = value0.as_ptr().cast(), qual = value1.as_ptr().cast());
    crate::plan::fields::write_fields!(
        cs,
        flags = value2 as _,
        custom_plans = value3.as_ptr().cast(),
        custom_scan_tlist = value4.as_ptr().cast(),
        custom_private = value5.as_ptr().cast(),
        custom_exprs = u2p(value6).cast(),
        methods = m.cast()
    );
    Ok(Some(cs))
}
pub fn page_costs(a: u64) -> Result<u64, SiftError> {
    let ap = pg::page_costs(a)?;
    Ok(ap.random.to_bits())
}
pub(crate) fn target_sort_cost(root: PgRef<'_, PlannerInfo>, path: PgRef<'_, sys::Path>) -> Result<f64, SiftError> {
    let width = path.pathtarget().map_or(0, |t| t.width());
    Ok(pg::sort_cost(
        root.as_ptr().cast(),
        path.total_cost(),
        path.rows(),
        i64::from(width),
        0.0,
        snapshot::planner_settings().work_mem,
        -1.0,
    )?
    .total)
}
pub fn pathkeys_prefix(a: NodeOpt<'_>, b: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let ap = pg::pathkeys_prefix(a, b)?;
    Ok((ap.contained, ap.prefix as u64))
}
pub(crate) fn materialize_paths(
    root: PgRef<'_, PlannerInfo>,
    join: PgRef<'_, sys::RelOptInfo>,
    inner: PgRef<'_, sys::RelOptInfo>,
    extra: PgRef<'_, sys::JoinPathExtraData>,
    kind: i32,
    paths: &[PgRef<'_, sys::NestPath>],
) -> Result<(), SiftError> {
    pg::materialize_paths(
        opt_abi(Some(root)),
        opt_abi(Some(join)),
        opt_abi(Some(inner)),
        opt_abi(Some(extra)),
        kind as u64,
        unsafe { PgRef::from_raw(paths.as_ptr().cast_mut().cast()) },
        paths.len() as i64,
    )?;
    Ok(())
}
pub fn packed_bytes(a: u64) -> Result<(u64, u64), SiftError> {
    let ap = pg::packed_bytes(a)?;
    Ok(((ap.data) as usize as u64, ap.len))
}
/// Ends the loop of the instrumentation of `ps` and reads its tuples, filtered rows and loops, if it has one.
pub fn instrumentation_totals(ps: PgRef<'_, Node>) -> Result<Option<[f64; 4]>, SiftError> {
    let instrument =
        crate::plan::host::join::structs::tail::state_exprs(planner_node(&ps.as_ptr().cast()), 0)?[3].as_ptr();
    if instrument.is_null() {
        return Ok(None);
    }
    // SAFETY: `instrument` is the live instrumentation of `ps`.
    crate::plan::host::invoke::caught!(InstrEndLoop, instrument.cast())?;
    let fields = [
        FD_INSTRUMENTATION_NTUPLES,
        FD_INSTRUMENTATION_NFILTERED1,
        FD_INSTRUMENTATION_NFILTERED2,
        FD_INSTRUMENTATION_NLOOPS,
    ];
    Ok(Some(fields.map(|field| f64::from_bits(fd_get(instrument.cast_const(), field)))))
}
pub fn vec_datum_res(a: *const PgNode, b: u64, value0: u64, value1: u64) -> Result<(u64, u64), SiftError> {
    unsafe {
        let (datum, null) = ext::vec_datum_res(&*a.cast(), b as u16, value0 as u32, value1 as i32)?;
        Ok((datum, u64::from(null)))
    }
}
fn store_conn(ops: NodeOpt<'_>) -> Option<&'_ PgNode> {
    invoke::live!(ops.as_ptr().cast::<CSiftStoreOps>()).and_then(|o| invoke::live!(o.conn.cast::<PgNode>()))
}
/// The connection of the parent key and the OID of the parent's index.
pub fn dimension_cache_open(
    ops: NodeOpt<'_>,
    heap: Option<PgRef<'_, sys::RelationData>>,
    index: Option<PgRef<'_, sys::RelationData>>,
    fact_att: u64,
    parent_oid: u64,
    key_col: u64,
) -> Result<(i32, u64), SiftError> {
    let mut parent_index = 0u32;
    let conn = crate::plan::host::pg::connection(
        store_conn(ops).map_or(ptr::null_mut(), |c| ptr::from_ref(c).cast_mut()),
        heap.as_ptr().cast::<PgNode>(),
        index.as_ptr().cast::<PgNode>(),
        fact_att as i16,
        parent_oid as u32,
        key_col as i16,
        (&raw mut parent_index).cast(),
    )?;
    Ok((conn as i32, u64::from(parent_index)))
}
/// Why the connection cannot prove the parent rows, and whether its stamp is clean.
pub fn dimension_cache_find(
    ops: NodeOpt<'_>,
    index: NodeOpt<'_>,
    conn: u64,
    stamp: &mut CSiftConnStamp,
) -> Result<(*const c_char, bool), SiftError> {
    let mut clean = false;
    let why = crate::plan::host::pg::connection_proof(
        store_conn(ops).map_or(ptr::null_mut(), |c| ptr::from_ref(c).cast_mut()),
        index.as_ptr(),
        conn as i32,
        ptr::from_mut(stamp).cast(),
        (&raw mut clean).cast(),
    )?;
    Ok((why.cast(), clean))
}
pub fn store_ops_for_oid(a: u64, b: u64) -> Result<(u64, u64, u64), SiftError> {
    let ops = hooks::store_ops_for_oid(a as u32, b != 0)?.cast::<CSiftStoreOps>();
    let store = invoke::live!(ops);
    let zone = store.is_some_and(|o| !o.zone.is_null());
    let rk = crate::plan::scope::pg::store::capabilities(store) >> 6 & 1;
    Ok((ops as u64, u64::from(zone), rk))
}
pub fn lead_heap_att(
    a: NodeOpt<'_>,
    b: NodeOpt<'_>,
    value0: NodeOpt<'_>,
    value1: NodeOpt<'_>,
    value3: NodeOpt<'_>,
    value6: NodeOpt<'_>,
) -> Result<(u64, u64), SiftError> {
    let lead = i64::from(unsafe { ext::sift_agg_lead_heap_att(PgRef::from_raw(value3.as_ptr().cast())) }?) as u64;
    join_key_share(a, b, lead, value0, host_ref(typed::<sys::RelOptInfo>(value1)), value6)
}
pub fn agg_cost(
    a: NodeOpt<'_>,
    b: NodeOpt<'_>,
    value0: NodeOpt<'_>,
    value1: NodeOpt<'_>,
    value2: u64,
) -> Result<(u64, u64), SiftError> {
    let spec = unsafe { PgRef::from_raw(value1.as_ptr().cast()) };
    let (open, scan) = crate::plan::pb::price_bytes::agg_cost_rs(
        planner_root(a),
        host_ref(typed::<sys::RelOptInfo>(b)),
        host_ref(typed::<sys::IndexOptInfo>(value0)),
        spec,
        f64::from_bits(value2),
    )?;
    Ok((open.to_bits(), scan.to_bits()))
}
pub fn table_spec_cost(
    a: NodeOpt<'_>,
    b: NodeOpt<'_>,
    value0: u64,
    value1: NodeOpt<'_>,
    value2: u64,
) -> Result<(u64, u64), SiftError> {
    let (mut open, mut scan) = (0.0f64, 0.0f64);
    invoke::caught!(
        ext::sift_agg_table_spec_cost,
        a.as_ptr().cast(),
        b.as_ptr().cast(),
        value0 as u32,
        value1.as_ptr().cast(),
        f64::from_bits(value2),
        &raw mut open,
        &raw mut scan
    )?;
    Ok((open.to_bits(), scan.to_bits()))
}
pub fn group_spill_cost(a: NodeOpt<'_>, b: u64, value0: u64) -> Result<u64, SiftError> {
    let spec = unsafe { &*a.as_ptr().cast() };
    Ok(crate::plan::pb::cost::group_spill_cost_rs(spec, f64::from_bits(b), f64::from_bits(value0))?.0.to_bits())
}
pub fn base_lead_att(
    root: NodeOpt<'_>,
    base: NodeOpt<'_>,
    fact: Option<PgRef<'_, sys::Var>>,
    dimension: Option<PgRef<'_, sys::RelOptInfo>>,
    relid: u32,
    table: bool,
    index: crate::pg::PlanIndexOpt<'_>,
    distinct: Option<PgRef<'_, sys::Var>>,
) -> Result<(u64, u64), SiftError> {
    let lead = crate::plan::pb::cost_share::base_lead_att(relid, table, index)?;
    join_key_share(root, base, lead as u64, opt_abi(fact), host_ref(dimension), opt_abi(distinct))
}
pub fn cte_fold_consts<'pg>(a: u64) -> Result<Option<PgRef<'pg, sys::Const>>, SiftError> {
    let (ok, f) = ext::sift_cte_fold_consts(unsafe { PgRef::from_raw(node_ptr(a)) })?;
    if ok { Ok(typed(f)) } else { Ok(None) }
}
pub fn doc_present_var<'p>(a: NodeOpt<'p>, b: NodeOpt<'p>) -> Result<NodeOpt<'p>, SiftError> {
    let Some(plan) = a else { return Ok(None) };
    let plan = unsafe { &*plan.as_ptr().cast() };
    crate::plan::qual::filter::doc_present_var(plan, b)
}
fn join_key_share(
    root: NodeOpt<'_>,
    rel: NodeOpt<'_>,
    lead: u64,
    fact: NodeOpt<'_>,
    dimension: crate::pg::PlanRelOpt<'_>,
    distinct: NodeOpt<'_>,
) -> Result<(u64, u64), SiftError> {
    let mut rows = 0.0f64;
    let share = invoke::caught!(
        ext::sift_agg_join_key_share,
        root,
        host_ref(typed::<sys::RelOptInfo>(rel)),
        lead as i16,
        fact,
        dimension,
        distinct,
        PgRef::from_raw((&raw mut rows).cast())
    )?
    .to_bits();
    Ok((share, rows.to_bits()))
}
pub fn storeops_conn(a: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(invoke::live!(a.as_ptr().cast::<CSiftStoreOps>()).is_some_and(|o| !o.conn.is_null())))
}
