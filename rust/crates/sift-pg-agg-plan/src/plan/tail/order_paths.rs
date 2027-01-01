#![cfg(feature = "host-pg")]
use crate::guard;
use crate::hooks::{sift_agg_has_numeric_paths, sift_agg_spec_path_avgs};
use crate::ile::host_spec;
use crate::pg::NodeOpt;
use crate::pg::PlanRootOpt;
use crate::pg::borrow_node;
use crate::plan::abi::rewrite::{
    RELOPT_BASEREL, REWRITE_TAG_CUSTOM_PATH as TAG_CUSTOM_PATH, REWRITE_TAG_INCSORT_PATH as TAG_INCSORT_PATH,
    REWRITE_TAG_PROJ_PATH as TAG_PROJ_PATH, REWRITE_TAG_SORT_PATH as TAG_SORT_PATH, REWRITE_TAG_VAR as TAG_VAR,
    TAG_SUBQ_PATH,
};
use crate::plan::bridge::pg::{
    lappend, list_concat_copy, list_copy, list_first, list_len, list_member, list_nth, list_ptrs, pg_equal, tag_of,
};
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::host::client::read;
use crate::plan::host::rewrite::{catalog, set};
use crate::plan::host::{fields, rewrite as nodes, snapshot};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_cost::plan_tail::{order_plan::ordered_copy_costs, run_plan_tail_entry};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};

