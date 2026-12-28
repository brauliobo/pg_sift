#![cfg(feature = "host-pg")]
use crate::guard;
use crate::hooks::{sift_agg_has_numeric_paths, sift_agg_spec_path_avgs};
use crate::ile::host_spec;
use crate::plan::abi::rewrite::{
    RELOPT_BASEREL, REWRITE_TAG_CUSTOM_PATH as TAG_CUSTOM_PATH,
    REWRITE_TAG_INCSORT_PATH as TAG_INCSORT_PATH, REWRITE_TAG_PROJ_PATH as TAG_PROJ_PATH,
    REWRITE_TAG_SORT_PATH as TAG_SORT_PATH, REWRITE_TAG_VAR as TAG_VAR, TAG_SUBQ_PATH,
};
use crate::plan::bridge::pg::{
    lappend, list_concat_copy, list_copy, list_len, list_member, list_nth, list_to_vec, pg_equal,
    run_pg, tag_of,
};
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::host::client::read;
use crate::plan::host::fields;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::snapshot;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_cost::plan_tail::{order_plan::ordered_copy_costs, run_plan_tail_entry};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;
fn unpack_orderable_spec(priv_list: u64) -> Result<*mut CSiftAggSpec, SiftError> {
    let s: *mut CSiftAggSpec = host_spec::spec_unpack_impl(
        list_nth(priv_list as usize as *mut sift_abi::PgNode, 0)?,
        ptr::null_mut(),
    )?
    .cast();
    let sp = unsafe { &*s };
    let (pavgs, hnum) = unsafe { (sift_agg_spec_path_avgs(s), sift_agg_has_numeric_paths(s)) };
    if sp.topk > 0
        || sp.rows
        || sp.lock_k > 0
        || sp.par_strategy != 0
        || sp.nkeys == 0
        || pavgs > 0
        || hnum
    {
        free_spec_pub(s)?;
        return Ok(ptr::null_mut());
    }
    Ok(s)
}
fn run_order_entry(entry: u32, args: &[u64]) -> Result<[u64; 2], SiftError> {
    let ob = core::cell::RefCell::new(OrderBuild {
        s: ptr::null_mut(),
        scan_tlist: ptr::null_mut(),
        paid: false,
        exprs: ptr::null_mut(),
        any_expr: false,
    });
    let _ext = PtRestHost::bind(|_, a, b, c, d, u, i| {
        order_ext(
            &mut ob.borrow_mut(),
            a as usize as *mut sift_abi::PgNode,
            b,
            c as usize as *mut sift_abi::PgNode,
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
struct OrderBuild {
    s: *mut CSiftAggSpec,
    scan_tlist: *mut sift_abi::PgNode,
    paid: bool,
    exprs: *mut sift_abi::PgNode,
    any_expr: bool,
}
fn trivial_target(rel: *mut sift_abi::PgNode, rti: u32) -> Result<bool, SiftError> {
    let mut attno = 1i16;
    for n in list_to_vec(nodes::relation_target(rel)[1] as usize as *mut PgList)? {
        if tag_of(n as usize as *mut sift_abi::PgNode) != TAG_VAR {
            return Ok(false);
        }
        let v0 = nodes::var(n as usize as *mut sift_abi::PgNode);
        if (v0[0] as u32) != rti || (v0[1] as i64 as i16) != attno {
            return Ok(false);
        }
        attno += 1;
    }
    let subroot = read::relopt_subroot(rel);
    let sub_tl = read::query_target_list(read::planner_parse(subroot)).cast::<c_void>();
    Ok(i32::from(attno) == list_len(sub_tl.cast()) + 1)
}
fn wanted_orders(
    root: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p2 = nodes::planner_keys(root.cast());
    let mut wanted = ptr::null_mut::<sift_abi::PgNode>();
    for pks in [p2[3], p2[2], p2[1], (extra) as usize as u64] {
        if pks != 0 && !list_member(wanted.cast(), pks as usize as *mut sift_abi::PgNode)? {
            wanted = lappend(wanted.cast(), pks)?.cast();
        }
    }
    let parse = read::planner_parse(root).cast::<c_void>();
    let tl = read::query_target_list(parse).cast::<c_void>();
    for wc in list_to_vec(read::query_window_clause(parse))? {
        let w = nodes::window_clause(wc);
        let sc = list_concat_copy(
            w[1] as usize as *mut sift_abi::PgNode,
            w[2] as usize as *mut sift_abi::PgNode,
        )?;
        let wpk = catalog::sort_pathkeys(root, sc, tl.cast())?;
        if !wpk.is_null() && !list_member(wanted.cast(), wpk)? {
            wanted = (lappend(wanted.cast(), wpk as usize as u64)?).cast();
        }
    }
    Ok(wanted.cast())
}
fn make_ordered_copy(
    root: *mut sift_abi::PgNode,
    cp: *mut sift_abi::PgNode,
    pathkeys: *mut sift_abi::PgNode,
    s: *mut CSiftAggSpec,
    paid: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let top = catalog::copy_custom(cp)?;
    set::path_keys(top, pathkeys, 0);
    if !paid {
        let parent = read::path_parent(cp);
        let sort = catalog::sort_path(root, parent.cast(), cp, pathkeys, (-1.0f64).to_bits())?;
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
    let priv_l = list_copy(nodes::path_children(cp.cast())[2] as usize as *mut sift_abi::PgNode)?
        .cast::<PgList>();
    let packed = host_spec::spec_pack_impl(s)?;
    crate::plan::host::client::list_replace(priv_l, 0, packed);
    set::custom_private(top, priv_l.cast());
    Ok(top)
}
pub fn free_spec_pub(s: *mut CSiftAggSpec) -> Result<(), SiftError> {
    if !s.is_null() {
        let sp = unsafe { &*s };
        for p in [
            sp.part_index.cast::<c_void>(),
            sp.part_attno.cast::<c_void>(),
            sp.part_is_table.cast::<c_void>(),
            sp.key.cast::<c_void>(),
            sp.agg.cast::<c_void>(),
            sp.set_mask.cast::<c_void>(),
            sp.func,
            sp.out.cast::<c_void>(),
            sp.ext.cast::<c_void>(),
            s.cast::<c_void>(),
        ] {
            if !p.is_null() {
                let _ = crate::plan::host::pg::free(p.cast())?;
            }
        }
    }
    Ok(())
}
fn order_ext(
    b: &mut OrderBuild,
    a: *mut sift_abi::PgNode,
    c_arg: u64,
    c: *mut sift_abi::PgNode,
    d: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        let methods = snapshot::plan_methods();
        match d {
            1 => {
                if tag_of(a) != TAG_CUSTOM_PATH {
                    return Ok(out);
                }
                let p0 = nodes::path(a.cast());
                let p2 = nodes::path_children(a.cast());
                if (p2[1] as usize as *mut sift_abi::PgNode != methods.group.cast()
                    && p2[1] as usize as *mut sift_abi::PgNode != methods.push.cast())
                    || ((p0[0] >> 16) & 1) != 0
                {
                    return Ok(out);
                }
                let s = unpack_orderable_spec(p2[2])?;
                if s.is_null() {
                    return Ok(out);
                }
                let sp = &mut *s;
                let scan_tlist =
                    list_nth(p2[2] as usize as *mut sift_abi::PgNode, 1)?.cast::<c_void>();
                b.s = s;
                b.scan_tlist = scan_tlist.cast();
                b.paid = sp.nord > 0;
                b.exprs = ptr::null_mut();
                b.any_expr = false;
                sp.nord = 0;
                sp.ord_expr = ptr::null_mut();
                out = [1, scan_tlist as usize as u64, sp.nkeys as u64, 0];
            }
            2 => {
                free_spec_pub(b.s)?;
                b.s = ptr::null_mut();
            }
            3 => {
                let max_items = snapshot::expression_limits().topk_items as i32;
                let sp = &mut *b.s;
                if sp.nord >= max_items {
                    return Ok(out);
                }
                let pk = nodes::pathkey(a);
                let idx = sp.nord as usize;
                sp.ord[idx] = CSiftAggTopKItem {
                    pos: in_i32[0],
                    sortop: c_arg as u32,
                    collid: pk[1] as u32,
                    nulls_first: (pk[0] >> 32) != 0,
                };
                sp.nord += 1;
                b.exprs = lappend(b.exprs, (c) as usize as u64)?;
                b.any_expr |= !c.is_null();
                out[0] = 1;
            }
            4 => {
                (*b.s).ord_expr = if b.any_expr {
                    b.exprs.cast()
                } else {
                    ptr::null_mut()
                };
                out[0] = (make_ordered_copy(
                    a,
                    c_arg as usize as *mut sift_abi::PgNode,
                    c,
                    b.s,
                    b.paid,
                )?) as usize as u64;
            }
            5 => {
                if in_u64.first() == Some(&1) {
                    let em = nodes::member(list_nth(a, c_arg as i32)?.cast());
                    out = [em[0], em[1], em[2], 0];
                } else {
                    let pk = nodes::pathkey(a);
                    out = [pk[0], pk[1], pk[2], 0];
                }
            }
            6 => out[0] = catalog::sort_operator(a, c_arg)?,
            7 => {
                let np = crate::plan::host::pg::make_or_copy(23, a)?;
                let old_sub = nodes::path_children(a.cast())[0] as usize as *mut sift_abi::PgNode;
                let wp1 = nodes::path_cost(a.cast());
                let b1 = nodes::path_cost(c_arg as *const _);
                let os1 = nodes::path_cost(old_sub.cast());
                set::window_child(np, c_arg);
                set::path_keys(np, ptr::null_mut(), 0);
                let ns = f64::from_bits(wp1[1]) + f64::from_bits(b1[1]) - f64::from_bits(os1[1]);
                let nt = f64::from_bits(wp1[2]) + f64::from_bits(b1[2]) - f64::from_bits(os1[2]);
                set::path_cost(np, ns.to_bits(), nt.to_bits());
                let _ =
                    catalog::adjust_disabled(np, c_arg as usize as *mut sift_abi::PgNode, old_sub)?;
                out[0] = (np) as usize as u64;
            }
            8 => {
                let o0 = nodes::path(c_arg as *const _);
                out[0] =
                    catalog::project_path(a, o0[1], c, o0[2] as usize as *mut sift_abi::PgNode)?;
            }
            9 => {
                let rel = read::path_parent(c_arg as usize as *mut sift_abi::PgNode);
                let rti = (read::relopt_relid(rel) & 0xFFFF) as u32;
                let req = nodes::path_cost(c_arg as *const _)[3] as usize as *mut sift_abi::PgNode;
                out[0] = (catalog::subquery_path(
                    a,
                    rel.cast(),
                    c,
                    u64::from(trivial_target(rel.cast(), rti)?),
                    ptr::null_mut(),
                    req,
                )?) as usize as u64;
            }
            10 => {
                let subroot = read::relopt_subroot(a);
                let sub_tl = read::query_target_list(read::planner_parse(subroot)).cast::<c_void>();
                out = [
                    read::relopt_relid(a) & 0xFFFF,
                    (subroot) as usize as u64,
                    (sub_tl) as usize as u64,
                    0,
                ];
            }
            11 => {
                let w2 = nodes::path_children(c_arg as *const _);
                let wc = nodes::window_clause(w2[1]);
                let ptl = nodes::planner(a.cast())[3];
                let pks = catalog::sort_pathkeys(
                    a,
                    list_concat_copy(
                        wc[1] as usize as *mut sift_abi::PgNode,
                        wc[2] as usize as *mut sift_abi::PgNode,
                    )?,
                    ptl as usize as *mut sift_abi::PgNode,
                )?;
                let sub = w2[0];
                let st = tag_of(sub as usize as *mut sift_abi::PgNode);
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
                } else if tag_of(a) == TAG_PROJ_PATH {
                    out[0] = nodes::path_children(a.cast())[0];
                } else if tag_of(a) == TAG_SUBQ_PATH {
                    out[0] = nodes::path_children(a.cast())[0];
                    out[1] = crate::plan::host::client::fd_get(a, fields::FD_PATH_PARENT);
                }
            }
            14 => {
                let extra = if c_arg == 1 {
                    read::planner_group_keys(a).cast::<sift_abi::PgNode>()
                } else {
                    let pr: *mut sift_abi::PgNode = read::planner_parent(a).cast();
                    if !pr.is_null()
                        && (nodes::planner_params(pr.cast())[0] != 0
                            || nodes::planner_keys(pr.cast())[3] != 0)
                        && read::query_limit_count(read::planner_parse(pr)).is_null()
                    {
                        let gc = read::planner_groups(a).cast::<c_void>();
                        let tl = read::query_target_list(read::planner_parse(a)).cast::<c_void>();
                        catalog::sort_pathkeys(a, gc.cast(), tl.cast())?
                    } else {
                        ptr::null_mut::<sift_abi::PgNode>().cast()
                    }
                };
                out[0] = wanted_orders(a, extra)? as usize as u64;
            }
            15 => {
                out[0] = crate::plan::host::client::fd_get(a, fields::FD_RELOPTINFO_PATHLIST);
                out[1] = (snapshot::planner_settings().flags >> 1) & 1;
            }
            16 => {
                let _ = catalog::add_path(a, c_arg as usize as *mut sift_abi::PgNode)?;
            }
            _ => {}
        }
        Ok(out)
    }
}
pub fn order_paths_impl(
    root: *mut sift_abi::PgNode,
    out_rel: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let pr = read::planner_parent(root);
    let extra = if !pr.is_null()
        && (nodes::planner_params(pr.cast())[0] != 0 || nodes::planner_keys(pr.cast())[3] != 0)
        && read::query_limit_count(read::planner_parse(pr)).is_null()
    {
        let gc = read::planner_groups(root).cast::<c_void>();
        let tl = read::query_target_list(read::planner_parse(root)).cast::<c_void>();
        catalog::sort_pathkeys(root, gc.cast(), tl.cast())?
    } else {
        ptr::null_mut::<sift_abi::PgNode>().cast()
    };
    let wanted = wanted_orders(root, extra)?;
    if wanted.is_null() {
        return Ok(());
    }
    let force = snapshot::planner_settings().flags & 2 != 0;
    let max_items = snapshot::expression_limits().topk_items as i32;
    let methods = snapshot::plan_methods();
    if list_len(wanted) == 1 && list_len(list_nth(wanted, 0)?.cast()) == 1 && max_items >= 1 {
        let pks = list_nth(wanted, 0)?.cast::<c_void>();
        let pk = list_nth(pks.cast(), 0)?.cast::<c_void>();
        let pathlist = list_to_vec(read::relopt_pathlist(out_rel))?;
        let (mut has_custom, mut cheapest) = (false, 0.0f64);
        for &path in &pathlist {
            if tag_of(path as usize as *mut sift_abi::PgNode) == TAG_CUSTOM_PATH {
                let tc = f64::from_bits(read::path_total(path as usize as *mut sift_abi::PgNode));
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
        let members = list_to_vec(pk_info[2] as usize as *mut PgList)?;
        for &path in &pathlist {
            if tag_of(path as usize as *mut sift_abi::PgNode) != TAG_CUSTOM_PATH {
                continue;
            }
            let p0 = nodes::path(path as *const _);
            let p1 = nodes::path_cost(path as *const _);
            let p2 = nodes::path_children(path as *const _);
            if (force && f64::from_bits(p1[2]) > cheapest * 1.01)
                || f64::from_bits(p1[0]) < 2.0
                || (p2[1] as usize as *mut sift_abi::PgNode != methods.group.cast()
                    && p2[1] as usize as *mut sift_abi::PgNode != methods.push.cast())
                || ((p0[0] >> 16) & 1) != 0
            {
                continue;
            }
            let s = unpack_orderable_spec(p2[2])?;
            if s.is_null() {
                continue;
            }
            let sp = unsafe { &mut *s };
            let scan_tl = list_to_vec(list_nth(p2[2] as usize as *mut sift_abi::PgNode, 1)?)?;
            let (mut pos, mut sortop) = (-1i32, 0u32);
            for &em in &members {
                let e = nodes::member(em as usize as *mut sift_abi::PgNode);
                if e[2] != 0 || tag_of(e[0] as usize as *mut sift_abi::PgNode) != TAG_VAR {
                    continue;
                }
                for (k, &te) in scan_tl.iter().enumerate() {
                    if k as i32 >= sp.nkeys {
                        break;
                    }
                    let tex =
                        (read::tle_expr(te as usize as *mut sift_abi::PgNode)).cast::<c_void>();
                    if tag_of(tex.cast()) == TAG_VAR
                        && pg_equal(tex.cast(), e[0] as usize as *mut sift_abi::PgNode)?
                    {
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
                free_spec_pub(s)?;
                handled = false;
                break;
            }
            let paid = sp.nord > 0;
            sp.nord = 1;
            sp.ord_expr = ptr::null_mut();
            sp.ord[0] = CSiftAggTopKItem {
                pos,
                sortop,
                collid: pk_info[1] as u32,
                nulls_first: (pk_info[0] >> 32) != 0,
            };
            added.push(make_ordered_copy(
                root,
                path as usize as *mut sift_abi::PgNode,
                pks.cast(),
                s,
                paid,
            )?);
            free_spec_pub(s)?;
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
pub unsafe extern "C" fn sift_agg_order_push_paths(
    root: *mut sift_abi::HostPlannerInfo,
    out_rel: *mut c_void,
    cp: *const c_void,
) {
    unsafe {
        run_pg((), || {
            let _ = run_order_entry(
                26,
                &[
                    (root) as usize as u64,
                    (out_rel) as usize as u64,
                    (cp.cast_mut()) as usize as u64,
                ],
            )?;
            Ok(())
        });
    }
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
                || (nodes::rte(rteu.cast())[0] & 0xFF) != 2
                || read::relopt_subroot(relu).is_null()
                || nodes::planner_params(ru.cast())[0] == 0
                || ((nodes::relation(relu.cast())[0] >> 16) & 0xFF) as u32 != RELOPT_BASEREL
            {
                return Ok(());
            }
            let subroot = read::relopt_subroot(relu);
            let final_rel =
                catalog::upper_rel(subroot.cast(), snapshot::planner_constants().final_stage)?;
            let ctp = read::relopt_cheapest_total_path(final_rel);
            if ctp.is_null() {
                return Ok(());
            }
            let qpks = nodes::planner_params(ru.cast())[0];
            let out = run_order_entry(
                27,
                &[
                    (ru) as usize as u64,
                    (relu) as usize as u64,
                    qpks,
                    (subroot) as usize as u64,
                    (ctp) as usize as u64,
                ],
            )?;
            if out[0] != 0 {
                let lat = nodes::lateral_relations(relu.cast())[0];
                let sp = catalog::subquery_path(
                    ru.cast(),
                    relu.cast(),
                    out[0] as usize as *mut sift_abi::PgNode,
                    u64::from(trivial_target(relu.cast(), rti)?),
                    qpks as usize as *mut sift_abi::PgNode,
                    lat,
                )?;
                let _ = catalog::add_path(relu.cast(), sp)?;
            }
            Ok(())
        })
    }
}
