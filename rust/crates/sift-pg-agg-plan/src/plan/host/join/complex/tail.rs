use super::*;
use crate::hooks;
use crate::pg::NodeOpt;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, read};
use crate::plan::host::inlines::new_node;
use crate::plan::host::scope::summary;
use crate::plan::host::{operations, pg, snapshot};
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::{Node, PlannerInfo, RangeTblEntry};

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
    let p = a;
    let (code, sub, scan) = jpg_path_tag_and_sub(p);
    let pi = crate::plan::join::pg::u64_p(read::path_param(a));
    let par = crate::plan::join::pg::u64_p(read::path_parent(a));
    let ps = read::path_safe(a);
    let pa = read::path_aware(a);
    let pk = crate::plan::join::pg::u64_p(read::path_keys(a));
    let ptype = read::path_type(a);
    let rok = if par != 0 { read::relopt_reloptkind(crate::pg::node_ptr(par)) } else { 99 };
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
    let global = field_pointer(root, FD_PLANNERINFO_GLOB);
    if relid != 0 && !global.is_null() {
        let relations = field_pointer(global, FD_PLANNERGLOBAL_RELATIONOIDS);
        fd_set_ptr(global, FD_PLANNERGLOBAL_RELATIONOIDS, pg::append_oid(relations, relid)?);
    }
    Ok(planned_subplans(root)?.0)
}
pub fn planned_subplans(root: *mut PgNode) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let global = field_pointer(root, FD_PLANNERINFO_GLOB);
    Ok((fd_ptr(global, FD_PLANNERGLOBAL_SUBROOTS), fd_ptr(global, FD_PLANNERGLOBAL_SUBPLANS)))
}
pub fn path_children(a: *mut PgNode) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let p = a;
    match node_tags(p, false).3 {
        14 => out[0] = fd_get(p, FD_APPENDPATH_SUBPATHS),
        15 => out[0] = fd_get(p, FD_MERGEAPPENDPATH_SUBPATHS),
        8 => out[0] = fd_get(p, FD_SUBQUERYSCANPATH_SUBPATH),
        33 => {
            let l = fd_get(p, FD_RECURSIVEUNIONPATH_LEFTPATH);
            let r = fd_get(p, FD_RECURSIVEUNIONPATH_RIGHTPATH);
            out = [l, r, 0, 0];
        }
        32 => {
            let l = fd_get(p, FD_SETOPPATH_LEFTPATH);
            let r = fd_get(p, FD_SETOPPATH_RIGHTPATH);
            out = [l, r, 0, 0];
        }
        _ => {}
    }
    Ok(out)
}
pub fn index_path_clauses(a: *mut PgNode) -> Result<(*mut PgNode, *mut PgNode, *mut PgNode), SiftError> {
    let ic_list = fd_ptr(a, FD_INDEXPATH_INDEXCLAUSES);
    let ix = fd_ptr(a, FD_INDEXPATH_INDEXINFO);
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
pub(crate) fn subpath_target(path: Option<PgRef<'_, sys::Path>>) -> u64 {
    path.and_then(|p| p.pathtarget()).map_or(0, |target| crate::pg::p2u(target.as_ptr()))
}
pub(crate) fn unique_target(path: PgRef<'_, sys::UniquePath>) -> (u64, u64) {
    let sorted =
        snapshot::immutable_tags().pg_version < 190_000 && fd_get(path.as_ptr().cast(), FD_UNIQUEPATH_UMETHOD) == 1;
    (subpath_target(path.subpath()), u64::from(sorted))
}
fn join_custom_path(
    kind: u64,
    rel: NodeOpt<'_>,
    [startup, total, rows]: [u64; 3],
    private: NodeOpt<'_>,
    children: NodeOpt<'_>,
) -> Result<*mut PgNode, SiftError> {
    let [startup, total, rows] = [startup, total, rows].map(f64::from_bits);
    pg::custom_path(rel, None, private, children, unsafe { PgRef::from_raw(join_cb(17 + kind)?) }, startup, total, rows)
}
pub fn cost_join_cb(
    a: NodeOpt<'_>,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: NodeOpt<'_>,
    value4: NodeOpt<'_>,
) -> Result<*mut PgNode, SiftError> {
    let cp = join_custom_path(1, a, [value0, value1, value2], value3, value4)?;

    summary::force_price(cp)?;
    Ok(cp)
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
    let cs = new_node(
        22,
        [
            (FD_PLAN_TARGETLIST, value0 as usize as u64),
            (FD_PLAN_QUAL, value1 as usize as u64),
            (FD_CUSTOMSCAN_FLAGS, value2 & 0xFFFF_FFFF),
            (FD_CUSTOMSCAN_CUSTOM_PLANS, value3 as usize as u64),
        ],
    )?;
    fd_set(cs, FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, value4 as usize as u64);
    fd_set_ptr(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE, value5);
    fd_set(cs, FD_CUSTOMSCAN_CUSTOM_EXPRS, value6);
    fd_set_ptr(cs, FD_CUSTOMSCAN_METHODS, m);
    out[0] = cs.cast();
    Ok(out)
}
pub fn custom_path_for_dimension(
    a: NodeOpt<'_>,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: NodeOpt<'_>,
    value4: NodeOpt<'_>,
    value5: u64,
) -> Result<*mut PgNode, SiftError> {
    let cp = join_custom_path(2, a, [value0, value1, value2], value3, value4)?;
    if (value5 as i64) >= 0 {
        pg::set_disabled(cp, value5 as i64)?;
    }
    summary::force_price(cp)?;
    Ok(cp)
}
pub fn qual_cost(a: *mut PgNode, b: *mut PgNode, value0: u64) -> Result<(u64, u64), SiftError> {
    let ap = pg::qual_cost(b, a, i64::from(value0 == 0))?;
    Ok((ap.startup.to_bits(), ap.per_tuple.to_bits()))
}
pub fn cost_join_cb_0_3_5(
    a: NodeOpt<'_>,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: NodeOpt<'_>,
    value4: NodeOpt<'_>,
) -> Result<*mut PgNode, SiftError> {
    let cp = join_custom_path(3, a, [value0, value1, value2], value3, value4)?;
    pg::set_disabled(cp, 0)?;
    summary::force_price(cp)?;
    Ok(cp)
}
pub fn page_costs(a: u64) -> Result<u64, SiftError> {
    let ap = pg::page_costs(a)?;
    Ok(ap.random.to_bits())
}
pub fn left_join_paths(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: *mut PgNode,
) -> Result<u64, SiftError> {
    pg::left_join_paths(a, b, value0, value1, value2)?;
    Ok(0)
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
pub(crate) fn add_join_path(
    rel: PgRef<'_, sys::RelOptInfo>,
    startup: f64,
    total: f64,
    rows: f64,
    private: PgListRef<'_, Node>,
    children: PgListRef<'_, sys::Path>,
    disabled: i32,
    parallel: bool,
    safe: bool,
    workers: i32,
) -> Result<(), SiftError> {
    let methods = join_cb(17)?;
    let cp = pg::make_or_copy(21, core::ptr::null_mut())?;
    let parent = rel.as_ptr().cast();
    fd_set(cp, FD_PATH_PATHTYPE, snapshot::immutable_tags().custom_scan);
    fd_set_ptr(cp, FD_PATH_PARENT, parent);
    fd_set_ptr(cp, FD_PATH_PATHTARGET, rel.reltarget().map_or(core::ptr::null_mut(), |t| t.as_ptr()));
    fd_set(cp, FD_PATH_ROWS, pg::clamp_rows(rows)?.to_bits());
    fd_set(cp, FD_PATH_STARTUP_COST, startup.to_bits());
    fd_set(cp, FD_PATH_TOTAL_COST, total.to_bits());
    fd_set(cp, FD_PATH_PARALLEL_AWARE, u64::from(parallel));
    fd_set(cp, FD_PATH_PARALLEL_SAFE, u64::from(safe));
    fd_set(cp, FD_PATH_PARALLEL_WORKERS, workers as u64);
    fd_set_ptr(cp, FD_CUSTOMPATH_CUSTOM_PATHS, children.as_ptr());
    fd_set_ptr(cp, FD_CUSTOMPATH_CUSTOM_PRIVATE, private.as_ptr());
    fd_set_ptr(cp, FD_CUSTOMPATH_METHODS, methods);
    if disabled >= 0 {
        pg::set_disabled(cp, i64::from(disabled))?;
    }
    summary::force_price(cp)?;
    if parallel {
        pg::add_partial_path(parent, cp)?;
    } else {
        pg::add_path(parent, cp)?;
    }
    Ok(())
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
    paths: &[u64],
) -> Result<(), SiftError> {
    pg::materialize_paths(
        crate::pg::opt_abi(Some(root)),
        crate::pg::opt_abi(Some(join)),
        crate::pg::opt_abi(Some(inner)),
        crate::pg::opt_abi(Some(extra)),
        kind as u64,
        unsafe { PgRef::from_raw(paths.as_ptr().cast_mut().cast()) },
        paths.len() as i64,
    )?;
    Ok(())
}
pub fn slot_values(a: *mut PgNode, b: u64) -> Result<(*mut PgNode, *mut PgNode, *mut PgNode, *mut PgNode), SiftError> {
    let ap = pg::slot_info(a, i64::from(b != 0))?;
    Ok((ap.values, ap.nulls, ap.desc, crate::pg::node_ptr(ap.natts)))
}
pub fn exec_proc_node(a: *mut PgNode) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let ap = pg::proc_node(a)?;
    Ok((ap.slot, ap.is_null.cast()))
}
pub fn exec_with_args(
    a: NodeOpt<'_>,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: u64,
) -> Result<*mut PgNode, SiftError> {
    let args = [value0, value1, value2, value3];
    let mut ap = crate::plan::host::operations::ApJoinExec::default();

    {
        ap.action = 0;
        ap.join = a.as_ptr().cast();
        ap.input = args.as_ptr() as *mut u8;
        operations::join_exec(&mut ap)?;
        Ok(ap.join.cast())
    }
}
pub fn eval_expr(a: *mut PgNode, b: u64) -> Result<(u64, u64), SiftError> {
    let ap = pg::eval_expr(a, u2p(b))?;
    Ok((ap.value, ap.is_null))
}
pub fn release_group_on_reset(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    let cb = join_cb(12)?;
    pg::on_reset(a, cb, b)?;
    Ok(0)
}
pub fn packed_bytes(a: u64) -> Result<(u64, u64), SiftError> {
    let ap = pg::packed_bytes(a)?;
    Ok(((ap.data) as usize as u64, ap.len))
}
pub fn slot_attr(a: *mut PgNode, b: u64) -> Result<(u64, u64), SiftError> {
    let ap = pg::slot_attr(a, b as i64)?;
    Ok((ap.value, ap.is_null))
}
pub fn minimal_tuple(a: *mut PgNode) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let ap = pg::minimal_tuple(a)?;
    Ok((ap.tuple, ap.len.cast()))
}
pub fn planner_cost_units(a: *mut PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [5], p = [a])?;
    Ok((ap.rows.to_bits(), ap.cost.to_bits(), ap.startup.to_bits(), ap.total.to_bits()))
}
pub fn release_join_on_reset(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    let cb = join_cb(13)?;
    pg::on_reset(a, cb, b)?;
    Ok(0)
}
pub fn execute_join_cb(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    let cb = join_cb(11)?;
    pg::on_reset(a, cb, b)?;
    Ok(0)
}
pub fn vec_datum_res(a: *const PgNode, b: u64, value0: u64, value1: u64) -> Result<(u64, u64), SiftError> {
    unsafe {
        let (datum, null) = ext::vec_datum_res(&*a.cast(), b as u16, value0 as u32, value1 as i32)?;
        Ok((datum, u64::from(null)))
    }
}
pub fn store_attribute_info(a: *mut PgNode, b: u64, value0: u64, value1: u64) -> Result<(u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [11, value1], p = [a], i = [b as i64, value0 as i64])?;
    Ok((ap.action, ap.tag))
}
pub fn dimension_cache_open(
    a: NodeOpt<'_>,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: u64,
    value3: u64,
    value4: u64,
) -> Result<(u64, u64), SiftError> {
    let args = [(value0) as usize as u64, (value1) as usize as u64, value2, value3, value4];
    let ap = dimcache_exec(a.as_ptr(), 0, args.as_ptr().cast())?;
    Ok((ap.kind as u64, ap.action))
}
fn dimcache_exec(
    a: *mut PgNode,
    kind: i64,
    args_ptr: *const PgNode,
) -> Result<crate::plan::host::operations::ApJoinExec, SiftError> {
    let mut ap =
        crate::plan::host::operations::ApJoinExec { action: 12, join: a.cast(), kind: kind, ..Default::default() };
    host_op!(ap, join_exec, p[2] = [args_ptr.cast_mut()])?;
    Ok(ap)
}
pub fn dimcache_whole_table(a: NodeOpt<'_>, b: u64) -> Result<(u64, u64), SiftError> {
    crate::plan::dim::cache::dimcache_whole_table(a, b as i16)
        .map(|(heap, att)| (heap as usize as u64, i64::from(att) as u64))
}
pub fn dimension_cache_find(
    a: NodeOpt<'_>,
    value0: NodeOpt<'_>,
    value1: u64,
    value2: NodeOpt<'_>,
) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let args = [value0.as_ptr(), crate::pg::node_ptr(value1), value2.as_ptr()];
    let ap = dimcache_exec(a.as_ptr(), 1, args.as_ptr().cast())?;
    Ok((ap.join.cast(), crate::pg::node_ptr(ap.action)))
}
pub fn dimension_cache_insert(
    a: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: *mut PgNode,
    value3: *mut PgNode,
    value4: *mut PgNode,
    value5: *mut PgNode,
) -> Result<u64, SiftError> {
    let args = [value0, value1, value2, value3, value4, value5];
    let _ = dimcache_exec(a, 2, args.as_ptr().cast())?;
    Ok(0)
}
pub fn dimension_cache_publish(
    a: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: *mut PgNode,
    value3: *mut PgNode,
    value4: *mut PgNode,
    value5: *mut PgNode,
    value6: *mut PgNode,
    value7: *mut PgNode,
) -> Result<u64, SiftError> {
    let args = [value0, value1, value2, value3, value4, value5, value6, value7];
    let _ = dimcache_exec(a, 3, args.as_ptr().cast())?;
    Ok(0)
}
pub fn dimension_cache_scope(
    a: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: *mut PgNode,
) -> Result<u64, SiftError> {
    let args = [value0, value1, value2];
    unsafe {
        let mut ap = crate::plan::host::operations::ApScopeExec::default();
        let out = 0u64;
        ap.action = 6;
        ap.mode = 3;
        ap.scope = a.cast();
        ap.context = args.as_ptr() as *mut _;
        operations::scope_exec(&mut ap)?;
        if !value1.is_null() {
            core::ptr::write_unaligned(value1.cast::<i64>(), ap.action as i64);
        }
        if !value2.is_null() {
            core::ptr::write_unaligned(value2.cast::<i64>(), ap.mode as i64);
        }
        Ok(out)
    }
}
pub fn store_ops_for_oid(a: u64, b: u64) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let ops = { hooks::store_ops_for_oid(a as u32, b != 0)?.cast_mut().cast::<PgNode>() };
    if !ops.is_null() {
        let z = fd_get(ops, FD_SIFTSTOREOPS_ZONE);
        let sc = fd_ptr(ops, FD_SIFTSTOREOPS_SCOPE);
        let mut ea = crate::plan::host::operations::ApScopeExec::default();
        host_op!(ea, scope_exec, u = [6, 100], p = [ops])?;
        let has_rk = ((ea.action >> 6) & 1) != 0;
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
    let (mut open, mut scan) = (0.0f64, 0.0f64);
    let op = (&raw mut open).cast::<c_void>();
    let sc = (&raw mut scan).cast::<c_void>();
    let [x, y, z] = [value0.as_ptr(), value1.as_ptr(), crate::pg::node_ptr(value2)];
    unsafe {
        ext::sift_agg_agg_cost(
            a,
            PgRef::from_raw(b.as_ptr().cast()),
            PgRef::from_raw(x.cast()),
            PgRef::from_raw(y.cast()),
            f64::from_bits((z) as usize as u64),
            PgRef::from_raw(op.cast()),
            PgRef::from_raw(sc.cast()),
        )
    }?;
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
    let mut dv = 0.0f64;
    Ok(unsafe {
        pg_try_call(|| {
            (ext::sift_agg_group_spill_cost(
                a.as_ptr().cast(),
                f64::from_bits(b),
                f64::from_bits(value0),
                (&raw mut dv).cast(),
            ))
            .to_bits()
        })
    }?)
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
    let lead = {
        unsafe {
            pg_try_call(|| (ext::sift_agg_base_lead_att((value3) as u32, (value4) != 0, value5.cast())) as i64 as u64)
        }?
    };
    join_key_share(a, b, lead, [value0, value1, value6])
}
pub fn cte_fold_consts(a: u64) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    // SAFETY: `a` is 0 or a live PG expression node.
    let (ok, f) = ext::sift_cte_fold_consts(unsafe { PgRef::from_raw(crate::pg::node_ptr(a)) })?;
    Ok((crate::pg::node_ptr(u64::from(ok)), f))
}
pub fn doc_present_var(a: NodeOpt<'_>, b: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let mut iv = 0;
    Ok(unsafe {
        pg_try_call(|| {
            (ext::sift_agg_doc_present_var(a.as_ptr().cast(), b.as_ptr().cast(), (&raw mut iv).cast())).cast::<PgNode>()
        })
    }?)
}
pub fn stat_int_span(a: *mut PgNode, b: *mut PgNode) -> Result<[u64; 4], SiftError> {
    let (mut lo, mut hi) = (0i64, 0i64);
    let ok = u64::from(unsafe {
        ext::sift_agg_stat_int_span(
            PgRef::from_raw(a.cast()),
            PgRef::from_raw(b.cast()),
            true,
            (&raw mut lo).cast(),
            (&raw mut hi).cast(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )
    }?);
    Ok([ok, lo as u64, hi as u64, 0])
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
pub fn store_ops_require(relid: u64, is_table: u64) -> Result<*mut PgNode, SiftError> {
    unsafe { pg_try_call(|| hooks::sift_store_ops_require(relid as u32, is_table != 0) as *mut PgNode) }
}
