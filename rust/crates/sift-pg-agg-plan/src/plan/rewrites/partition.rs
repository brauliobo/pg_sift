//! Rust implementation of partitioned aggregate planning (`part`), replacing
//! `src/host_pg/agg_plan_pl_part.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::invoke;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_planner::plan_rewrites::dispatch_entry;

use crate::hooks::{
    sift_agg_part_prune_at_start, sift_agg_part_prune_plan, sift_store_caps_intersect,
    sift_store_ops_for_oid,
};
use crate::ile::host_spec::sift_agg_spec_renames;
use crate::ile::keys_src::{sift_agg_plan_bind, sift_agg_rel_sources_alloc};
use crate::ile::safety::agg_rte_has_rls;
use crate::plan::abi::rewrite::{
    CAggPlan, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, REWRITE_TAG_VAR as TAG_VAR,
    agg_kind_distinct,
};
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::expr_kids;
use crate::plan::bridge::pg::expr_replace_kids;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_make2;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::palloc;
use crate::plan::bridge::pg::run_pg;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::fuse::api::{sift_agg_fuse_plan_ok, sift_agg_fuse_plan_paths};
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::ir::emit_cost::sift_agg_partition_rows_cost;
use crate::plan::pb::exports::card::sift_agg_reads_other_score;
use crate::plan::pb::exports::sift_agg_plan_fact_ok;
use crate::plan::rewrites::plan::add_group_path_impl;
use crate::plan::rewrites::plan::compile_on_impl;
use crate::plan::rewrites::plan::index_usable_impl;
use crate::plan::tail::topn_cost::rows_add_impl;
use crate::plan::tail::topn_rows::rows_compile_impl;

use crate::plan::rewrites::partition_sig::build_source_sig_rs;

struct PartRunState {
    root: u64,
    parent: u64,
    out: u64,
    compile_fn: u64,
    add_fn: u64,
    stmt: u64,
    use_part_stmt: bool,
    extra: u64,
    group_exprs: u64,
    topk: u32,
    scratch: Box<CAggPlan>,
    first: *mut CAggPlan,
    last_sig: Vec<u8>,
    sig_cx: u64,
}

fn var_to_top(n: u64, root: u64, leaf: u64, top: u32, ok: &mut bool) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    let leaf_relid = (node_get(48, leaf, 0)[0] & 0xFFFF) as u32;
    if tag_of(n) == TAG_VAR {
        let v0 = node_get(11, n, 0);
        if (v0[0] as u32) == leaf_relid && (v0[2] as u32) == 0 {
            let v = copy_object(n)?;
            let att = top_attno_of_impl(root, leaf, top, v0[1] as i64 as i16)?;
            node_set(19, v, 1, u64::from(top), i64::from(att) as u64);
            node_set(19, v, 2, u64::from(top), i64::from(att) as u64);
            *ok &= att != 0;
            return Ok(v);
        }
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(var_to_top(k, root, leaf, top, ok)?);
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
    } else {
        Ok(invoke::bool_ptr_ptr(u2p(pc.compile_fn), p2u(p), pc.stmt)? != 0)
    }
}

