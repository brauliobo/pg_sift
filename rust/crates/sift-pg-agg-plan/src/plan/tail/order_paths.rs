#![cfg(feature = "host-pg")]
use crate::guard;
use crate::hooks::{sift_agg_has_numeric_paths, sift_agg_spec_path_avgs};
use crate::ile::host_spec;
use crate::pg::{
    NodeOpt, PlanRootOpt, borrow_node, node_ptr, opt_abi, planner_list, planner_node, required_node, tagged,
};
use crate::plan::abi::rewrite::{
    REWRITE_TAG_CUSTOM_PATH as TAG_CUSTOM_PATH, REWRITE_TAG_INCSORT_PATH as TAG_INCSORT_PATH,
    REWRITE_TAG_PROJ_PATH as TAG_PROJ_PATH, REWRITE_TAG_SORT_PATH as TAG_SORT_PATH, REWRITE_TAG_VAR as TAG_VAR,
    TAG_SUBQ_PATH,
};
use crate::plan::bridge::pg::{
    list_concat_copy, list_copy, list_first, list_member, list_nth, list_ptrs, pg_equal, tag_of,
};
use crate::plan::fields::typed;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};

use crate::plan::bridge::pt::PtRestHost;
use crate::plan::cte::leaf::node_list;
use crate::plan::host::client::{list_replace, read};
use crate::plan::host::cte::expressions;
use crate::plan::host::pg::PathCandidate;
use crate::plan::host::pg::RelationPaths;
use crate::plan::host::rewrite::{catalog, set};
use crate::plan::host::{rewrite as nodes, snapshot};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_cost::plan_tail::{order_plan::ordered_copy_costs, run_plan_tail_entry};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;
use sift_pg_sys::pg as sys;

