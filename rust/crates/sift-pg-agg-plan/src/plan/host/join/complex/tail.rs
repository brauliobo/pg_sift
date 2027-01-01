use super::*;
use crate::hooks;
use crate::pg::{NodeOpt, opt_abi, planner_node, required_node};
use crate::plan::fields::{Child, child, set_fields, write_fields};
use crate::plan::host::client::{fd_get, fd_ptr, field_pointer, read};

use crate::plan::host::scope::summary;
use crate::plan::host::{pg, snapshot};
use core::ffi::{c_char, c_void};
use sift_abi::PgNode;
use sift_abi::ffi::CSiftConnStamp;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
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
pub fn path_info(a: *mut PgNode) -> Result<[u64; 4], SiftError> {
    let node = planner_node(&a);
    let p = a;
    let (code, sub, scan) = jpg_path_tag_and_sub(p);
    let pi = crate::plan::join::pg::u64_p(read::path_param(node));
    let par = crate::plan::join::pg::u64_p(read::path_parent(node));
    let ps = read::path_safe(node);
    let pa = read::path_aware(node);
    let pk = crate::plan::join::pg::u64_p(read::path_keys(node));
    let ptype = read::path_type(node);
    let rok = if par != 0 { read::relopt_reloptkind(planner_node(&crate::pg::node_ptr(par))) } else { 99 };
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
pub fn register_relation_oid(root: *mut PgNode, relid: u64) -> Result<*mut PgNode, SiftError> {
    let global = child!(&root, PlannerInfo, glob).as_ptr();
    if relid != 0 && !global.is_null() {
        let global_planner_global = required_node::<sys::PlannerGlobal>(&global)?;
        let relations = Child::node_opt(global_planner_global.relation_oids()).as_ptr();
        write_fields!(global_planner_global, relationOids = pg::append_oid(relations, relid)?.cast());
    }
    Ok(planned_subplans(root)?.0)
}
pub fn planned_subplans(root: *mut PgNode) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let global = child!(&root, PlannerInfo, glob).as_ptr();
    let global_planner_global = crate::pg::planner_node::<sys::PlannerGlobal>(&global);
    Ok((
        global_planner_global.and_then(|v| Child::node_opt(v.subroots())).as_ptr(),
        global_planner_global.and_then(|v| Child::node_opt(v.subplans())).as_ptr(),
    ))
}
pub fn path_children(a: *mut PgNode) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let p = a;
    match node_tags(p, false).3 {
        14 => out[0] = child!(&p, AppendPath, subpaths).as_ptr() as u64,
        15 => out[0] = child!(&p, MergeAppendPath, subpaths).as_ptr() as u64,
        8 => out[0] = child!(&p, SubqueryScanPath, subpath).as_ptr() as u64,
        33 => {
            let path = crate::pg::required_node::<sys::RecursiveUnionPath>(&p)?;
            out = [path.leftpath().as_ptr() as u64, path.rightpath().as_ptr() as u64, 0, 0];
        }
        32 => {
            let [left, right] = crate::pg::required_node::<sys::SetOpPath>(&p)?.inputs();
            out = [left.as_ptr() as u64, right.as_ptr() as u64, 0, 0];
        }
        _ => {}
    }
    Ok(out)
}
pub fn index_path_clauses(a: *mut PgNode) -> Result<(*mut PgNode, *mut PgNode, *mut PgNode), SiftError> {
    let a_index_path = crate::pg::planner_node::<sys::IndexPath>(&a);
    let ic_list = a_index_path.and_then(|v| Child::node_opt(v.indexclauses())).as_ptr();
    let ix = a_index_path.and_then(|v| Child::node_opt(v.indexinfo())).as_ptr();
    let mut rinfos = ptr::null_mut();
    let mut first_ri = core::ptr::null_mut::<PgNode>();
    for (idx, ic) in crate::plan::host::client::list_ptrs(ic_list).enumerate() {
        let ri = fd_ptr(ic, FD_INDEXCLAUSE_RINFO);
        if idx == 0 {
            first_ri = ri.cast();
        }
        rinfos = pg::append(rinfos, ri)?;
    }
    Ok((rinfos, ix, first_ri.cast()))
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
    summary::force_price(path.path().as_ptr().cast())?;
    Ok(path)
}
pub fn custom_scan_plan(
    b: u64,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: u64,
    value3: *mut PgNode,
    value4: *mut PgNode,
    value5: *mut PgNode,
    value6: u64,
) -> Result<[*mut PgNode; 4], SiftError> {
    let mut out = [core::ptr::null_mut(); 4];
    let m = join_cb(21 + b)?;
    let cs = pg::make_or_copy(22, core::ptr::null_mut())?;
    set_fields!(cs, Plan, targetlist = value0.cast(), qual = value1.cast());
    set_fields!(
        cs,
        CustomScan,
        flags = value2 as _,
        custom_plans = value3.cast(),
        custom_scan_tlist = value4.cast(),
        custom_private = value5.cast(),
        custom_exprs = u2p(value6).cast(),
        methods = m.cast()
    );
    out[0] = cs.cast();
    Ok(out)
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
    let instrument = crate::plan::host::join::structs::tail::state_exprs(planner_node(&ps.as_ptr().cast()), 0)?[3];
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
/// The connection of the parent key and the OID of the parent's index.
pub fn dimension_cache_open(
    ops: NodeOpt<'_>,
    heap: *mut PgNode,
    index: *mut PgNode,
    fact_att: u64,
    parent_oid: u64,
    key_col: u64,
) -> Result<(i32, u64), SiftError> {
    let mut parent_index = 0u32;
    let connect = field_pointer(ops.as_ptr(), FD_SIFTSTOREOPS_CONN);
    let conn = crate::plan::host::pg::connection(
        connect,
        heap,
        index,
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
    let proof = field_pointer(ops.as_ptr(), FD_SIFTSTOREOPS_CONN);
    let why = crate::plan::host::pg::connection_proof(
        proof,
        index.as_ptr(),
        conn as i32,
        ptr::from_mut(stamp).cast(),
        (&raw mut clean).cast(),
    )?;
    Ok((why.cast(), clean))
}
pub fn store_ops_for_oid(a: u64, b: u64) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let ops = { hooks::store_ops_for_oid(a as u32, b != 0)?.cast_mut().cast::<PgNode>() };
    if !ops.is_null() {
        let z = fd_get(ops, FD_SIFTSTOREOPS_ZONE);
        let sc = fd_ptr(ops, FD_SIFTSTOREOPS_SCOPE);
        let has_rk = ((crate::plan::scope::pg::store::capabilities(unsafe {
            ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>().as_ref()
        }) >> 6)
            & 1)
            != 0;
        let has_conn = fd_get(ops, FD_SIFTSTOREOPS_CONN) != 0;
        let _ = sc;
        out = [(ops) as usize as u64, u64::from(z != 0), u64::from(has_conn), u64::from(has_rk)];
    }
    Ok((out[0], out[1], out[3]))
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
    join_key_share(a, b, lead, [value0.as_ptr(), value1.as_ptr(), value6.as_ptr()])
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
        unsafe { PgRef::from_raw(a.as_ptr().cast()) },
        unsafe { PgRef::from_raw(b.as_ptr().cast()) },
        unsafe { PgRef::from_raw(value0.as_ptr().cast()) },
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
    let op = (&raw mut open).cast::<c_void>();
    let sc = (&raw mut scan).cast::<c_void>();
    let [x, y, z] = [value0, (value1.as_ptr()) as usize as u64, value2];
    unsafe {
        pg_try_call(|| {
            ext::sift_agg_table_spec_cost(
                a.as_ptr().cast(),
                b.as_ptr().cast(),
                (x) as u32,
                crate::pg::node_ptr(y).cast(),
                f64::from_bits(z),
                op.cast(),
                sc.cast(),
            );
        })
    }?;
    Ok((open.to_bits(), scan.to_bits()))
}
pub fn group_spill_cost(a: NodeOpt<'_>, b: u64, value0: u64) -> Result<u64, SiftError> {
    let spec = unsafe { &*a.as_ptr().cast() };
    Ok(crate::plan::pb::cost::group_spill_cost_rs(spec, f64::from_bits(b), f64::from_bits(value0))?.0.to_bits())
}
pub fn base_lead_att(
    a: NodeOpt<'_>,
    b: NodeOpt<'_>,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value3: u64,
    value4: u64,
    value5: *mut PgNode,
    value6: *mut PgNode,
) -> Result<(u64, u64), SiftError> {
    let lead = crate::plan::pb::cost_share::base_lead_att(value3 as u32, value4 != 0, unsafe {
        sift_pg_base::pg::borrow::PgRef::from_raw(value5.cast())
    })? as i64 as u64;
    join_key_share(a, b, lead, [value0, value1, value6])
}
pub fn cte_fold_consts(a: u64) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    // SAFETY: `a` is 0 or a live PG expression node.
    let (ok, f) = ext::sift_cte_fold_consts(unsafe { PgRef::from_raw(crate::pg::node_ptr(a)) })?;
    Ok((crate::pg::node_ptr(u64::from(ok)), f))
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
    [fact, dimension, distinct]: [*mut PgNode; 3],
) -> Result<(u64, u64), SiftError> {
    let mut rows = 0.0f64;
    let share = unsafe {
        pg_try_call(|| {
            (ext::sift_agg_join_key_share(
                root,
                PgRef::from_raw(rel.as_ptr().cast()),
                (lead) as i16,
                PgRef::from_raw(fact.cast()),
                PgRef::from_raw(dimension.cast()),
                PgRef::from_raw(distinct.cast()),
                PgRef::from_raw((&raw mut rows).cast()),
            ))
            .to_bits()
        })
    }?;
    Ok((share, rows.to_bits()))
}
pub fn storeops_conn(a: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(a.is_some() && fd_get(a.as_ptr(), FD_SIFTSTOREOPS_CONN) != 0))
}