#[allow(clippy::too_many_arguments)]
fn pt_ext_dispatch(
    pc: Option<&mut PartRunState>,
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut out = [0u64; 4];
        match op {
            700 => {
                let relid = node_get(48, b, 0)[0] & 0xFFFF;
                let app = node_get(47, a, 100000 + relid)[0];
                let a0 = node_get(49, app, 0);
                out[0] = a0[2];
                out[1] = a0[0];
                out[2] = pg_try(116, &[a, a0[0], 0, 0, 0])?[0];
            }
            701 => {
                if c == 1 {
                    let ix = in_u64[1];
                    let ap = crate::plan::host::pg::make_or_copy(25, ix as *mut _)? as u64;
                    let i0 = node_get(50, ix, 0);
                    let mut ok = true;
                    let indpred = var_to_top(i0[3], a, b, in_u64[0] as u32, &mut ok)?;
                    let indexprs = if ok && i0[2] != 0 {
                        var_to_top(i0[2], a, b, in_u64[0] as u32, &mut ok)?
                    } else {
                        i0[2]
                    };
                    node_set(23, ap, 2, indpred, indexprs);
                    out = [u64::from(ok), ap, i0[1] & 0xFFFF, 0];
                } else if c == 2 {
                    let ik = node_get(50, a, 1)[0];
                    out[0] = (*u2p::<c_int>(ik).add(b as usize)) as u32 as u64;
                } else if c == 3 {
                    let dst = palloc(in_i32.len() * 4)?;
                    sift_pg_base::guard::write_slice(u2p::<i32>(dst), in_i32.as_ref());
                    node_set(23, a, 3, dst, 0);
                }
            }
            702 => {
                if c == 0 {
                    let r0 = node_get(48, a, 0)[0];
                    out[0] = r0 & 0xFFFF;
                    out[1] = (r0 >> 32) & 0xFFFF;
                } else {
                    let dst = palloc(in_i32.len().max(1) * 2)?;
                    for (i, &v) in in_i32.iter().enumerate() {
                        *u2p::<i16>(dst).add(i) = v as i16;
                    }
                    out[0] = dst;
                }
            }
            703 => {
                if c == 0 {
                    let r4 = node_get(48, b, 4);
                    out[0] = u64::from(r4[0] != 0);
                    out[1] = r4[1];
                } else {
                    let lf = node_get(48, b, 100 + (c - 1) as u64)[0];
                    if lf != 0 {
                        let lr0 = node_get(48, lf, 0)[0];
                        if ((lr0 >> 48) & 1) == 0 {
                            let lrelid = lr0 & 0xFFFF;
                            let prel = node_get(48, b, 0)[0] & 0xFFFF;
                            let rte = pg_try(116, &[lrelid, a, 0, 0, 8])?[0];
                            let app = node_get(47, a, 100000 + lrelid)[0];
                            let app_par = node_get(49, app, 0)[0];
                            let r0 = node_get(2, rte, 0)[0];
                            let rk = ((r0 >> 8) & 0xFF) as u8;
                            let inh = ((r0 >> 16) & 1) != 0;
                            let rls = invoke::call!(agg_rte_has_rls, bool_ptr_ptr, a, rte)? != 0;
                            out[0] = if rls || app_par != prel {
                                3
                            } else if rk == RELKIND_PARTITIONED_TABLE && inh {
                                1
                            } else if rk == RELKIND_RELATION && !inh {
                                2
                            } else {
                                3
                            };
                            out[1] = lf;
                        }
                    }
                }
            }
            704 => match c {
                0 => {
                    let mut n: c_int = 0;
                    out[1] = invoke::call!(
                        sift_agg_rel_sources_alloc,
                        ptr_ptr_ptr_ptr,
                        a,
                        b,
                        p2u(&raw mut n)
                    )?;
                    out[0] = n as u64;
                }
                1 => {
                    let sp = node_get(56, a, b + 1)[0];
                    let sf = node_get(56, sp, 0);
                    let usable = sf[1] == 0 && index_usable_impl(sf[2])?;
                    out = [sp, sf[1], sf[2], u64::from(usable)];
                }
                2 => node_set(24, a, 0, b, 0),
                _ => node_set(24, a, 1, b, 0),
            },
            705 => match c {
                0 => out[0] = node_get(55, 0, 1)[3],
                1 => out[0] = crate::plan::host::pg::switch(a as *mut _) as u64,
                2 => {
                    let _ = crate::plan::host::pg::reset_context(a as *mut _)?;
                }
                3 => {
                    let _ = crate::plan::host::pg::delete_context(a as *mut _)?;
                }
                _ => {
                    let nm = if b == 0 {
                        b"sift agg partition sources\0".as_slice()
                    } else if b == 1 {
                        b"sift agg partition plan\0".as_slice()
                    } else {
                        b"sift agg partition leaf\0".as_slice()
                    };
                    let cx = crate::plan::host::pg::create_context(
                        a as *mut _,
                        p2u(nm.as_ptr()) as *mut _,
                    )? as u64;
                    if b == 1
                        && let Some(pc) = pc
                    {
                        pc.sig_cx = cx;
                    }
                    out[0] = cx;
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
                    let old = crate::plan::host::pg::switch(pc.sig_cx as *mut _) as u64;
                    out[0] = copy_object(a)?;
                    out[1] = copy_object(b)?;
                    let _ = crate::plan::host::pg::switch(old as *mut _);
                } else {
                    let sf = node_get(56, a, 0);
                    let p: *mut CAggPlan = if b != 0 { u2p(b) } else { &raw mut *pc.scratch };
                    let rel = invoke::source_open(sf[0], sf[1])?;
                    let mut blank = CAggPlan::zeroed();
                    blank.root = u2p(pc.root);
                    blank.rel = u2p(pc.parent);
                    blank.out = u2p(pc.out);
                    blank.pg_derive = c != 0;
                    blank.batch_ok = true;
                    *p = blank;
                    pc.last_sig.clear();
                    let bound =
                        invoke::call!(sift_agg_plan_bind, bool_ptr_ptr_ptr, p2u(p), a, rel)? != 0;
                    if bound {
                        pc.last_sig = build_source_sig_rs(&*p, rel)?;
                    }
                    let _ = invoke::source_close(rel, sf[1])?;
                    let ix = (*p).index;
                    out[0] = u64::from(bound);
                    out[1] = pc.last_sig.len() as u64;
                    if !ix.is_null() {
                        let i0 = node_get(50, p2u(ix), 0);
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
                let sf = node_get(56, a, 0);
                let p: *mut CAggPlan = if c != 0 { u2p(b) } else { &raw mut *pc.scratch };
                let comp_ok = run_part_compile(pc, p)?;
                let ok = comp_ok
                    && (sf[3] == 0
                        || invoke::call!(
                            sift_agg_spec_renames,
                            bool_ptr,
                            p2u({ &raw const (*p).spec })
                        )? != 0);
                let ap = &mut *p;
                ap.spec.date_range_raises = false;
                ap.spec.fuse_paths_flags = 0;
                ap.spec.may_raise = ok
                    && invoke::call!(
                        sift_agg_fuse_plan_ok,
                        bool_ptr_ptr_ptr,
                        p2u(ap.root),
                        p2u(&raw const ap.spec),
                        p2u(&raw mut ap.spec.date_range_raises)
                    )? == 0;
                if ok && !ap.spec.may_raise {
                    let _ =
                        invoke::call!(sift_agg_fuse_plan_paths, void_ptr, p2u(&raw mut ap.spec))?;
                }
                out[0] = u64::from(ok);
                if ok {
                    let mut sp = ap.spec;
                    sp.relid = 0;
                    sp.is_table = false;
                    let pk = crate::ile::host_spec::spec_pack_impl(&raw const sp)? as u64;
                    out[1] = list_make2(pk, p2u(ap.scan_tlist))?;
                }
            }
            708 => {
                let sa = node_get(56, a, 0);
                let sb = node_get(56, b, 0);
                let same = if sa[1] != sb[1] {
                    false
                } else if sa[1] != 0 {
                    true
                } else {
                    let ia0 = node_get(50, sa[2], 0);
                    let ib0 = node_get(50, sb[2], 0);
                    let nc_a = (ia0[1] & 0xFFFF) as usize;
                    let nk_a = ((ia0[1] >> 16) & 0xFFFF) as usize;
                    let nc_b = (ib0[1] & 0xFFFF) as usize;
                    let nk_b = ((ib0[1] >> 16) & 0xFFFF) as usize;
                    if nc_a != nc_b || nk_a != nk_b {
                        false
                    } else {
                        let ia1 = node_get(50, sa[2], 1);
                        let ib1 = node_get(50, sb[2], 1);

                        core::slice::from_raw_parts(u2p::<i32>(ia1[0]), nc_a)
                            == core::slice::from_raw_parts(u2p::<i32>(ib1[0]), nc_b)
                            && core::slice::from_raw_parts(u2p::<u32>(ia1[1]), nk_a)
                                == core::slice::from_raw_parts(u2p::<u32>(ib1[1]), nk_b)
                    }
                };
                out[0] = u64::from(same);
            }
            709 => {
                let Some(pc) = pc else {
                    return Ok(out);
                };
                let f = &mut *u2p::<CAggPlan>(a);
                if c < 0 {
                    if !f.index.is_null() {
                        let ix = p2u(f.index);
                        let cp = crate::plan::host::pg::make_or_copy(25, ix as *mut _)? as u64;
                        let i0 = node_get(50, ix, 0);
                        let i1 = node_get(50, ix, 1);
                        let ncolumns = (i0[1] & 0xFFFF) as usize;
                        node_set(23, cp, 2, copy_object(i0[3])?, copy_object(i0[2])?);
                        let ik = palloc(ncolumns * 4)?;

                        ptr::copy_nonoverlapping(u2p::<i32>(i1[0]), u2p::<i32>(ik), ncolumns);
                        node_set(23, cp, 3, ik, 0);
                        f.index = u2p(cp);
                    }
                    if !f.tab_att.is_null() {
                        let max_a =
                            ((node_get(48, pc.parent, 0)[0] >> 32) & 0xFFFF) as i16 as usize;
                        let by = max_a.max(1) * 2;
                        let cp = palloc(by)?;
                        ptr::copy_nonoverlapping(f.tab_att.cast::<u8>(), u2p::<u8>(cp), by);
                        f.tab_att = u2p(cp);
                    }
                    let _ = crate::plan::host::pg::delete_context(b as *mut _)?;
                    let _ = invoke::call!(
                        sift_agg_part_prune_plan,
                        void_ptr_ptr_ptr_ptr,
                        pc.root,
                        pc.parent,
                        in_u64[0],
                        p2u(&raw mut f.spec)
                    )?;
                } else {
                    let n = in_u64.len();
                    let rels = palloc(n * 4)?;
                    let is_t = palloc(n)?;
                    let cur_cx = node_get(55, 0, 1)[3];
                    for (k, &sp) in in_u64.iter().enumerate() {
                        let sf = node_get(56, sp, 0);

                        *u2p::<u32>(rels).add(k) = sf[0] as u32;
                        *u2p::<bool>(is_t).add(k) = sf[1] != 0;

                        let ops_k =
                            invoke::call!(sift_store_ops_for_oid, ptr_u32_bool, sf[0], sf[1])?;
                        f.ops = u2p(invoke::call!(
                            sift_store_caps_intersect,
                            ptr_ptr_ptr_ptr,
                            p2u(f.ops),
                            ops_k,
                            cur_cx
                        )?);
                    }
                    let sb = node_get(56, b, 0);
                    f.spec.relid = sb[0] as u32;
                    f.spec.is_table = false;
                    f.spec.nparts = n as c_int;
                    f.spec.part_index = u2p(rels);
                    f.spec.part_is_table = u2p(is_t);
                    f.spec.part_ncols = c;
                    let pa = palloc(in_i32.len().max(1) * 2)?;
                    for (i, &v) in in_i32.iter().enumerate() {
                        *u2p::<i16>(pa).add(i) = v as i16;
                    }
                    f.spec.part_attno = u2p(pa);
                }
            }
            710 => {
                let r0 = node_get(48, b, 0)[0];
                let is_simple = ((r0 >> 49) & 1) != 0;
                let relid = r0 & 0xFFFF;
                let ps = node_get(48, b, 4)[2];
                let lat = node_get(48, b, 5)[0];
                let rte = pg_try(116, &[relid, a, 0, 0, 8])?[0];
                let rt0 = node_get(2, rte, 0)[0];
                let ok = is_simple
                    && ps != 0
                    && ((rt0 >> 16) & 1) != 0
                    && ((rt0 >> 8) & 0xFF) as u8 == RELKIND_PARTITIONED_TABLE
                    && ((rt0 >> 20) & 1) == 0
                    && lat == 0
                    && !crate::ile::safety::query_has_rls_root_impl(a as *mut _)?
                    && crate::ile::safety::rel_security_ok_impl(a as *mut _, b as *mut _)?
                    && invoke::call!(sift_agg_reads_other_score, bool_ptr_u32, a, relid)? == 0;
                out[0] = u64::from(ok);
            }
            711 => {
                let Some(pc) = pc else {
                    return Ok(out);
                };
                if c == 1 {
                    out[0] = p2u(pc.first);
                } else if c == 2 {
                    (*u2p::<CAggPlan>(a)).part_leaves = u2p(b);
                    let _ = invoke::void_ptr_ptr(u2p(pc.add_fn), a, pc.stmt)?;
                } else {
                    let mut nsrc: c_int = 0;
                    let srcs = invoke::call!(
                        sift_agg_rel_sources_alloc,
                        ptr_ptr_ptr_ptr,
                        pc.root,
                        pc.parent,
                        p2u(&raw mut nsrc)
                    )?;
                    for i in 0..nsrc {
                        let sp = node_get(56, srcs, (i + 1) as u64)[0];
                        let sf = node_get(56, sp, 0);
                        let mut p = CAggPlan::zeroed();
                        p.root = u2p(pc.root);
                        p.rel = u2p(pc.parent);
                        p.out = u2p(pc.out);
                        p.batch_ok = true;
                        let rel = invoke::source_open(sf[0], sf[1])?;
                        if invoke::call!(
                            sift_agg_plan_bind,
                            bool_ptr_ptr_ptr,
                            p2u(&raw mut p),
                            sp,
                            rel
                        )? != 0
                            && run_part_compile(pc, &raw mut p)?
                        {
                            let _ = invoke::void_ptr_ptr(u2p(pc.add_fn), p2u(&raw mut p), pc.stmt)?;
                        }
                        let _ = invoke::source_close(rel, sf[1])?;
                    }
                }
            }
            712 => match c {
                0 => {
                    let par_id = node_get(48, b, 0)[0] & 0xFFFF;
                    let mut one_lvl = true;
                    for app in list_to_vec(node_get(47, a, 5)[2])? {
                        let a0 = node_get(49, app, 0);
                        if a0[0] == par_id {
                            let crte = pg_try(116, &[a0[1], a, 0, 0, 8])?[0];
                            if ((node_get(2, crte, 0)[0] >> 8) & 0xFF) as u8
                                == RELKIND_PARTITIONED_TABLE
                            {
                                one_lvl = false;
                            }
                        }
                    }
                    let p0 = node_get(47, a, 0);
                    out = [u64::from(one_lvl), node_get(48, b, 5)[2], p0[2], p0[3]];
                }
                1 => {
                    let sp = &*u2p::<sift_pg_agg_abi::agg::CSiftAggSpec>(a);
                    let mut dist = false;
                    for i in 0..sp.naggs as usize {
                        dist |= agg_kind_distinct((*sp.agg.add(i)).kind);
                    }
                    out[0] = u64::from(dist && sp.nsets == 0 && sp.topk == 0 && sp.ext.is_null());
                }
                2 => {
                    let p5 = node_get(48, a, 10000 + b);
                    let ok = list_len(p5[0]) == 1 && tag_of(list_nth(p5[0], 0)?) == TAG_VAR;
                    out = [
                        u64::from(ok),
                        if ok { list_nth(p5[0], 0)? } else { 0 },
                        p5[1],
                        p5[2],
                    ];
                }
                _ => {
                    out[0] = pg_try(57, &[a, b, 0, 0])?[0];
                    out[1] = node_get(29, a, 0)[1];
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
        pt_ext_dispatch(guard.as_deref_mut(), op, a, b, c, u, i, b8)
    });
    let host = PlanRestHost::new(&_ext);
    let mut out = [0u64; 1];
    dispatch_entry(entry, &host, args, &mut out)?;
    Ok(out[0])
}

pub fn top_attno_of_impl(root: u64, leaf: u64, top: u32, attno: i16) -> Result<i16, SiftError> {
    Ok(run_part_rw(
        16,
        None,
        &[root, leaf, u64::from(top), u64::from(attno as u16)],
    )? as i16)
}

pub fn partitioned_rel_ok_impl(root: u64, rel: u64) -> Result<bool, SiftError> {
    Ok(run_part_rw(22, None, &[root, rel])? != 0)
}

fn run_part_plan(
    root: u64,
    input_rel: u64,
    output_rel: u64,
    extra: u64,
    group_exprs: u64,
    topk: u32,
    first: *mut CAggPlan,
) -> Result<u64, SiftError> {
    let leaves = run_part_rw(20, None, &[root, input_rel])?;
    let mut pc = PartRunState {
        root,
        parent: input_rel,
        out: output_rel,
        compile_fn: 0,
        add_fn: 0,
        stmt: 0,
        use_part_stmt: true,
        extra,
        group_exprs,
        topk,
        scratch: Box::new(CAggPlan::zeroed()),
        first,
        last_sig: Vec::new(),
        sig_cx: 0,
    };
    if run_part_rw(21, Some(&mut pc), &[root, input_rel, leaves, p2u(first)])? == 0 {
        return Ok(0);
    }
    // SAFETY: `first` points to caller-owned `CAggPlan`.
    unsafe { (*first).part_leaves = u2p(leaves) };
    Ok(leaves)
}

pub fn partition_paths_impl(
    root: u64,
    input_rel: u64,
    output_rel: u64,
    extra: u64,
    group_exprs: u64,
) -> Result<(), SiftError> {
    let mut first = CAggPlan::zeroed();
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
    first.spec.part_finish =
        run_part_rw(24, None, &[root, input_rel, p2u(&raw const first.spec)])? != 0;
    let having = if extra != 0 {
        node_get(45, extra, 7)[0]
    } else {
        0
    };
    add_group_path_impl(&raw mut first, output_rel, group_exprs, having)
}

pub fn add_rows_partition_paths_impl(
    root: u64,
    input_rel: u64,
    output_rel: u64,
    k: u32,
) -> Result<(), SiftError> {
    let mut first = CAggPlan::zeroed();
    if run_part_plan(root, input_rel, output_rel, 0, 0, k, &raw mut first)? == 0 {
        return Ok(());
    }
    let mut scan = 0.0f64;
    let fed = f64::from_bits(invoke::call!(
        sift_agg_partition_rows_cost,
        f64_ptr_ptr,
        p2u(&raw const first),
        p2u(&raw mut scan)
    )?);
    let prune_start = invoke::call!(
        sift_agg_part_prune_at_start,
        bool_ptr,
        p2u(&raw const first.spec)
    )? != 0;
    let rows = f64::from_bits(node_get(48, input_rel, 3)[0]);
    let div = if prune_start {
        first.spec.nparts as f64
    } else {
        1.0
    };
    rows_add_impl(&raw mut first, k, rows / div, fed, scan, 0, 0.0, 0.0)
}

// ---- Exported C-ABI entrypoints ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_top_attno_of(
    root: *mut sift_abi::HostPlannerInfo,
    leaf: *const c_void,
    top: u32,
    attno: i16,
) -> i16 {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(0, || top_attno_of_impl(p2u(root), p2u(leaf), top, attno)) }
}

pub unsafe extern "C" fn sift_agg_leaf_attno_of(
    root: *mut sift_abi::HostPlannerInfo,
    leaf: *const c_void,
    top: u32,
    attno: i16,
) -> i16 {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(0, || {
            Ok(run_part_rw(
                17,
                None,
                &[
                    p2u(root),
                    p2u(leaf),
                    u64::from(top),
                    u64::from(attno as u16),
                ],
            )? as i16)
        })
    }
}