fn unpack_orderable_spec(priv_list: u64) -> Result<Option<OwnedAggSpec>, SiftError> {
    let Some(s) = OwnedAggSpec::unpack(planner_list(&list_first(planner_list(&node_ptr(priv_list))).as_ptr().cast()))?
    else {
        return Ok(None);
    };
    // SAFETY: `s` owns a live unpacked `CSiftAggSpec`.
    let (pavgs, hnum) = (sift_agg_spec_path_avgs(&s), sift_agg_has_numeric_paths(Some(&s)));
    if s.topk > 0 || s.rows || s.lock_k > 0 || s.par_strategy != 0 || s.keys.count() == 0 || pavgs > 0 || hnum {
        s.free()?;
        return Ok(None);
    }
    Ok(Some(s))
}
fn run_order_entry(entry: u32, args: &[u64]) -> Result<[u64; 2], SiftError> {
    let ob = core::cell::RefCell::new(OrderBuild {
        pending: Vec::new(),
        s: None,
        scan_tlist: None,
        paid: false,
        exprs: None,
        any_expr: false,
    });
    let _ext = PtRestHost::bind(|_, a, b, c, d, u, i| {
        // SAFETY: host dispatch passes live PostgreSQL node pointers encoded as `u64`, or 0.
        let (a_ref, c_ref) =
            unsafe { (PgRef::from_raw(crate::pg::node_ptr(a)), PgRef::from_raw(crate::pg::node_ptr(c))) };
        order_ext(&mut ob.borrow_mut(), a_ref, b, c_ref, d, u, i)
    });
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(entry, &host, args, &mut out)?;
    for path in ob.borrow_mut().pending.drain(..) {
        let mut lists = RelationPaths::new(path.owner());
        path.publish(&mut lists)?;
    }
    Ok(out)
}
struct OrderBuild<'pg> {
    pending: Vec<PathCandidate<'pg>>,
    s: Option<OwnedAggSpec>,
    scan_tlist: NodeOpt<'pg>,
    paid: bool,
    exprs: NodeOpt<'pg>,
    any_expr: bool,
}
fn trivial_target(relation: Option<PgRef<'_, sys::RelOptInfo>>, rti: u32) -> bool {
    let exprs = relation.and_then(|r| r.reltarget()).map(|t| t.exprs()).unwrap_or_default();
    let target =
        relation.and_then(|r| r.subroot()).and_then(|root| root.parse()).map(|q| q.target_list()).unwrap_or_default();
    exprs.len() == target.len()
        && exprs.iter().enumerate().all(|(i, node)| {
            node.and_then(|n| n.cast::<sift_pg_sys::pg::Var>())
                .is_some_and(|v| v.varno() as u32 == rti && v.varattno() as usize == i + 1)
        })
}
fn parent_group_pathkeys<'pg>(root: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let planner = typed::<sys::PlannerInfo>(root);
    if planner.and_then(|r| r.parent_root()).is_some_and(|p| {
        (!p.query_pathkeys().is_empty() || !p.window_pathkeys().is_empty())
            && p.parse().is_none_or(|q| q.limit_count().is_none())
    }) {
        let gc = read::planner_groups(planner);
        let tl = read::query_target_list(planner.and_then(|r| r.parse()));
        Ok(unsafe { borrow_node(catalog::sort_pathkeys(root.as_ptr(), gc.cast(), tl.cast())?) })
    } else {
        Ok(None)
    }
}
fn wanted_orders<'pg>(root: NodeOpt<'pg>, extra: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let mut wanted: NodeOpt<'pg> = None;
    for pks in [
        crate::plan::fields::child!(root, PlannerInfo, window_pathkeys),
        crate::plan::fields::child!(root, PlannerInfo, distinct_pathkeys),
        crate::plan::fields::child!(root, PlannerInfo, sort_pathkeys),
        extra,
    ] {
        if pks.is_some() && !list_member(wanted, pks)? {
            wanted = expressions::append(wanted, pks)?;
        }
    }
    if let Some(query) = typed::<sys::PlannerInfo>(root).and_then(|p| p.parse()) {
        for window in query.window_clause().of::<sys::WindowClause>() {
            let clauses =
                list_concat_copy(window.partition_clause().as_ptr().cast(), window.order_clause().as_ptr().cast())?;
            let pathkeys = catalog::sort_pathkeys(root.as_ptr(), clauses, query.target_list().as_ptr().cast())?;
            let keys = unsafe { borrow_node(pathkeys) };
            if keys.is_some() && !list_member(wanted, keys)? {
                wanted = expressions::append(wanted, keys)?;
            }
        }
    }
    Ok(wanted)
}
fn make_ordered_copy<'pg>(
    root: NodeOpt<'pg>,
    cp: NodeOpt<'_>,
    pathkeys: NodeOpt<'pg>,
    s: &CSiftAggSpec,
    paid: bool,
) -> Result<PathCandidate<'pg>, SiftError> {
    let top = catalog::copy_custom(cp.as_ptr())?;
    set::path_keys(required_node(&top)?, planner_list(&pathkeys.as_ptr()), 0);
    if !paid {
        let parent = read::path_parent(typed(cp));
        let sort =
            crate::plan::host::pg::sort_path(root.as_ptr(), parent.cast(), cp.as_ptr(), pathkeys.as_ptr(), -1.0)?;
        let cp1 = nodes::path_cost(tagged(cp).and_then(PgRef::cast));
        let s1 = nodes::path_cost(planner_node(&sort));
        let dis = f64::from_bits(catalog::disabled_sort_cost()?);
        let cpu_op = snapshot::planner_settings().operator_cost;
        let force = snapshot::planner_settings().flags & 2 != 0;
        let (st, tot) = ordered_copy_costs(
            f64::from_bits(cp1[2]),
            f64::from_bits(s1[1]),
            f64::from_bits(s1[2]),
            f64::from_bits(s1[0]),
            dis,
            cpu_op,
            if force { 1e-6 } else { 1.0 },
        );
        set::path_cost(required_node(&top)?, st.to_bits(), tot.to_bits());
    }
    let priv_l = list_copy(node_ptr(nodes::path_children(tagged(cp).and_then(PgRef::cast))[2]))?.cast::<PgList>();
    let packed = host_spec::pack_spec(s)?.as_ptr().cast::<PgNode>();
    list_replace(planner_list(&(priv_l as *mut PgNode)), 0, planner_node(&(packed as *mut PgNode)))?;
    set::custom_private(required_node(&top)?, planner_list(&priv_l.cast()));
    // SAFETY: copy_custom allocated a distinct custom path.
    unsafe { PathCandidate::new(top) }
}
fn allocation<T>(items: &[T]) -> Option<PgRef<'_, T>> {
    items.first().and_then(|item| unsafe { PgRef::from_raw(ptr::from_ref(item)) })
}
#[derive(Debug)]
pub struct OwnedAggSpec(core::ptr::NonNull<CSiftAggSpec>);
impl OwnedAggSpec {
    pub fn unpack(node: PgListRef<'_, sys::Node>) -> Result<Option<Self>, SiftError> {
        let s: *mut CSiftAggSpec = host_spec::unpack_spec(planner_list(&node.as_ptr().cast()), None)?.as_ptr();
        Ok(core::ptr::NonNull::new(s).map(Self))
    }
    pub fn free(self) -> Result<(), SiftError> {
        // SAFETY: `self.0` was allocated by `unpack_spec` and is consumed here.
        let sp = unsafe { self.0.as_ref() };
        for p in [
            allocation(&sp.parts).map(|p| p.as_ptr().cast()),
            allocation(&sp.part_atts).map(|p| p.as_ptr().cast()),
            allocation(&sp.keys).map(|p| p.as_ptr().cast()),
            allocation(&sp.calls).map(|p| p.as_ptr().cast()),
            allocation(&sp.sets).map(|p| p.as_ptr().cast()),
            allocation(&sp.funcs).map(|p| p.as_ptr().cast()),
            Some(sp.out.cast::<c_void>()),
            Some(sp.ext.cast::<c_void>()),
            Some(self.0.as_ptr().cast::<c_void>()),
        ]
        .into_iter()
        .flatten()
        {
            if !p.is_null() {
                let _ = crate::plan::host::pg::free(p.cast())?;
            }
        }
        Ok(())
    }
}
impl core::ops::Deref for OwnedAggSpec {
    type Target = CSiftAggSpec;
    fn deref(&self) -> &CSiftAggSpec {
        // SAFETY: `self.0` is live until `OwnedAggSpec::free` consumes `self`.
        unsafe { self.0.as_ref() }
    }
}
impl core::ops::DerefMut for OwnedAggSpec {
    fn deref_mut(&mut self) -> &mut CSiftAggSpec {
        // SAFETY: `self.0` is uniquely owned until `OwnedAggSpec::free` consumes `self`.
        unsafe { self.0.as_mut() }
    }
}
fn order_ext<'pg>(
    b: &mut OrderBuild<'pg>,
    a: NodeOpt<'pg>,
    c_arg: u64,
    c: NodeOpt<'pg>,
    d: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let methods = snapshot::plan_methods();
    let path_ptr = node_ptr(c_arg);
    match d {
        1 => {
            if tag_of(typed(a)) != TAG_CUSTOM_PATH {
                return Ok(out);
            }
            let p0 = nodes::path(tagged(a).and_then(PgRef::cast));
            let p2 = nodes::path_children(tagged(a).and_then(PgRef::cast));
            if (node_ptr(p2[1]) != methods.group.cast() && node_ptr(p2[1]) != methods.push.cast())
                || ((p0[0] >> 16) & 1) != 0
            {
                return Ok(out);
            }
            let Some(mut sp) = unpack_orderable_spec(p2[2])? else {
                return Ok(out);
            };
            let scan_tlist = list_nth(planner_list(&node_ptr(p2[2])), 1).as_ptr().cast::<c_void>();
            let paid = sp.nord > 0;
            let nkeys = sp.keys.count() as u64;
            sp.nord = 0;
            sp.ord_expr = ptr::null_mut();
            b.s = Some(sp);
            b.scan_tlist = unsafe { borrow_node(scan_tlist) };
            b.paid = paid;
            b.exprs = None;
            b.any_expr = false;
            out = [1, scan_tlist as usize as u64, nkeys, 0];
        }
        2 => {
            if let Some(s) = b.s.take() {
                s.free()?;
            }
        }
        3 => {
            let max_items = snapshot::expression_limits().topk_items as i32;
            let Some(sp) = b.s.as_deref_mut() else {
                return Ok(out);
            };
            if sp.nord >= max_items {
                return Ok(out);
            }
            let pk = nodes::pathkey(typed(a));
            let idx = sp.nord as usize;
            sp.ord[idx] = CSiftAggTopKItem {
                pos: in_i32[0],
                sortop: c_arg as u32,
                collid: pk[1] as u32,
                nulls_first: (pk[0] >> 32) != 0,
            };
            sp.nord += 1;
            b.exprs = expressions::append(b.exprs, c)?;
            b.any_expr |= c.is_some();
            out[0] = 1;
        }
        4 => {
            if let Some(sp) = b.s.as_deref_mut() {
                sp.ord_expr = if b.any_expr { b.exprs.as_ptr().cast() } else { ptr::null_mut() };
                let path = make_ordered_copy(a, opt_abi(planner_node::<sys::CustomPath>(&path_ptr)), c, sp, b.paid)?;
                if c.is_some() {
                    b.pending.push(path);
                } else {
                    out[0] = u64_p(path.into_raw());
                }
            }
        }
        5 => {
            if in_u64.first() == Some(&1) {
                let em =
                    nodes::member(planner_node(&list_nth(planner_list(&a.as_ptr()), c_arg as i32).as_ptr().cast()));
                out = [em[0], em[1], em[2], 0];
            } else {
                let pk = nodes::pathkey(typed(a));
                out = [pk[0], pk[1], pk[2], 0];
            }
        }
        6 => out[0] = catalog::sort_operator(a.as_ptr(), c_arg)?,
        7 => {
            let np = crate::plan::host::pg::make_or_copy(23, a.as_ptr())?;
            let old_sub = node_ptr(nodes::path_children(tagged(a).and_then(PgRef::cast))[0]);
            let wp1 = nodes::path_cost(tagged(a).and_then(PgRef::cast));
            let b1 = nodes::path_cost(planner_node(&path_ptr));
            let os1 = nodes::path_cost(planner_node(&old_sub));
            set::window_child(required_node(&np)?, c_arg);
            set::path_keys(required_node(&np)?, Default::default(), 0);
            let ns = f64::from_bits(wp1[1]) + f64::from_bits(b1[1]) - f64::from_bits(os1[1]);
            let nt = f64::from_bits(wp1[2]) + f64::from_bits(b1[2]) - f64::from_bits(os1[2]);
            set::path_cost(required_node(&np)?, ns.to_bits(), nt.to_bits());
            let _ = unsafe {
                crate::plan::host::pg::adjust_disabled(
                    PgRef::from_raw(np),
                    PgRef::from_raw(node_ptr(c_arg)),
                    PgRef::from_raw(old_sub),
                )
            }?;
            out[0] = (np) as usize as u64;
        }
        8 => {
            let o0 = nodes::path(planner_node(&path_ptr));
            out[0] = crate::pg::p2u(crate::plan::host::pg::project_path(
                a.as_ptr(),
                node_ptr(o0[1]),
                c.as_ptr(),
                node_ptr(o0[2]),
            )?);
        }
        9 => {
            let path = required_node::<sys::Path>(&path_ptr)?;
            let rel = path.parent();
            let required = path.param_info().map(|i| i.ppi_req_outer()).unwrap_or_default();
            let rti = rel.map_or(0, |r| r.relid());
            out[0] = u64_p(crate::plan::host::pg::subquery_path(
                a.as_ptr(),
                rel.as_ptr().cast(),
                c.as_ptr(),
                u64::from(trivial_target(rel, rti)),
                ptr::null_mut(),
                required.as_ptr().cast(),
            )?);
        }
        10 => {
            let subroot = read::relopt_subroot(typed(a));
            let sub_tl =
                read::query_target_list(planner_node(&read::planner_parse(planner_node(&subroot.cast())).cast()))
                    .cast::<c_void>();
            out = [read::relopt_relid(typed(a)) & 0xFFFF, (subroot) as usize as u64, (sub_tl) as usize as u64, 0];
        }
        11 => {
            let w2 = nodes::path_children(planner_node(&path_ptr));
            let wc = nodes::window_clause(w2[1]);
            let ptl = nodes::planner(tagged(a).and_then(PgRef::cast))[3];
            let pks =
                catalog::sort_pathkeys(a.as_ptr(), list_concat_copy(node_ptr(wc[1]), node_ptr(wc[2]))?, node_ptr(ptl))?;
            let sub = w2[0];
            let st = tag_of(planner_node(&node_ptr(sub)));
            let inner = if st == TAG_SORT_PATH || st == TAG_INCSORT_PATH {
                nodes::path_children(planner_node(&node_ptr(sub)))[0]
            } else {
                sub
            };
            out = [(pks) as usize as u64, wc[1], ptl, inner];
        }
        12 => {
            if in_u64.first() == Some(&1) {
                let p1 = nodes::path_cost(tagged(a).and_then(PgRef::cast));
                out[0] = p1[0];
                out[1] = p1[2];
            } else if tag_of(typed(a)) == TAG_PROJ_PATH {
                out[0] = nodes::path_children(tagged(a).and_then(PgRef::cast))[0];
            } else if tag_of(typed(a)) == TAG_SUBQ_PATH {
                out[0] = nodes::path_children(tagged(a).and_then(PgRef::cast))[0];
                out[1] = crate::plan::fields::child!(&a.as_ptr(), Path, parent).as_ptr() as u64;
            }
        }
        14 => {
            let extra = if c_arg == 1 {
                crate::plan::fields::child!(a, PlannerInfo, group_pathkeys)
            } else {
                parent_group_pathkeys(a)?
            };
            out[0] = wanted_orders(a, extra)?.as_ptr() as usize as u64;
        }
        15 => {
            out[0] = crate::plan::fields::child!(&a.as_ptr(), RelOptInfo, pathlist).as_ptr() as u64;
            out[1] = (snapshot::planner_settings().flags >> 1) & 1;
        }
        _ => {}
    }
    Ok(out)
}
pub fn order_paths_impl(
    root: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    out_rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
) -> Result<(), SiftError> {
    let root = opt_abi(Some(root));
    let extra = parent_group_pathkeys(root)?;
    let wanted = wanted_orders(root, extra)?;
    if wanted.is_none() {
        return Ok(());
    }
    let force = snapshot::planner_settings().flags & 2 != 0;
    let max_items = snapshot::expression_limits().topk_items as i32;
    let methods = snapshot::plan_methods();
    let orders = node_list(wanted);
    let pks = orders.get(0);
    if orders.len() == 1 && node_list(pks).len() == 1 && max_items >= 1 {
        let pk = node_list(pks).get(0);
        let mut lists = RelationPaths::new(out_rel);
        let pathlist: Vec<_> = lists.paths().of::<sys::CustomPath>().collect();
        let (mut has_custom, mut cheapest) = (false, 0.0f64);
        for &path in &pathlist {
            let tc = path.path().total_cost();
            if !has_custom || tc < cheapest {
                cheapest = tc;
            }
            has_custom = true;
        }
        if !has_custom {
            return Ok(());
        }
        let (mut added, mut handled) = (Vec::new(), true);
        let pk_info = nodes::pathkey(typed(pk));
        let members: Vec<_> = list_ptrs(crate::pg::u64_const::<PgNode>(pk_info[2])).collect();
        for &path in &pathlist {
            let candidate = Some(path.path());
            let path = opt_abi(Some(path));
            let p0 = nodes::path(candidate);
            let p1 = nodes::path_cost(candidate);
            let p2 = nodes::path_children(candidate);
            let p2_1 = node_ptr(p2[1]);
            if (force && f64::from_bits(p1[2]) > cheapest * 1.01)
                || f64::from_bits(p1[0]) < 2.0
                || (p2_1 != methods.group.cast() && p2_1 != methods.push.cast())
                || ((p0[0] >> 16) & 1) != 0
            {
                continue;
            }
            let Some(mut sp) = unpack_orderable_spec(p2[2])? else {
                continue;
            };
            let scan_tl: Vec<_> = list_ptrs(list_nth(planner_list(&node_ptr(p2[2])), 1).as_ptr().cast()).collect();
            let (mut pos, mut sortop) = (-1i32, 0u32);
            for &em in &members {
                let e = nodes::member(planner_node(&em));
                let e0 = node_ptr(e[0]);
                if e[2] != 0 || tag_of(planner_node(&e0)) != TAG_VAR {
                    continue;
                }
                for (k, &te) in scan_tl.iter().enumerate() {
                    if k as i32 >= sp.keys.count() {
                        break;
                    }
                    let tex = (read::tle_expr(planner_node(&te))).cast::<c_void>();
                    if tag_of(planner_node(&tex.cast())) == TAG_VAR
                        && pg_equal(planner_node(&tex.cast()), planner_node(&e0))?
                    {
                        pos = k as i32;
                        sortop = catalog::sort_operator(pk.as_ptr().cast(), e[1])? as u32;
                        break;
                    }
                }
                if pos >= 0 {
                    break;
                }
            }
            if pos < 0 || sortop == 0 {
                sp.free()?;
                handled = false;
                break;
            }
            let paid = sp.nord > 0;
            sp.nord = 1;
            sp.ord_expr = ptr::null_mut();
            sp.ord[0] =
                CSiftAggTopKItem { pos, sortop, collid: pk_info[1] as u32, nulls_first: (pk_info[0] >> 32) != 0 };
            added.push(make_ordered_copy(root, path, pks, &sp, paid)?);
            sp.free()?;
        }
        if handled {
            for np in added {
                np.publish(&mut lists)?;
            }
            return Ok(());
        }
    }
    let _ = run_order_entry(25, &[root.as_ptr() as usize as u64, out_rel.as_ptr() as usize as u64])?;
    Ok(())
}
pub fn sift_agg_order_push_paths(root: PlanRootOpt<'_>, cp: &PathCandidate<'_>) -> Result<(), SiftError> {
    run_order_entry(26, &[u64_p(root.as_ptr()), u64_p(cp.path().as_ptr())])?;
    Ok(())
}
pub extern "C" fn sift_rs_pl_rest_order_pathlist(
    root: Option<PgRef<'_, sift_abi::HostPlannerInfo>>,
    rel: Option<PgRef<'_, sift_abi::HostRelOptInfo>>,
    rti: u32,
    rte: Option<PgRef<'_, sys::RangeTblEntry>>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    // SAFETY: PostgreSQL owns the root, relation and range entry until this hook returns.
    unsafe {
        guard::run_ffi(err.map_or(ptr::null_mut(), ptr::from_mut), || {
            sift_pg_base::pg::planning::planning(root.as_ptr().cast(), |query| {
                let root = query.root();
                let rel = query.required(rel.as_ptr().cast::<sys::RelOptInfo>())?;
                let rte = query.required(rte.as_ptr().cast::<sys::RangeTblEntry>())?;
                let keys = root.query_pathkeys();
                if snapshot::planner_settings().flags & 1 == 0
                    || rte.rtekind() != sys::RTEKind::RTE_SUBQUERY
                    || keys.is_empty()
                    || rel.reloptkind() != sys::RelOptKind::RELOPT_BASEREL
                {
                    return Ok(());
                }
                let Some(subroot) = rel.subroot() else { return Ok(()) };
                let Some(path) = sift_pg_base::pg::planner::final_path(subroot, false)? else { return Ok(()) };
                let out = run_order_entry(
                    27,
                    &[
                        u64_p(root.as_ptr()),
                        u64_p(rel.as_ptr()),
                        u64_p(keys.as_ptr()),
                        u64_p(subroot.as_ptr()),
                        u64_p(path.as_ptr()),
                    ],
                )?;
                if out[0] != 0 {
                    let sp = crate::plan::host::pg::subquery_path(
                        root.as_ptr().cast(),
                        rel.as_ptr().cast(),
                        node_ptr(out[0]),
                        u64::from(trivial_target(Some(rel), rti)),
                        keys.as_ptr().cast(),
                        rel.lateral_relids().as_ptr().cast(),
                    )?;
                    PathCandidate::new(sp)?.publish(&mut RelationPaths::new(rel))?;
                }
                Ok(())
            })
        })
    }
}
