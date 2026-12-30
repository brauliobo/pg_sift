#![cfg(feature = "host-pg")]
use crate::hooks::{
    sift_agg_part_prune_at_start, sift_agg_part_prune_plan, sift_store_caps_intersect,
    sift_store_ops_for_oid,
};
use crate::ile::host_spec::sift_agg_spec_renames;
use crate::plan::abi::rewrite::{
    CAggPlan, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, REWRITE_TAG_VAR as TAG_VAR,
    agg_kind_distinct,
};
use crate::plan::bridge::pg::{
    copy_object, expr_kids, expr_replace_kids, list_len, list_make2, list_nth, palloc, run_pg,
    tag_of,
};
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::fuse::api::{sift_agg_fuse_plan_ok, sift_agg_fuse_plan_paths};
use crate::plan::host::client::read;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::host::snapshot;
use crate::plan::host::{invoke, rewrite as nodes};
use crate::plan::ir::emit_cost::sift_agg_partition_rows_cost;
use crate::plan::rewrites::partition_sig::build_source_sig_rs;
use crate::plan::rewrites::plan::{add_group_path_impl, compile_on_impl, index_usable_impl};
use crate::plan::tail::topn_cost::rows_add_impl;
use crate::plan::tail::topn_rows::rows_compile_impl;
use core::ffi::c_int;
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_planner::plan_rewrites::dispatch_entry;
struct PartRunState {
    root: *mut sift_abi::HostPlannerInfo,
    parent: *mut sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
    compile_fn: *mut sift_abi::PgNode,
    add_fn: *mut sift_abi::PgNode,
    stmt: *mut sift_abi::PgNode,
    use_part_stmt: bool,
    use_join_cbs: bool,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgNode,
    topk: u32,
    scratch: Box<CAggPlan>,
    first: *mut CAggPlan,
    last_sig: Vec<u8>,
    sig_cx: *mut sift_abi::PgNode,
    mcxt_stack: Vec<(*mut sift_abi::PgNode, sift_pg_base::pg::PgMcxtGuard)>,
}
impl Drop for PartRunState {
    fn drop(&mut self) {
        while self.mcxt_stack.pop().is_some() {}
    }
}
fn var_to_top(
    n: *mut sift_abi::PgNode,
    root: *mut sift_abi::PgNode,
    leaf: *mut sift_abi::PgNode,
    top: u32,
    ok: &mut bool,
) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    let leaf_relid = (read::relopt_relid(leaf) & 0xFFFF) as u32;
    if tag_of(n) == TAG_VAR {
        let v0 = nodes::var(n);
        if (v0[0] as u32) == leaf_relid && (v0[2] as u32) == 0 {
            let v = copy_object(n)?;
            let att = top_attno_of_impl(root, leaf, top, v0[1] as i64 as i16)?;
            set::var_source(v, u64::from(top), i64::from(att) as u64);
            set::var_syntax(v, u64::from(top), i64::from(att) as u64);
            *ok &= att != 0;
            return Ok(v);
        }
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(var_to_top(
            k as usize as *mut sift_abi::PgNode,
            root,
            leaf,
            top,
            ok,
        )?);
    }
    expr_replace_kids(n, &nkids)
}
fn run_part_compile(pc: &mut PartRunState, p: *mut CAggPlan) -> Result<bool, SiftError> {
    if pc.use_part_stmt {
        if pc.topk > 0 {
            rows_compile_impl(p, pc.topk)
        } else {
            compile_on_impl(p, pc.extra, pc.group_exprs)
        }
    } else if pc.use_join_cbs {
        Ok(crate::plan::join::plan::lookup::cb_join_compile(pc.stmt, p.cast())? != 0)
    } else {
        Ok(invoke::bool_ptr_ptr(pc.compile_fn, p.cast(), pc.stmt)? != 0)
    }
}
fn run_part_add(pc: &mut PartRunState, p: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    if pc.use_join_cbs {
        crate::plan::join::plan::lookup::cb_join_add(pc.stmt, p)
    } else {
        let _ = invoke::void_ptr_ptr(pc.add_fn, p, pc.stmt)?;
        Ok(())
    }
}
fn pt_ext_dispatch(
    pc: Option<&mut PartRunState>,
    op: u32,
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            700 => {
                let relid = read::relopt_relid(b) & 0xFFFF;
                let app = nodes::append_rel(a, relid);
                let a0 = nodes::append_relation(app);
                out[0] = a0[2];
                out[1] = a0[0];
                out[2] = (catalog::base_rel(a, a0[0])?) as usize as u64;
            }
            701 => {
                if c == 1 {
                    let ix = in_u64[1] as usize as *mut sift_abi::HostIndexOptInfo;
                    let ap =
                        crate::plan::host::pg::make_or_copy(25, ix.cast::<sift_abi::PgNode>())?;
                    let i0 = nodes::index(ix.cast_const());
                    let mut ok = true;
                    let indpred = var_to_top(
                        i0[3] as usize as *mut sift_abi::PgNode,
                        a,
                        b,
                        in_u64[0] as u32,
                        &mut ok,
                    )?;
                    let indexprs = if ok && i0[2] != 0 {
                        var_to_top(
                            i0[2] as usize as *mut sift_abi::PgNode,
                            a,
                            b,
                            in_u64[0] as u32,
                            &mut ok,
                        )?
                    } else {
                        i0[2]
                    };
                    set::index_expressions(ap, indpred, indexprs);
                    out = [u64::from(ok), (ap) as usize as u64, i0[1] & 0xFFFF, 0];
                } else if c == 2 {
                    let ik = nodes::index_columns(a.cast())[0] as usize as *mut sift_abi::PgNode;
                    out[0] = (*ik.cast::<c_int>().add((b as usize as u64) as usize)) as u32 as u64;
                } else if c == 3 {
                    let dst = palloc(in_i32.len() * 4)?;
                    sift_pg_base::guard::write_slice(dst.cast::<i32>(), in_i32.as_ref());
                    set::index_keys(a, dst);
                }
            }
            702 => {
                if c == 0 {
                    let r0 = nodes::relation(a.cast())[0];
                    out[0] = r0 & 0xFFFF;
                    out[1] = (r0 >> 32) & 0xFFFF;
                } else {
                    let dst = palloc(in_i32.len().max(1) * 2)?;
                    for (i, &v) in in_i32.iter().enumerate() {
                        core::ptr::write_unaligned(dst.cast::<i16>().add(i), v as i16);
                    }
                    out[0] = (dst) as usize as u64;
                }
            }
            703 => {
                if c == 0 {
                    let r4 = nodes::partitions(b.cast());
                    out[0] = u64::from(r4[0] != 0);
                    out[1] = r4[1];
                } else {
                    let lf = nodes::partition_rel(b, (c - 1) as u64);
                    if !lf.is_null() {
                        let lr0 = nodes::relation(lf.cast())[0];
                        if ((lr0 >> 48) & 1) == 0 {
                            let lrelid = lr0 & 0xFFFF;
                            let prel = read::relopt_relid(b) & 0xFFFF;
                            let rte = catalog::planner_rte(lrelid, a)?;
                            let app = nodes::append_rel(a, lrelid);
                            let app_par = nodes::append_relation(app)[0];
                            let r0 = nodes::rte(rte)[0];
                            let rk = ((r0 >> 8) & 0xFF) as u8;
                            let inh = ((r0 >> 16) & 1) != 0;
                            let rls =
                                crate::ile::safety::root_rte_has_rls_impl(a.cast(), rte.cast())?;
                            out[0] = if rls || app_par != prel {
                                3
                            } else if rk == RELKIND_PARTITIONED_TABLE && inh {
                                1
                            } else if rk == RELKIND_RELATION && !inh {
                                2
                            } else {
                                3
                            };
                            out[1] = (lf) as usize as u64;
                        }
                    }
                }
            }
            704 => match c {
                0 => {
                    let (srcs, n) = crate::ile::keys_src::rel_sources(a.cast(), b.cast())?;
                    out[1] = (srcs) as usize as u64;
                    out[0] = n as u64;
                }
                1 => {
                    let sp = nodes::source_at(a, (b) as usize as u64);
                    let sf = nodes::relation_source(sp);
                    let usable =
                        sf[1] == 0 && index_usable_impl(sf[2] as usize as *mut sift_abi::PgNode)?;
                    out = [(sp) as usize as u64, sf[1], sf[2], u64::from(usable)];
                }
                2 => set::partition_attribute(a, b),
                _ => set::source_index(a, b),
            },
            705 => match c {
                0 => out[0] = (snapshot::planner_settings().current_context) as usize as u64,
                1 => {
                    let cur = sift_pg_base::pg::mcxt_current().cast::<sift_abi::PgNode>();
                    out[0] = cur as usize as u64;
                    if let Some(pc) = pc {
                        if pc.mcxt_stack.last().is_some_and(|(prev, _)| *prev == a) {
                            pc.mcxt_stack.pop();
                        } else {
                            let g = sift_pg_base::pg::PgMcxtGuard::switch(a.cast());
                            pc.mcxt_stack.push((cur, g));
                        }
                    }
                }
                2 => {
                    let _ = crate::plan::host::pg::reset_context(a)?;
                }
                3 => {
                    let _ = crate::plan::host::pg::delete_context(a)?;
                }
                _ => {
                    let nm = if b.is_null() {
                        b"sift agg partition sources\0".as_slice()
                    } else if (b) as usize as u64 == 1 {
                        b"sift agg partition plan\0".as_slice()
                    } else {
                        b"sift agg partition leaf\0".as_slice()
                    };
                    let cx = crate::plan::host::pg::create_context(
                        a,
                        nm.as_ptr().cast_mut().cast::<sift_abi::PgNode>(),
                    )?;
                    if (b) as usize as u64 == 1
                        && let Some(pc) = pc
                    {
                        pc.sig_cx = cx;
                    }
                    out[0] = (cx) as usize as u64;
                }
            },
            706 => {
                let Some(pc) = pc else {
                    return Ok(out);
                };
                if c == 2 {
                    let n = pc.last_sig.len();
                    if n > 0 && n <= io_u8.len() {
                        io_u8[..n].copy_from_slice(&pc.last_sig);
                    }
                } else if c == 3 {
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pc.sig_cx.cast());
                    out[0] = copy_object(a)?;
                    out[1] = copy_object(b)?;
                } else {
                    let sf = nodes::relation_source(a);
                    let p: *mut CAggPlan = if !b.is_null() {
                        b.cast()
                    } else {
                        &raw mut *pc.scratch
                    };
                    let rel = invoke::source_open(sf[0], sf[1])? as usize as *mut sift_abi::PgNode;
                    let mut blank = CAggPlan::zero();
                    blank.root = pc.root;
                    blank.rel = pc.parent.cast();
                    blank.out = pc.out.cast();
                    blank.pg_derive = c != 0;
                    blank.batch_ok = true;
                    *p = blank;
                    pc.last_sig.clear();
                    let bound = crate::ile::keys_src::plan_bind_impl(p.cast(), a.cast(), rel)?;
                    if bound {
                        pc.last_sig = build_source_sig_rs(&*p, rel)?;
                    }
                    let _ = invoke::source_close(rel, sf[1])?;
                    let ix = (*p).index;
                    out[0] = u64::from(bound);
                    out[1] = pc.last_sig.len() as u64;
                    if !ix.is_null() {
                        let i0 = nodes::index(ix.cast());
                        out[2] = i0[2];
                        out[3] = i0[3];
                    }
                    let n = pc.last_sig.len();
                    if bound && n > 0 && n <= io_u8.len() {
                        io_u8[..n].copy_from_slice(&pc.last_sig);
                    }
                }
            }
            707 => {
                let Some(pc) = pc else {
                    return Ok(out);
                };
                let sf = nodes::relation_source(a);
                let p: *mut CAggPlan = if c != 0 {
                    b.cast()
                } else {
                    &raw mut *pc.scratch
                };
                let comp_ok = run_part_compile(pc, p)?;
                let ok = comp_ok
                    && (sf[3] == 0
                        || sift_agg_spec_renames(
                            (&raw const (*p).spec).cast_mut().cast_const().cast(),
                        )
                        .map(u64::from)?
                            != 0);
                let ap = &mut *p;
                ap.spec.date_range_raises = false;
                ap.spec.fuse_paths_flags = 0;
                ap.spec.may_raise = ok
                    && invoke::bool_ptr_ptr_ptr(
                        sift_agg_fuse_plan_ok as *mut sift_abi::PgNode,
                        ap.root.cast(),
                        (&raw const ap.spec).cast_mut().cast(),
                        (&raw mut ap.spec.date_range_raises).cast(),
                    )? == 0;
                if ok && !ap.spec.may_raise {
                    let _ = invoke::void_ptr(
                        sift_agg_fuse_plan_paths as *mut sift_abi::PgNode,
                        (&raw mut ap.spec).cast(),
                    )?;
                }
                out[0] = u64::from(ok);
                if ok {
                    let mut sp = ap.spec;
                    sp.relid = 0;
                    sp.is_table = false;
                    let pk = crate::ile::host_spec::spec_pack_impl(&raw const sp)?;
                    out[1] = (list_make2((pk) as usize as u64, (ap.scan_tlist) as usize as u64)?)
                        as usize as u64;
                }
            }
            708 => {
                let sa = nodes::relation_source(a);
                let sb = nodes::relation_source(b);
                let same = if sa[1] != sb[1] {
                    false
                } else if sa[1] != 0 {
                    true
                } else {
                    let ia0 = nodes::index(sa[2] as *const _);
                    let ib0 = nodes::index(sb[2] as *const _);
                    let nc_a = (ia0[1] & 0xFFFF) as usize;
                    let nk_a = ((ia0[1] >> 16) & 0xFFFF) as usize;
                    let nc_b = (ib0[1] & 0xFFFF) as usize;
                    let nk_b = ((ib0[1] >> 16) & 0xFFFF) as usize;
                    if nc_a != nc_b || nk_a != nk_b {
                        false
                    } else {
                        let ia1 = nodes::index_columns(sa[2] as *const _);
                        let ib1 = nodes::index_columns(sb[2] as *const _);
                        sift_pg_base::guard::opt_slice(u2p::<i32>(ia1[0]), nc_a)
                            == sift_pg_base::guard::opt_slice(u2p::<i32>(ib1[0]), nc_b)
                            && sift_pg_base::guard::opt_slice(u2p::<u32>(ia1[1]), nk_a)
                                == sift_pg_base::guard::opt_slice(u2p::<u32>(ib1[1]), nk_b)
                    }
                };
                out[0] = u64::from(same);
            }
            709 => {
                let Some(pc) = pc else {
                    return Ok(out);
                };
                let f = &mut *a.cast::<CAggPlan>();
                if c < 0 {
                    if !f.index.is_null() {
                        let ix = f.index.cast::<sift_abi::HostIndexOptInfo>();
                        let cp = (crate::plan::host::pg::make_or_copy(
                            25,
                            ix.cast::<sift_abi::PgNode>(),
                        )?)
                        .cast::<sift_abi::HostRel>();
                        let i0 = nodes::index(ix.cast_const());
                        let i1 = nodes::index_columns(ix.cast_const());
                        let ncolumns = (i0[1] & 0xFFFF) as usize;
                        set::index_expressions(
                            cp.cast(),
                            copy_object(i0[3] as usize as *mut sift_abi::PgNode)?,
                            copy_object(i0[2] as usize as *mut sift_abi::PgNode)?,
                        );
                        let ik = palloc(ncolumns * 4)?;
                        sift_pg_base::guard::copy_opt(
                            u2p::<i32>(i1[0]),
                            ik.cast::<i32>(),
                            ncolumns,
                        );
                        set::index_keys(cp.cast(), ik);
                        f.index = cp.cast();
                    }
                    if !f.tab_att.is_null() {
                        let max_a =
                            ((nodes::relation(pc.parent.cast())[0] >> 32) & 0xFFFF) as i16 as usize;
                        let by = max_a.max(1) * 2;
                        let cp = palloc(by)?;
                        sift_pg_base::guard::copy_opt(f.tab_att.cast::<u8>(), cp.cast::<u8>(), by);
                        f.tab_att = cp.cast();
                    }
                    let _ = crate::plan::host::pg::delete_context(b)?;
                    let _ = invoke::void_ptr_ptr_ptr_ptr(
                        sift_agg_part_prune_plan as *mut sift_abi::PgNode,
                        pc.root.cast(),
                        pc.parent,
                        in_u64[0] as usize as *mut sift_abi::PgNode,
                        (&raw mut f.spec).cast(),
                    )?;
                } else {
                    let n = in_u64.len();
                    let rels = palloc(n * 4)?;
                    let is_t = palloc(n)?;
                    let cur_cx = snapshot::planner_settings().current_context;
                    for (k, &sp) in in_u64.iter().enumerate() {
                        let sf = nodes::relation_source(sp as usize as *mut sift_abi::PgNode);
                        core::ptr::write_unaligned(rels.cast::<u32>().add(k), sf[0] as u32);
                        *is_t.cast::<bool>().add(k) = sf[1] != 0;
                        let ops_k = invoke::ptr_u32_bool(
                            sift_store_ops_for_oid as *mut sift_abi::PgNode,
                            sf[0],
                            sf[1],
                        )?;
                        f.ops = invoke::ptr_ptr_ptr_ptr(
                            sift_store_caps_intersect as *mut sift_abi::PgNode,
                            f.ops.cast_mut().cast(),
                            ops_k,
                            cur_cx.cast(),
                        )?
                        .cast_const()
                        .cast();
                    }
                    let sb = nodes::relation_source(b);
                    f.spec.relid = sb[0] as u32;
                    f.spec.is_table = false;
                    f.spec.nparts = n as i32;
                    f.spec.part_index = rels.cast();
                    f.spec.part_is_table = is_t.cast();
                    f.spec.part_ncols = c;
                    let pa = palloc(in_i32.len().max(1) * 2)?;
                    for (i, &v) in in_i32.iter().enumerate() {
                        core::ptr::write_unaligned(pa.cast::<i16>().add(i), v as i16);
                    }
                    f.spec.part_attno = pa.cast();
                }
            }
            710 => {
                let r0 = nodes::relation(b.cast())[0];
                let is_simple = ((r0 >> 49) & 1) != 0;
                let relid = r0 & 0xFFFF;
                let ps = read::relopt_scheme(b);
                let lat = nodes::lateral_relations(b)[0];
                let rte = catalog::planner_rte(relid, a)?;
                let rt0 = nodes::rte(rte)[0];
                let ok = is_simple
                    && !ps.is_null()
                    && ((rt0 >> 16) & 1) != 0
                    && ((rt0 >> 8) & 0xFF) as u8 == RELKIND_PARTITIONED_TABLE
                    && ((rt0 >> 20) & 1) == 0
                    && lat.is_null()
                    && !crate::ile::safety::query_has_rls_root_impl(a.cast())?
                    && crate::ile::safety::rel_security_ok_impl(a.cast(), b.cast())?
                    && !crate::plan::pb::gsets::reads_other_score_rs(a.cast(), relid as u32)?;
                out[0] = u64::from(ok);
            }
            711 => {
                let Some(pc) = pc else {
                    return Ok(out);
                };
                if c == 1 {
                    out[0] = (pc.first.cast::<sift_abi::PgNode>()) as usize as u64;
                } else if c == 2 {
                    (*a.cast::<CAggPlan>()).part_leaves = b.cast();
                    run_part_add(pc, a)?;
                } else {
                    let (srcs_typed, nsrc) =
                        crate::ile::keys_src::rel_sources(pc.root, pc.parent.cast())?;
                    let srcs = srcs_typed.cast::<sift_abi::PgNode>();
                    for i in 0..nsrc {
                        let sp = nodes::source_at(srcs, i as u64);
                        let sf = nodes::relation_source(sp);
                        let mut p = CAggPlan::zero();
                        p.root = pc.root;
                        p.rel = pc.parent.cast();
                        p.out = pc.out.cast();
                        p.batch_ok = true;
                        let rel =
                            invoke::source_open(sf[0], sf[1])? as usize as *mut sift_abi::PgNode;
                        if crate::ile::keys_src::plan_bind_impl(
                            (&raw mut p).cast(),
                            sp.cast(),
                            rel,
                        )? && run_part_compile(pc, &raw mut p)?
                        {
                            run_part_add(pc, (&raw mut p).cast())?;
                        }
                        let _ = invoke::source_close(rel, sf[1])?;
                    }
                }
            }
            712 => match c {
                0 => {
                    let par_id = read::relopt_relid(b) & 0xFFFF;
                    let mut one_lvl = true;
                    for app in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(
                        (nodes::planner_limits(a.cast())[2] as usize as *const PgList).cast(),
                    ) {
                        let a0 = nodes::append_relation(app);
                        if a0[0] == par_id {
                            let crte = catalog::planner_rte(a0[1], a)?;
                            if ((nodes::rte(crte)[0] >> 8) & 0xFF) as u8
                                == RELKIND_PARTITIONED_TABLE
                            {
                                one_lvl = false;
                            }
                        }
                    }
                    let p0 = nodes::planner(a.cast());
                    out = [
                        u64::from(one_lvl),
                        (nodes::lateral_relations(b)[2]) as usize as u64,
                        p0[2],
                        p0[3],
                    ];
                }
                1 => {
                    let sp = &*a.cast::<sift_pg_agg_abi::agg::CSiftAggSpec>();
                    let mut dist = false;
                    for i in 0..sp.naggs as usize {
                        dist |= agg_kind_distinct((*sp.agg.add(i)).kind);
                    }
                    out[0] = u64::from(dist && sp.nsets == 0 && sp.topk == 0 && sp.ext.is_null());
                }
                2 => {
                    let p5 = nodes::partition_key(a, (b) as usize as u64);
                    let ok = list_len(p5[0] as usize as *mut sift_abi::PgNode) == 1
                        && tag_of(list_nth(p5[0] as usize as *mut sift_abi::PgNode, 0)?.cast())
                            == TAG_VAR;
                    out = [
                        u64::from(ok),
                        if ok {
                            list_nth(p5[0] as usize as *mut sift_abi::PgNode, 0)? as usize as u64
                        } else {
                            0
                        },
                        p5[1],
                        p5[2],
                    ];
                }
                _ => {
                    out[0] = throwing::sort_expression((a) as usize as u64, b)? as usize as u64;
                    out[1] = nodes::sort_group((a) as usize as u64)[1];
                }
            },
            _ => {}
        }
        Ok(out)
    }
}
fn run_part_rw(entry: u32, pc: Option<&mut PartRunState>, args: &[u64]) -> Result<u64, SiftError> {
    let cell = core::cell::RefCell::new(pc);
    let _ext = PlanRestHost::bind(|op, a, b, c, u, i, b8| {
        let mut guard = cell.borrow_mut();
        pt_ext_dispatch(
            guard.as_deref_mut(),
            op,
            a as usize as *mut sift_abi::PgNode,
            b as usize as *mut sift_abi::PgNode,
            c,
            u,
            i,
            b8,
        )
    });
    let host = PlanRestHost::new(&_ext);
    let mut out = [0u64; 1];
    dispatch_entry(entry, &host, args, &mut out)?;
    Ok(out[0])
}
fn run_part_plan(
    root: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgNode,
    topk: u32,
    first: *mut CAggPlan,
) -> Result<u64, SiftError> {
    let leaves = run_part_rw(
        20,
        None,
        &[(root) as usize as u64, (input_rel) as usize as u64],
    )?;
    let mut pc = PartRunState {
        root: root.cast(),
        parent: input_rel,
        out: output_rel,
        compile_fn: ptr::null_mut(),
        add_fn: ptr::null_mut(),
        stmt: ptr::null_mut(),
        use_part_stmt: true,
        use_join_cbs: false,
        extra,
        group_exprs,
        topk,
        scratch: Box::new(CAggPlan::zero()),
        first,
        last_sig: Vec::new(),
        sig_cx: ptr::null_mut(),
        mcxt_stack: Vec::new(),
    };
    if run_part_rw(
        21,
        Some(&mut pc),
        &[
            (root) as usize as u64,
            (input_rel) as usize as u64,
            leaves,
            (first.cast::<sift_abi::PgNode>()) as usize as u64,
        ],
    )? == 0
    {
        return Ok(0);
    }
    unsafe { (*first).part_leaves = u2p(leaves) };
    Ok(leaves)
}
pub fn partition_paths_impl(
    root: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut first = CAggPlan::zero();
    if run_part_plan(
        root,
        input_rel,
        output_rel,
        extra,
        group_exprs,
        0,
        &raw mut first,
    )? == 0
    {
        return Ok(());
    }
    first.spec.part_finish = run_part_rw(
        24,
        None,
        &[
            (root) as usize as u64,
            (input_rel) as usize as u64,
            ((&raw const first.spec)
                .cast_mut()
                .cast::<sift_abi::PgNode>()) as usize as u64,
        ],
    )? != 0;
    let having = if !extra.is_null() {
        nodes::group_having(extra)[0]
    } else {
        ptr::null_mut()
    };
    add_group_path_impl(&raw mut first, output_rel, group_exprs, having)
}
pub fn add_rows_partition_paths_impl(
    root: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    k: u32,
) -> Result<(), SiftError> {
    let mut first = CAggPlan::zero();
    if run_part_plan(
        root,
        input_rel,
        output_rel,
        ptr::null_mut(),
        ptr::null_mut(),
        k,
        &raw mut first,
    )? == 0
    {
        return Ok(());
    }
    let mut scan = 0.0f64;
    let fed = f64::from_bits(invoke::f64_ptr_ptr(
        sift_agg_partition_rows_cost as *mut sift_abi::PgNode,
        (&raw const first).cast_mut().cast(),
        (&raw mut scan).cast(),
    )?);
    let prune_start = invoke::bool_ptr(
        sift_agg_part_prune_at_start as *mut sift_abi::PgNode,
        (&raw const first.spec).cast_mut().cast(),
    )? != 0;
    let rows = f64::from_bits(nodes::relation_cost(input_rel)[0]);
    let div = if prune_start {
        first.spec.nparts as f64
    } else {
        1.0
    };
    rows_add_impl(
        &raw mut first,
        k,
        rows / div,
        fed,
        scan,
        ptr::null_mut(),
        0.0,
        0.0,
    )
}
pub unsafe extern "C" fn sift_agg_top_attno_of(
    root: *mut sift_abi::HostPlannerInfo,
    leaf: *const sift_abi::PgNode,
    top: u32,
    attno: i16,
) -> i16 {
    unsafe {
        run_pg(0, || {
            top_attno_of_impl(root.cast(), leaf.cast_mut(), top, attno)
        })
    }
}
pub unsafe extern "C" fn sift_agg_leaf_attno_of(
    root: *mut sift_abi::HostPlannerInfo,
    leaf: *const sift_abi::PgNode,
    top: u32,
    attno: i16,
) -> i16 {
    unsafe {
        run_pg(0, || {
            Ok(run_part_rw(
                17,
                None,
                &[
                    (root) as usize as u64,
                    (leaf.cast_mut()) as usize as u64,
                    u64::from(top),
                    u64::from(attno as u16),
                ],
            )? as i16)
        })
    }
}
pub unsafe extern "C" fn sift_agg_index_as_parent(
    root: *mut sift_abi::HostPlannerInfo,
    leaf: *const sift_abi::PgNode,
    top: u32,
    ix: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    unsafe {
        run_pg(0u64, || {
            run_part_rw(
                18,
                None,
                &[
                    (root) as usize as u64,
                    (leaf.cast_mut()) as usize as u64,
                    u64::from(top),
                    (ix.cast_mut()) as usize as u64,
                ],
            )
        }) as usize as *mut sift_abi::PgNode
    }
}
pub unsafe extern "C" fn sift_agg_table_attnos(
    root: *mut sift_abi::HostPlannerInfo,
    leaf: *const sift_abi::PgNode,
    top: *const sift_abi::PgNode,
) -> *const i16 {
    (unsafe {
        run_pg(0u64, || {
            run_part_rw(
                19,
                None,
                &[
                    (root) as usize as u64,
                    (leaf.cast_mut()) as usize as u64,
                    (top.cast_mut()) as usize as u64,
                ],
            )
        }) as usize as *mut sift_abi::PgNode
    })
    .cast()
}
pub unsafe extern "C" fn sift_agg_join_fact_ok(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        run_pg(false, || {
            Ok(
                crate::plan::pb::core::plan_fact_ok_rs(root.cast(), fact.cast())?
                    || partitioned_rel_ok_impl(root.cast(), fact)?,
            )
        })
    }
}
pub unsafe extern "C" fn sift_agg_partition_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut PgList,
) {
    unsafe {
        run_pg((), || {
            partition_paths_impl(
                root.cast(),
                input_rel.cast(),
                output_rel.cast(),
                extra,
                group_exprs.cast(),
            )
        });
    }
}
fn fact_paths_run(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
    compile_fn: *mut sift_abi::PgNode,
    add_fn: *mut sift_abi::PgNode,
    stmt: *mut sift_abi::PgNode,
    use_join_cbs: bool,
) -> Result<(), SiftError> {
    let mut first = CAggPlan::zero();
    let mut pc = PartRunState {
        root,
        parent: fact,
        out,
        compile_fn,
        add_fn,
        stmt,
        use_part_stmt: false,
        use_join_cbs,
        extra: ptr::null_mut(),
        group_exprs: ptr::null_mut(),
        topk: 0,
        scratch: Box::new(CAggPlan::zero()),
        first: &raw mut first,
        last_sig: Vec::new(),
        sig_cx: ptr::null_mut(),
        mcxt_stack: Vec::new(),
    };
    let _ = run_part_rw(
        23,
        Some(&mut pc),
        &[
            crate::plan::join::pg::u64_p(root),
            crate::plan::join::pg::u64_p(fact),
            crate::plan::join::pg::u64_p(out),
        ],
    )?;
    Ok(())
}
pub unsafe extern "C" fn sift_agg_fact_paths(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
    compile: *mut sift_abi::PgNode,
    add: *mut sift_abi::PgNode,
    stmt: *const sift_abi::PgNode,
) {
    unsafe {
        run_pg((), || {
            fact_paths_run(root, fact, out, compile, add, stmt.cast_mut(), false)
        });
    }
}
pub fn top_attno_of_impl(
    root: *mut sift_abi::PgNode,
    leaf: *mut sift_abi::PgNode,
    top: u32,
    attno: i16,
) -> Result<i16, SiftError> {
    Ok(run_part_rw(
        16,
        None,
        &[
            (root) as usize as u64,
            (leaf) as usize as u64,
            u64::from(top),
            u64::from(attno as u16),
        ],
    )? as i16)
}
pub fn partitioned_rel_ok_impl(
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(run_part_rw(22, None, &[(root) as usize as u64, (rel) as usize as u64])? != 0)
}
pub(crate) fn fact_paths_join_impl(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
    stmt: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    fact_paths_run(
        root,
        fact,
        out,
        ptr::null_mut(),
        ptr::null_mut(),
        stmt,
        true,
    )
}
pub unsafe fn sift_agg_live_leaves(
    root: *mut sift_abi::HostPlannerInfo,
    parent: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    unsafe {
        run_pg(0u64, || {
            run_part_rw(
                20,
                None,
                &[(root) as usize as u64, (parent.cast_mut()) as usize as u64],
            )
        }) as usize as *mut sift_abi::PgNode
    }
}
pub unsafe fn sift_agg_partitioned_rel_ok(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::PgNode,
) -> bool {
    unsafe { run_pg(false, || partitioned_rel_ok_impl(root.cast(), rel)) }
}