pub unsafe extern "C" fn sift_agg_index_as_parent(
    root: *mut sift_abi::HostPlannerInfo,
    leaf: *const c_void,
    top: u32,
    ix: *const c_void,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            run_part_rw(18, None, &[p2u(root), p2u(leaf), u64::from(top), p2u(ix)])
        })
    })
}

pub unsafe extern "C" fn sift_agg_table_attnos(
    root: *mut sift_abi::HostPlannerInfo,
    leaf: *const c_void,
    top: *const c_void,
) -> *const i16 {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            run_part_rw(19, None, &[p2u(root), p2u(leaf), p2u(top)])
        })
    })
}

pub unsafe fn sift_agg_live_leaves(
    root: *mut sift_abi::HostPlannerInfo,
    parent: *const c_void,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || run_part_rw(20, None, &[p2u(root), p2u(parent)])) })
}

pub unsafe extern "C" fn sift_agg_partitioned_rel_ok(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || partitioned_rel_ok_impl(p2u(root), p2u(rel))) }
}

pub unsafe extern "C" fn sift_agg_join_fact_ok(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            Ok(
                invoke::call!(sift_agg_plan_fact_ok, bool_ptr_ptr, p2u(root), p2u(fact))? != 0
                    || partitioned_rel_ok_impl(p2u(root), p2u(fact))?,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_partition_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
    group_exprs: *mut sift_abi::PgList,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            partition_paths_impl(
                p2u(root),
                p2u(input_rel),
                p2u(output_rel),
                p2u(extra),
                p2u(group_exprs),
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fact_paths(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut c_void,
    out: *mut c_void,
    compile: *mut c_void,
    add: *mut c_void,
    stmt: *const c_void,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            let mut first = CAggPlan::zeroed();
            let mut pc = PartRunState {
                root: p2u(root),
                parent: p2u(fact),
                out: p2u(out),
                compile_fn: p2u(compile),
                add_fn: p2u(add),
                stmt: p2u(stmt),
                use_part_stmt: false,
                extra: 0,
                group_exprs: 0,
                topk: 0,
                scratch: Box::new(CAggPlan::zeroed()),
                first: &raw mut first,
                last_sig: Vec::new(),
                sig_cx: 0,
            };
            let _ = run_part_rw(23, Some(&mut pc), &[p2u(root), p2u(fact), p2u(out)])?;
            Ok(())
        });
    }
}

pub unsafe fn sift_agg_add_rows_partition_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    k: u32,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            add_rows_partition_paths_impl(p2u(root), p2u(input_rel), p2u(output_rel), k)
        });
    }
}