fn unpack_orderable_spec(priv_list: u64) -> Result<Option<OwnedAggSpec>, SiftError> {
    let Some(s) = OwnedAggSpec::unpack(list_first(crate::pg::node_ptr(priv_list))?)? else {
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
    let ob =
        core::cell::RefCell::new(OrderBuild { s: None, scan_tlist: None, paid: false, exprs: None, any_expr: false });
    let _ext = PtRestHost::bind(|_, a, b, c, d, u, i| {
        order_ext(
            &mut ob.borrow_mut(),
            unsafe { borrow_node(crate::pg::node_ptr(a)) },
            b,
            unsafe { borrow_node(crate::pg::node_ptr(c)) },
            d,
            u,
            i,
        )
    });
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(entry, &host, args, &mut out)?;
    Ok(out)
}
struct OrderBuild<'pg> {
    s: Option<OwnedAggSpec>,
    scan_tlist: NodeOpt<'pg>,
    paid: bool,
    exprs: NodeOpt<'pg>,
    any_expr: bool,
}
fn trivial_target(rel: NodeOpt<'_>, rti: u32) -> Result<bool, SiftError> {
    let mut attno = 1i16;
    for n in list_ptrs(crate::pg::u64_const::<PgNode>(nodes::relation_target(rel.node())[1])) {
        if tag_of(n) != TAG_VAR {
            return Ok(false);
        }
        let v0 = nodes::var(n);
        if (v0[0] as u32) != rti || (v0[1] as i64 as i16) != attno {
            return Ok(false);
        }
        attno += 1;
    }
    let subroot = read::relopt_subroot(rel.node());
    let sub_tl = read::query_target_list(read::planner_parse(subroot)).cast::<c_void>();
    Ok(i32::from(attno) == list_len(sub_tl.cast()) + 1)
}
fn parent_group_pathkeys<'pg>(root: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let pr: *mut PgNode = read::planner_parent(root.node()).cast();
    if !pr.is_null()
        && (nodes::planner_params(pr.cast())[0] != 0 || nodes::planner_keys(pr.cast())[3] != 0)
        && read::query_limit_count(read::planner_parse(pr)).is_null()
    {
        let gc = read::planner_groups(root.node()).cast::<c_void>();
        let tl = read::query_target_list(read::planner_parse(root.node())).cast::<c_void>();
        Ok(unsafe { borrow_node(catalog::sort_pathkeys(root.node(), gc.cast(), tl.cast())?) })
    } else {
        Ok(None)
    }
}
fn wanted_orders<'pg>(root: NodeOpt<'pg>, extra: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let p2 = nodes::planner_keys(root.cast());
    let mut wanted = ptr::null_mut::<PgNode>();
    for pks in [p2[3], p2[2], p2[1], extra.node() as usize as u64] {
        if pks != 0 && !list_member(wanted.cast(), crate::pg::node_ptr(pks))? {
            wanted = lappend(wanted.cast(), pks)?.cast();
        }
    }
    let parse = read::planner_parse(root.node()).cast::<c_void>();
    let tl = read::query_target_list(parse).cast::<c_void>();
    for wc in list_ptrs(read::query_window_clause(parse).cast()) {
        let w = nodes::window_clause(crate::plan::join::pg::u64_p(wc));
        let sc = list_concat_copy(crate::pg::node_ptr(w[1]), crate::pg::node_ptr(w[2]))?;
        let wpk = catalog::sort_pathkeys(root.node(), sc, tl.cast())?;
        if !wpk.is_null() && !list_member(wanted.cast(), wpk)? {
            wanted = (lappend(wanted.cast(), wpk as usize as u64)?).cast();
        }
    }
    Ok(unsafe { borrow_node(wanted) })
}
fn make_ordered_copy<'pg>(
    root: NodeOpt<'pg>,
    cp: NodeOpt<'pg>,
    pathkeys: NodeOpt<'pg>,
    s: &CSiftAggSpec,
    paid: bool,
) -> Result<NodeOpt<'pg>, SiftError> {
    let top = catalog::copy_custom(cp.node())?;
    set::path_keys(top, pathkeys.node(), 0);
    if !paid {
        let parent = read::path_parent(cp.node());
        let sort = catalog::sort_path(root.node(), parent.cast(), cp.node(), pathkeys.node(), (-1.0f64).to_bits())?;
        let cp1 = nodes::path_cost(cp.cast());
        let s1 = nodes::path_cost(sort.cast());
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
        set::path_cost(top, st.to_bits(), tot.to_bits());
    }
    let priv_l = list_copy(crate::pg::node_ptr(nodes::path_children(cp.cast())[2]))?.cast::<PgList>();
    let packed = host_spec::spec_pack_impl(ptr::from_ref(s))?;
    crate::plan::host::client::list_replace(priv_l, 0, packed);
    set::custom_private(top, priv_l.cast());
    Ok(unsafe { borrow_node(top) })
}
fn allocation<T>(items: &sift_pg_base::abi::counted::CountedArray<T>) -> *mut T {
    if items.is_empty() { ptr::null_mut() } else { items.as_ptr().cast_mut() }
}
#[derive(Debug)]
pub struct OwnedAggSpec(core::ptr::NonNull<CSiftAggSpec>);
impl OwnedAggSpec {
    pub fn unpack(node: *const PgList) -> Result<Option<Self>, SiftError> {
        let s: *mut CSiftAggSpec = host_spec::spec_unpack_impl(node, ptr::null_mut())?.cast();
        Ok(core::ptr::NonNull::new(s).map(Self))
    }
    pub fn as_ptr(&self) -> *const CSiftAggSpec {
        self.0.as_ptr()
    }
    pub fn as_mut_ptr(&mut self) -> *mut CSiftAggSpec {
        self.0.as_ptr()
    }
    pub fn free(self) -> Result<(), SiftError> {
        // SAFETY: `self.0` was allocated by `spec_unpack_impl` and is consumed here.
        let sp = unsafe { self.0.as_ref() };
        for p in [
            allocation(&sp.parts).cast::<c_void>(),
            allocation(&sp.part_atts).cast(),
            allocation(&sp.keys).cast(),
            allocation(&sp.calls).cast(),
            allocation(&sp.sets).cast(),
            allocation(&sp.funcs).cast(),
            sp.out.cast::<c_void>(),
            sp.ext.cast::<c_void>(),
            self.0.as_ptr().cast::<c_void>(),
        ] {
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
    match d {
        1 => {
            if tag_of(a.node()) != TAG_CUSTOM_PATH {
                return Ok(out);
            }
            let p0 = nodes::path(a.cast());
            let p2 = nodes::path_children(a.cast());
            if (crate::pg::node_ptr(p2[1]) != methods.group.cast() && crate::pg::node_ptr(p2[1]) != methods.push.cast())
                || ((p0[0] >> 16) & 1) != 0
            {
                return Ok(out);
            }
            let Some(mut sp) = unpack_orderable_spec(p2[2])? else {
                return Ok(out);
            };
            let scan_tlist = list_nth(crate::pg::node_ptr(p2[2]), 1)?.cast::<c_void>();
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
            let pk = nodes::pathkey(a.node());
            let idx = sp.nord as usize;
            sp.ord[idx] = CSiftAggTopKItem {
                pos: in_i32[0],
                sortop: c_arg as u32,
                collid: pk[1] as u32,
                nulls_first: (pk[0] >> 32) != 0,
            };
            sp.nord += 1;
            b.exprs = unsafe { borrow_node(lappend(b.exprs.node(), c.node() as usize as u64)?) };
            b.any_expr |= c.is_some();
            out[0] = 1;
        }
        4 => {
            if let Some(sp) = b.s.as_deref_mut() {
                sp.ord_expr = if b.any_expr { b.exprs.cast() } else { ptr::null_mut() };
                out[0] = make_ordered_copy(a, unsafe { borrow_node(crate::pg::node_ptr(c_arg)) }, c, sp, b.paid)?.node()
                    as usize as u64;
            }
        }
        5 => {
            if in_u64.first() == Some(&1) {
                let em = nodes::member(list_nth(a.node(), c_arg as i32)?.cast());
                out = [em[0], em[1], em[2], 0];
            } else {
                let pk = nodes::pathkey(a.node());
                out = [pk[0], pk[1], pk[2], 0];
            }
        }
        6 => out[0] = catalog::sort_operator(a.node(), c_arg)?,
        7 => {
            let np = crate::plan::host::pg::make_or_copy(23, a.node())?;
            let old_sub = crate::pg::node_ptr(nodes::path_children(a.cast())[0]);
            let wp1 = nodes::path_cost(a.cast());
            let b1 = nodes::path_cost(c_arg as *const _);
            let os1 = nodes::path_cost(old_sub.cast());
            set::window_child(np, c_arg);
            set::path_keys(np, ptr::null_mut(), 0);
            let ns = f64::from_bits(wp1[1]) + f64::from_bits(b1[1]) - f64::from_bits(os1[1]);
            let nt = f64::from_bits(wp1[2]) + f64::from_bits(b1[2]) - f64::from_bits(os1[2]);
            set::path_cost(np, ns.to_bits(), nt.to_bits());
            let _ = unsafe {
                catalog::adjust_disabled(
                    PgRef::from_raw(np),
                    PgRef::from_raw(crate::pg::node_ptr(c_arg)),
                    PgRef::from_raw(old_sub),
                )
            }?;
            out[0] = (np) as usize as u64;
        }
        8 => {
            let o0 = nodes::path(c_arg as *const _);
            out[0] = catalog::project_path(a.node(), o0[1], c.node(), crate::pg::node_ptr(o0[2]))?;
        }
        9 => {
            let rel = read::path_parent(crate::pg::node_ptr(c_arg));
            let rti = (read::relopt_relid(rel) & 0xFFFF) as u32;
            let req = crate::pg::node_ptr(nodes::path_cost(c_arg as *const _)[3]);
            out[0] = (catalog::subquery_path(
                a.node(),
                rel.cast(),
                c.node(),
                u64::from(trivial_target(unsafe { borrow_node(rel) }, rti)?),
                None,
                req,
            )?) as usize as u64;
        }
        10 => {
            let subroot = read::relopt_subroot(a.node());
            let sub_tl = read::query_target_list(read::planner_parse(subroot)).cast::<c_void>();
            out = [read::relopt_relid(a.node()) & 0xFFFF, (subroot) as usize as u64, (sub_tl) as usize as u64, 0];
        }
        11 => {
            let w2 = nodes::path_children(c_arg as *const _);
            let wc = nodes::window_clause(w2[1]);
            let ptl = nodes::planner(a.cast())[3];
            let pks = catalog::sort_pathkeys(
                a.node(),
                list_concat_copy(crate::pg::node_ptr(wc[1]), crate::pg::node_ptr(wc[2]))?,
                crate::pg::node_ptr(ptl),
            )?;
            let sub = w2[0];
            let st = tag_of(crate::pg::node_ptr(sub));
            let inner = if st == TAG_SORT_PATH || st == TAG_INCSORT_PATH {
                nodes::path_children(sub as *const _)[0]
            } else {
                sub
            };
            out = [(pks) as usize as u64, wc[1], ptl, inner];
        }
        12 => {
            if in_u64.first() == Some(&1) {
                let p1 = nodes::path_cost(a.cast());
                out[0] = p1[0];
                out[1] = p1[2];
            } else if tag_of(a.node()) == TAG_PROJ_PATH {
                out[0] = nodes::path_children(a.cast())[0];
            } else if tag_of(a.node()) == TAG_SUBQ_PATH {
                out[0] = nodes::path_children(a.cast())[0];
                out[1] = crate::plan::host::client::fd_get(a.node(), fields::FD_PATH_PARENT);
            }
        }
        14 => {
            let extra = if c_arg == 1 {
                unsafe { borrow_node(read::planner_group_keys(a.node()).cast::<PgNode>()) }
            } else {
                parent_group_pathkeys(a)?
            };
            out[0] = wanted_orders(a, extra)?.node() as usize as u64;
        }
        15 => {
            out[0] = crate::plan::host::client::fd_get(a.node(), fields::FD_RELOPTINFO_PATHLIST);
            out[1] = (snapshot::planner_settings().flags >> 1) & 1;
        }
        16 => {
            let _ = catalog::add_path(a.node(), crate::pg::node_ptr(c_arg))?;
        }
        _ => {}
    }
    Ok(out)
}
pub fn order_paths_impl(root: *mut PgNode, out_rel: *mut PgNode) -> Result<(), SiftError> {
    let extra = parent_group_pathkeys(unsafe { borrow_node(root) })?;
    let wanted = wanted_orders(unsafe { borrow_node(root) }, extra)?;
    if wanted.is_none() {
        return Ok(());
    }
    let force = snapshot::planner_settings().flags & 2 != 0;
    let max_items = snapshot::expression_limits().topk_items as i32;
    let methods = snapshot::plan_methods();
    if list_len(wanted.node()) == 1 && list_len(list_first(wanted.node())?.cast()) == 1 && max_items >= 1 {
        let pks = list_first(wanted.node())?.cast::<c_void>();
        let pk = list_first(pks.cast())?.cast::<c_void>();
        let pathlist: Vec<_> = list_ptrs(read::relopt_pathlist(out_rel).cast()).collect();
        let (mut has_custom, mut cheapest) = (false, 0.0f64);
        for &path in &pathlist {
            if tag_of(path) == TAG_CUSTOM_PATH {
                let tc = f64::from_bits(read::path_total(path));
                if !has_custom || tc < cheapest {
                    cheapest = tc;
                }
                has_custom = true;
            }
        }
        if !has_custom {
            return Ok(());
        }
        let (mut added, mut handled) = (Vec::new(), true);
        let pk_info = nodes::pathkey(pk.cast());
        let members: Vec<_> = list_ptrs(crate::pg::u64_const::<PgNode>(pk_info[2])).collect();
        for &path in &pathlist {
            if tag_of(path) != TAG_CUSTOM_PATH {
                continue;
            }
            let p0 = nodes::path(path.cast());
            let p1 = nodes::path_cost(path.cast());
            let p2 = nodes::path_children(path.cast());
            let p2_1 = crate::pg::node_ptr(p2[1]);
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
            let scan_tl: Vec<_> = list_ptrs(list_nth(crate::pg::node_ptr(p2[2]), 1)?.cast()).collect();
            let (mut pos, mut sortop) = (-1i32, 0u32);
            for &em in &members {
                let e = nodes::member(em);
                let e0 = crate::pg::node_ptr(e[0]);
                if e[2] != 0 || tag_of(e0) != TAG_VAR {
                    continue;
                }
                for (k, &te) in scan_tl.iter().enumerate() {
                    if k as i32 >= sp.keys.count() {
                        break;
                    }
                    let tex = (read::tle_expr(te)).cast::<c_void>();
                    if tag_of(tex.cast()) == TAG_VAR && pg_equal(tex.cast(), e0)? {
                        pos = k as i32;
                        sortop = catalog::sort_operator(pk.cast(), e[1])? as u32;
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
            added.push(
                make_ordered_copy(
                    unsafe { borrow_node(root) },
                    unsafe { borrow_node(path) },
                    unsafe { borrow_node(pks) },
                    &sp,
                    paid,
                )?
                .node(),
            );
            sp.free()?;
        }
        if handled {
            for np in added {
                let _ = catalog::add_path(out_rel, np)?;
            }
            return Ok(());
        }
    }
    let _ = run_order_entry(25, &[(root) as usize as u64, (out_rel) as usize as u64])?;
    Ok(())
}
pub fn sift_agg_order_push_paths(
    root: PlanRootOpt<'_>,
    out_rel: *mut c_void,
    cp: *const c_void,
) -> Result<(), SiftError> {
    run_order_entry(26, &[root.as_ptr() as usize as u64, out_rel as usize as u64, cp as usize as u64])?;
    Ok(())
}
pub unsafe extern "C" fn sift_rs_pl_rest_order_pathlist(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    rti: u32,
    rte: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guard::run_ffi(err, || {
            let (ru, relu, rteu) = (root.cast::<c_void>(), rel, rte);
            if snapshot::planner_settings().flags & 1 == 0
                || (nodes::rte(PgRef::from_raw(rteu.cast()))[0] & 0xFF) != 2
                || read::relopt_subroot(relu).is_null()
                || nodes::planner_params(ru.cast())[0] == 0
                || ((nodes::relation(relu.cast())[0] >> 16) & 0xFF) as u32 != RELOPT_BASEREL
            {
                return Ok(());
            }
            let subroot = read::relopt_subroot(relu);
            let final_rel =
                catalog::upper_rel(PgRef::from_raw(subroot.cast()), snapshot::planner_constants().final_stage)?;
            let ctp = read::relopt_cheapest_total_path(final_rel);
            if ctp.is_null() {
                return Ok(());
            }
            let qpks = nodes::planner_params(ru.cast())[0];
            let out = run_order_entry(
                27,
                &[(ru) as usize as u64, (relu) as usize as u64, qpks, (subroot) as usize as u64, (ctp) as usize as u64],
            )?;
            if out[0] != 0 {
                let lat = nodes::lateral_relations(PgRef::from_raw(relu.cast()))[0];
                let sp = catalog::subquery_path(
                    ru.cast(),
                    relu.cast(),
                    crate::pg::node_ptr(out[0]),
                    u64::from(trivial_target(borrow_node(relu), rti)?),
                    PgRef::from_raw(crate::pg::node_ptr(qpks)),
                    lat,
                )?;
                let _ = catalog::add_path(relu.cast(), sp)?;
            }
            Ok(())
        })
    }
}
