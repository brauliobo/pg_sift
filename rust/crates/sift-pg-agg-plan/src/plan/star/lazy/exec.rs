use super::*;
use crate::hooks::{
    cachebudget_evict_sift_cache_limit_bytes as sift_cache_limit_bytes,
    cachebudget_ops_sift_cache_delete_context as sift_cache_delete_context, pg_fields,
};
use crate::pg::NodeOpt;
use crate::pg::{node_ptr, opt_abi, planner_list, planner_node, u64_ptr};
use crate::plan::dim::cache::{
    CACHE_CX, SiftDimTry, dimcache_init, dimcache_journal_stamp, dimcache_journal_try, dimcache_readable,
    dimcache_unstable, index_loc_and_hash, rel_meta,
};
use crate::plan::dim::registry::{expr_epoch, type_epoch};

use crate::plan::node::{pg_gucs, pg_mcxt_create};
use crate::plan::s1::ast;
use crate::plan::s1::exec::{star_lazy, star_leaves};
use crate::plan::scope::scan_shell::star_read;
use crate::plan::star::lazy_probe;
use core::ffi::c_void;
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::McxtOps as _;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::mcxt::with_current;
use sift_pg_core::sys::crt::host_cb as native_ast;
const LAZY_PERSIST_MAX: usize = 8;
#[allow(clippy::too_many_arguments)]
unsafe fn lazy_persist_bind<'pg>(
    heap: NodeOpt<'pg>,
    lz_snap: Option<PgRef<'pg, sift_abi::HostSnap>>,
    lz_spec: &SiftRsLazySpecPrefix,
    lz_att: &[i16],
    lz_cls: &[u8],
    budget: u64,
) -> Result<Option<(PgRef<'pg, CLazyShared>, bool, [i8; STAR_MAX_PAY], u32)>, SiftError> {
    unsafe {
        let limit = sift_cache_limit_bytes();
        if heap.is_none() || limit == 0 || !pg_gucs()?.flag1 {
            return Ok(None);
        }
        if dimcache_unstable(PgRef::from_raw(lz_spec.qual_nodes.cast()))? {
            return Ok(None);
        }
        dimcache_init()?;
        let cache_cx = CACHE_CX.get();
        if cache_cx.is_null() {
            return Ok(None);
        }
        let (Some(heap_ref), Some(snap_ref)) =
            (heap.as_ptr().cast::<sift_abi::HostRel>().as_ref(), lz_snap.as_ptr().as_ref())
        else {
            return Ok(None);
        };
        let mut t = SiftDimTry::new(None, Some(snap_ref));
        if !dimcache_journal_try(&mut t, heap_ref, snap_ref)? {
            return Ok(None);
        }
        let mut heap_loc = CRelFileLocator::default();
        let (_, rel_hash, userid, _, _) = rel_meta(heap_ref, Some(&mut heap_loc), None)?;
        let (btree_loc, index_hash) = index_loc_and_hash(lz_spec.index_relid)?;
        let cur_expr = expr_epoch();
        let cur_type = type_epoch();
        let npay = lz_att.len();
        let mut stale_cxs: Vec<*mut sift_abi::HostMemCtx> = Vec::new();
        let mut hit_res: Option<(PgRef<'pg, CLazyShared>, bool, [i8; STAR_MAX_PAY], u32)> = None;
        let mut idx = 0usize;
        loop {
            let cand_sh = LAZY_PERSIST_REGS.with(|cell| {
                let regs = cell.borrow();
                regs.get(idx).map(|e| {
                    (
                        e.sh,
                        e.userid,
                        e.heap_loc,
                        e.btree_loc,
                        e.journal_index,
                        e.journal_loc,
                        e.stamp,
                        e.expr_epoch,
                        e.type_epoch,
                        e.stale,
                    )
                })
            });
            let Some((sh, e_uid, e_hloc, e_bloc, e_jidx, e_jloc, e_stamp, e_expr, e_type, e_stale)) = cand_sh else {
                break;
            };
            let matches = e_uid == userid
                && lazy_loc_eq(&e_hloc, &heap_loc)
                && lazy_loc_eq(&e_bloc, &btree_loc)
                && e_jidx == t.index
                && lazy_loc_eq(&e_jloc, &t.index_loc)
                && lazy_spec_eq(&(*sh).spec, lz_spec, true)?;
            if !matches {
                idx += 1;
                continue;
            }
            let valid = !e_stale && e_expr == cur_expr && e_type == cur_type && dimcache_readable(&t, &e_stamp)?;
            if !valid {
                let removed = LAZY_PERSIST_REGS.with(|cell| cell.borrow_mut().remove(idx));
                stale_cxs.push(removed.cx);
                continue;
            }
            let c = &mut *sh;
            let cur = c.npay as usize;
            if let Some(m) = lazy_shared_merge_pay(&c.pay_attnum[..cur], &c.pay_cls[..cur], lz_att, lz_cls) {
                c.pay_attnum[cur..(cur + m.nadd)].copy_from_slice(&m.add_att[..m.nadd]);
                c.pay_cls[cur..(cur + m.nadd)].copy_from_slice(&m.add_cls[..m.nadd]);
                c.npay = m.new_npay as c_int;
                c.snapshot = lz_snap.as_ptr();
                let mut pay_map = [0i8; STAR_MAX_PAY];
                pay_map[..npay].copy_from_slice(&m.pay_map[..npay]);
                hit_res = Some((sift_pg_base::pg::planner::live(c)?, true, pay_map, m.pay_mask));
                break;
            }
            idx += 1;
        }
        for cx in stale_cxs {
            sift_cache_delete_context(cx);
        }
        if hit_res.is_some() {
            return Ok(hit_res);
        }
        if !dimcache_journal_stamp(&mut t)? {
            return Ok(None);
        }
        let evicted = LAZY_PERSIST_REGS.with(|cell| {
            let mut regs = cell.borrow_mut();
            if regs.len() >= LAZY_PERSIST_MAX { Some(regs.remove(0).cx) } else { None }
        });
        if let Some(cx) = evicted {
            sift_cache_delete_context(cx);
        }
        let pcx = pg_mcxt_create(5, cache_cx.cast::<sift_abi::HostMemCtx>().as_ref(), c"sift lazy persist")?.as_ptr();
        let (mask, eff0) = lazy_shared_init_meta(npay, budget);
        let eff = eff0.min((limit as u64 / 4).max(65_536));
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pcx.cast());
        let sh_u64 = crate::plan::host::pg::context_zero(pcx.cast(), size_of::<CLazyShared>() as u64)?;
        let sh = &mut *sh_u64.cast::<CLazyShared>();
        sh.cx = pcx.cast();
        sh.snapshot = lz_snap.as_ptr();
        sh.spec = *lz_spec;
        sh.spec.qual_nodes = node_ptr(native_ast::copy(sh.spec.qual_nodes as *const _)?).cast();
        sh.npay = npay as c_int;
        sh.pay_attnum[..npay].copy_from_slice(lz_att);
        sh.pay_cls[..npay].copy_from_slice(lz_cls);
        sh.cap = 64;
        sh.ht =
            (crate::plan::host::pg::context_zero(pcx.cast(), (64 * size_of::<lazy_probe::CLazySharedEnt>()) as u64)?)
                .cast();
        sh.arena_cap = 1024;
        sh.arena = crate::plan::host::pg::context_alloc(pcx.cast(), 1024)?.cast();
        sh.budget = eff;
        drop(_mcxt);
        let mut pay_map = [0i8; STAR_MAX_PAY];
        for (p, slot) in pay_map.iter_mut().take(npay).enumerate() {
            *slot = p as i8;
        }
        LAZY_PERSIST_REGS.with(|cell| {
            cell.borrow_mut().push(PersistLazyEnt {
                cx: pcx,
                sh: sh_u64.cast(),
                userid,
                rel_hash,
                index_hash,
                heap_loc,
                btree_loc,
                journal_index: t.index,
                journal_loc: t.index_loc,
                stamp: t.stamp,
                expr_epoch: cur_expr,
                type_epoch: cur_type,
                stale: false,
            });
        });
        Ok(Some((sift_pg_base::pg::planner::live(sh)?, false, pay_map, mask)))
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn finish_lazy_shared_bind(
    lz: NodeOpt<'_>,
    lz_spec: &SiftRsLazySpecPrefix,
    pay_map_dst: u64,
    npay: usize,
    pay_map: &[i8; STAR_MAX_PAY],
    chosen: u64,
    hit: bool,
    pay_mask: u32,
) -> Result<(), SiftError> {
    unsafe {
        opt_slice_mut(u64_ptr::<i8>(pay_map_dst), npay).copy_from_slice(&pay_map[..npay]);
        let qn = lz_spec.qual_nodes;
        let qst = star_lazy::lazy_slot_state(lz)?[3];
        let _ = star_lazy::set_starlazy_spec_qual_nodes_fields(
            lz,
            PgRef::from_raw(qn.cast()),
            qst,
            chosen,
            u64::from(hit),
            u64::from(pay_mask),
        )?;
        Ok(())
    }
}
pub unsafe fn lazy_shared_bind(
    lz: NodeOpt<'_>,
    estate: NodeOpt<'_>,
    heap: NodeOpt<'_>,
    budget: u64,
) -> Result<(), SiftError> {
    unsafe {
        if estate.is_none() {
            return Ok(());
        }
        let qcx = star_leaves::estate_es_query_cxt(estate)?;
        if qcx.is_none() {
            return Ok(());
        }
        let m1 = star_lazy::starlazy_spec_fields(lz)?;
        let lz_spec = &*m1.1.as_ptr().cast::<SiftRsLazySpecPrefix>();
        let m8 = star_lazy::starlazy_col_to_key_fields(lz)?;
        let npay = (m8.0 & 0xffff_ffff) as usize;
        let pay_att_p = star_lazy::starlazy_idx_col_fields(lz)?[0].as_ptr().cast::<i16>();
        let lz_snap = star_lazy::lazy_probe_state(lz)?[1].as_ptr().cast::<sift_abi::HostSnap>();
        let mut lz_att = [0i16; STAR_MAX_PAY];
        let mut lz_cls = [0u8; STAR_MAX_PAY];
        lz_att[..npay].copy_from_slice(opt_slice(pay_att_p, npay));
        for p in 0..npay {
            lz_cls[p] = ((star_lazy::cell_flags(lz, p as u64)? >> 16) & 0xff) as u8;
        }
        if let Some((chosen, hit, pay_map, pay_mask)) =
            lazy_persist_bind(heap, PgRef::from_raw(lz_snap), lz_spec, &lz_att[..npay], &lz_cls[..npay], budget)?
        {
            return finish_lazy_shared_bind(
                lz,
                lz_spec,
                m8.2,
                npay,
                &pay_map,
                chosen.as_ptr().addr() as u64,
                hit,
                pay_mask,
            );
        }
        let (key, mut ptrs, mut found) = ((estate.as_ptr() as usize as u64) as usize, Vec::new(), false);
        LAZY_SHARED_REGS.with(|cell| {
            if let Some((_, list)) = cell.borrow().iter().find(|(k, _)| *k == key) {
                found = true;
                ptrs.extend(list.iter().rev().copied());
            }
        });
        if !found {
            sift_pg_base::pg::McxtRef::from_raw(qcx.as_ptr().cast())
                .on_reset(lazy_shared_reg_gone, estate.as_ptr().cast())?;
        }
        let (mut chosen, mut hit, mut pay_mask) = (0u64, false, 0u32);
        let mut pay_map = [0i8; STAR_MAX_PAY];
        for cand in ptrs {
            let c = &mut *(cand as *mut CLazyShared);
            if (c.snapshot).cast::<c_void>() != lz_snap.cast::<c_void>() || !lazy_spec_eq(&c.spec, lz_spec, true)? {
                continue;
            }
            let cur = c.npay as usize;
            if let Some(m) =
                lazy_shared_merge_pay(&c.pay_attnum[..cur], &c.pay_cls[..cur], &lz_att[..npay], &lz_cls[..npay])
            {
                c.pay_attnum[cur..(cur + m.nadd)].copy_from_slice(&m.add_att[..m.nadd]);
                c.pay_cls[cur..(cur + m.nadd)].copy_from_slice(&m.add_cls[..m.nadd]);
                c.npay = m.new_npay as c_int;
                pay_map[..npay].copy_from_slice(&m.pay_map[..npay]);
                pay_mask = m.pay_mask;
                hit = true;
                chosen = cand as u64;
                break;
            }
        }
        if chosen == 0 {
            let (mask, eff) = lazy_shared_init_meta(npay, budget);
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(qcx.as_ptr().cast());
            let sh_u64 = crate::plan::host::pg::context_zero(qcx.as_ptr(), size_of::<CLazyShared>() as u64)?;
            let sh = &mut *sh_u64.cast::<CLazyShared>();
            sh.cx = qcx.as_ptr().cast();
            sh.snapshot = lz_snap;
            sh.spec = *lz_spec;
            sh.spec.qual_nodes = node_ptr(native_ast::copy(sh.spec.qual_nodes as *const _)?).cast();
            sh.npay = npay as c_int;
            sh.pay_attnum[..npay].copy_from_slice(&lz_att[..npay]);
            sh.pay_cls[..npay].copy_from_slice(&lz_cls[..npay]);
            sh.cap = 64;
            sh.ht = (crate::plan::host::pg::context_zero(
                qcx.as_ptr(),
                (64 * size_of::<lazy_probe::CLazySharedEnt>()) as u64,
            )?)
            .cast();
            sh.arena_cap = 1024;
            sh.arena = crate::plan::host::pg::context_alloc(qcx.as_ptr(), 1024)?.cast();
            sh.budget = eff;
            drop(_mcxt);
            for (p, slot) in pay_map.iter_mut().take(npay).enumerate() {
                *slot = p as i8;
            }
            pay_mask = mask;
            chosen = (sh_u64) as usize as u64;
            LAZY_SHARED_REGS.with(|cell| {
                let mut regs = cell.borrow_mut();
                if let Some((_, list)) = regs.iter_mut().find(|(k, _)| *k == key) {
                    list.push(chosen as usize);
                } else {
                    regs.push((key, vec![chosen as usize]));
                }
            });
        }
        finish_lazy_shared_bind(lz, lz_spec, m8.2, npay, &pay_map, chosen, hit, pay_mask)
    }
}
#[inline]
pub fn lazy_trace_var_att(
    cur: NodeOpt<'_>,
    var_expr: NodeOpt<'_>,
    srel: u32,
) -> Result<Option<(u32, u32, i16)>, SiftError> {
    let v = star_lazy::star_lazy_resolve_ios_var(cur, var_expr)?.as_ptr().cast::<PgNode>();
    if v.is_null() {
        return Ok(None);
    }
    let vp = pg_fields::var_info(planner_node(&v.cast()));
    let (vno, vatt) = ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
    if vno != srel || vatt <= 0 {
        Ok(None)
    } else {
        Ok(Some((
            pg_fields::var_type(planner_node(&v.cast())) as u32,
            pg_fields::var_collation(planner_node(&v.cast())) as u32,
            vatt,
        )))
    }
}
pub unsafe fn star_lazy_try(
    ps: NodeOpt<'_>,
    x_u64: NodeOpt<'_>,
    d: i32,
    budget: u64,
    unfiltered_fact_rows: f64,
    fact: NodeOpt<'_>,
    cx: NodeOpt<'_>,
    dim_u64: NodeOpt<'_>,
    allow_cube_outer: bool,
) -> Result<bool, SiftError> {
    unsafe {
        if ps.is_none() {
            return Ok(false);
        }
        let x = &*x_u64.as_ptr().cast_const().cast::<CSiftAggExt>();
        let xd = &x.dim[d as usize];
        if xd.nkeys < 1 || (xd.nkeys as usize) > STAR_MAX_KEYS {
            return Ok(false);
        }
        let nk = xd.nkeys as usize;
        let lzcx = crate::plan::host::pg::create_context(cx.as_ptr(), c"sift star lazy lookup".as_ptr().cast())?;
        let mcxt_lz = sift_pg_base::pg::PgMcxtGuard::switch(lzcx.cast());
        use sift_pg_base::pg::{McxtOps, McxtRef};
        let lazy = star_lazy::allocate(McxtRef::from_raw(lzcx.cast()))?;
        let lz = lazy.as_ptr();
        let m1 = star_lazy::starlazy_spec_fields(PgRef::from_raw(lz))?;
        star_read(x, d as usize, budget, &mut *m1.2.as_ptr().cast())?;
        let mut kcls = [0u32; STAR_MAX_KEYS];
        let mut knat = [false; STAR_MAX_KEYS];
        for k in 0..nk {
            let ki = star_lazy::cell_flags(PgRef::from_raw(lz), k as u64)?;
            kcls[k] = ki as u8 as u32;
            knat[k] = ((ki >> 8) & 1) != 0;
        }
        let sh = &*m1.2.as_ptr().cast::<CSiftStarShape>();
        let skip_unsafe = crate::plan::fuse::exec_safety::lookup_skip_unsafe(ps, xd.probed, fact)?;
        if !lazy_try_eligible(
            xd.mode as u8,
            xd.null_safe,
            xd.nkeys,
            !x.on[d as usize].is_null(),
            xd.guard_dims,
            sh.date_to_ts_mask,
            sh.dim_date_to_ts_mask,
            &kcls[..nk],
            &knat[..nk],
            skip_unsafe,
        ) {
            drop(mcxt_lz);
            let _ = crate::plan::host::pg::delete_context(lzcx)?;
            return Ok(false);
        }
        let pcx = crate::plan::host::pg::create_context(lzcx, c"sift star lazy probe".as_ptr().cast())?;
        let estate = star_leaves::planstate_state(ps)?;
        let _ = star_lazy::set_planstate_state_fields(
            PgRef::from_raw(lz),
            PgRef::from_raw(lzcx),
            cx,
            PgRef::from_raw(pcx),
            ps,
            budget,
        )?;
        let _ = star_lazy::set_starlazy_npay(PgRef::from_raw(lz), xd.npay as u64)?;
        let spec = &mut *m1.1.as_ptr().cast::<SiftRsLazySpecPrefix>();
        spec.nkeys = xd.nkeys;
        for k in 0..nk {
            spec.key_cls[k] = kcls[k] as u8;
        }
        let pay_att_p = star_lazy::starlazy_idx_col_fields(PgRef::from_raw(lz))?[0].as_ptr().cast::<i16>();
        let (mut ok, mut heap) = (false, ptr::null_mut::<PgNode>());
        if xd.probed {
            let (inner_v, outer_v, _) = s1_special_vars()?;
            let (inner16, outer16) = (inner_v & 0xffff, outer_v & 0xffff);
            let (pss, nodes) = collect_chain(ps, true)?;
            if let Some(ch) = classify_probed_chain(&nodes) {
                let join = pss[ch.join_idx].as_ptr();
                let limit_ps = pss[ch.limit_idx].as_ptr();
                let sort_ps = if ch.sort_idx >= 0 { pss[ch.sort_idx as usize].as_ptr() } else { ptr::null_mut() };
                let inner = pss[ch.scan_idx].as_ptr();
                let outer_j = node_ptr(star_lazy::planstate_plan_fields(PgRef::from_raw(join))?.1);
                let veto = !allow_cube_outer
                    && !outer_j.is_null()
                    && star_lazy::outer_keeps_cubes(PgRef::from_raw(outer_j))? != 0;
                if !veto {
                    let (srel, relation) = star_lazy::scan_rel_fields(PgRef::from_raw(inner));
                    heap = node_ptr(relation).cast();
                    let sc3 = star_lazy::star_lazy_planstate_plan_fields_1_3(PgRef::from_raw(inner))?;
                    let pix = node_ptr(sc3.0);
                    spec.dir = sc3.3 as u32 as i32;
                    let (iqo, pq) = if sc3.2 != 0
                        && star_lazy::planstate_plan_fields(PgRef::from_raw(inner))?.0 & 0xff == 2
                    {
                        let pq0 = star_leaves::planstate_plan_fields(PgRef::from_raw(inner))?;
                        (
                            with_current(|memory| {
                                star_lazy::star_lazy_rewrite_ios_expr(memory, sc3.1, sc3.2).map(|node| node.as_ptr())
                            })?
                            .cast::<PgList>(),
                            with_current(|memory| {
                                star_lazy::star_lazy_rewrite_ios_expr(memory, pq0, sc3.2).map(|node| node.as_ptr())
                            })?,
                        )
                    } else {
                        (u64_ptr::<PgList>(sc3.1), node_ptr(sc3.2))
                    };
                    let nest_params =
                        child!(child!(&join, PlanState, plan), NestLoop, nest_params).as_ptr().cast::<PgList>();
                    let nnp = planner_list(&nest_params.cast()).len() as i64;
                    let (mut quals, mut mk) = (ptr::null_mut::<PgNode>(), 0u32);
                    for qi in 0..(planner_list(&iqo.cast()).len() as i64) {
                        let q = opt_abi(planner_list(&iqo.cast()).get((qi) as usize)).as_ptr().cast::<PgNode>();
                        let mut isk = false;
                        if pg_fields::tag(planner_node(&q.cast())) == TAG_OPEXPR {
                            let args = pg_fields::op_args(crate::pg::planner_operator(&q.cast()))
                                .as_ptr()
                                .cast::<sift_abi::PgList>();
                            if (planner_list(&args.cast()).len() as u64) == 2 {
                                let opno = pg_fields::operator(crate::pg::planner_operator(&q.cast())) as u32;
                                for side in 0..2 {
                                    if isk {
                                        break;
                                    }
                                    let v = pg_fields::strip(planner_node(
                                        &(opt_abi(planner_list(&args.cast()).get((side) as usize)).as_ptr()).cast(),
                                    ))
                                    .as_ptr()
                                    .cast::<PgNode>();
                                    let prm = pg_fields::strip(planner_node(
                                        &(opt_abi(planner_list(&args.cast()).get((1 - side) as usize)).as_ptr()).cast(),
                                    ))
                                    .as_ptr()
                                    .cast::<PgNode>();
                                    if prm.is_null()
                                        || pg_fields::tag(planner_node(&prm.cast())) != TAG_PARAM
                                        || v.is_null()
                                        || pg_fields::tag(planner_node(&v.cast())) != TAG_VAR
                                    {
                                        continue;
                                    }
                                    let pp = native_ast::param(prm.cast_const());
                                    if (pp & 0xff) != PARAM_EXEC {
                                        continue;
                                    }
                                    let pid = ((pp >> 8) & 0xffff) as i16 as i32;
                                    let vp = pg_fields::var_info(planner_node(&v.cast()));
                                    let (vno, vatt) = ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
                                    let vt = pg_fields::var_type(planner_node(&v.cast())) as u32;
                                    if vno != srel || vatt <= 0 || opno != star_lazy::type_cache(u64::from(vt))? as u32
                                    {
                                        continue;
                                    }
                                    let mut nlp_att = -1i16;
                                    for ni in 0..nnp {
                                        let nli = star_lazy::var_attno(PgRef::from_raw(
                                            opt_abi(planner_list(&nest_params.cast()).get((ni) as usize)).as_ptr(),
                                        ))?;
                                        if nli.0 as i32 == pid {
                                            nlp_att = nli.1 as i16;
                                            break;
                                        }
                                    }
                                    if nlp_att < 0 {
                                        continue;
                                    }
                                    for k in 0..nk {
                                        let kv = trace_var(ps, PgRef::from_raw(join), xd.kcol[k])?.as_ptr();
                                        if !kv.is_null() {
                                            let kvp = pg_fields::var_info(planner_node(&kv.cast()));
                                            if (kvp & 0xffff) as u32 == outer16
                                                && ((kvp >> 16) & 0xffff) as i16 == nlp_att
                                            {
                                                spec.key_attnum[k] = vatt;
                                                spec.key_typid[k] = native_ast::base_type(u32::from(vt))? as u32;
                                                spec.key_coll[k] =
                                                    pg_fields::var_collation(planner_node(&v.cast())) as u32;
                                                mk |= 1u32 << k;
                                                isk = true;
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if !isk {
                            quals = ast::append(quals.cast(), q.cast())?.cast();
                        }
                    }
                    ok = mk == (1u32 << nk) - 1;
                    for k in 0..nk {
                        ok &= lazy_key_type_ok(spec.key_typid[k]);
                    }
                    let inner_j = node_ptr(star_lazy::planstate_plan_fields(PgRef::from_raw(join))?.2);
                    for p in 0..(xd.npay as usize) {
                        if !ok {
                            break;
                        }
                        let v0 = trace_var(ps, PgRef::from_raw(join), xd.pcol[p])?.as_ptr();
                        if v0.is_null() || (pg_fields::var_info(planner_node(&v0.cast())) & 0xffff) as u32 != inner16 {
                            ok = false;
                            break;
                        }
                        let v1 = trace_var(
                            PgRef::from_raw(inner_j),
                            PgRef::from_raw(inner),
                            ((pg_fields::var_info(planner_node(&v0.cast())) >> 16) & 0xffff) as i16,
                        )?;
                        if let Some((_, _, vatt)) = lazy_trace_var_att(PgRef::from_raw(inner), v1, srel)? {
                            *pay_att_p.add(p) = vatt;
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    quals = ast::concat(quals.cast(), ast::copy_list(pq)?)?.cast();
                    if ok && !sort_ps.is_null() {
                        ok = extract_tb(
                            PgRef::from_raw(lz),
                            spec,
                            PgRef::from_raw(sort_ps),
                            PgRef::from_raw(inner),
                            srel,
                            0,
                        )?;
                    }
                    if ok {
                        let scix = star_leaves::relation_info(PgRef::from_raw(pix))? as u32;
                        ok = pick_ix(
                            PgRef::from_raw(lz),
                            spec,
                            PgRef::from_raw(heap.cast()),
                            PgRef::from_raw(limit_ps),
                            PgRef::from_raw(inner),
                            srel,
                            scix,
                            PgRef::from_raw(pix),
                            true,
                            !sort_ps.is_null(),
                            PgRef::from_raw(quals.cast()),
                        )?;
                    }
                }
            }
        } else {
            let (pss, nodes) = collect_chain(ps, false)?;
            if let Some(ch) = classify_unprobed_chain(&nodes, xd.first_row) {
                let ups = if ch.uniq_idx >= 0 { pss[ch.uniq_idx as usize].as_ptr() } else { ptr::null_mut() };
                let sps = if ch.sort_idx >= 0 { pss[ch.sort_idx as usize].as_ptr() } else { ptr::null_mut() };
                let cur = pss[ch.scan_idx].as_ptr();
                let (srel, relation) = star_lazy::scan_rel_fields(PgRef::from_raw(cur));
                heap = crate::pg::node_ptr(relation).cast();
                if let Some(rel) = heap.cast::<sift_abi::HostRel>().as_ref() {
                    ok = lazy_heap_size_ok(f64::from(rel.row_estimate()), rel.blocks()?);
                }
                for k in 0..nk {
                    if !ok {
                        break;
                    }
                    let traced = trace_var(ps, PgRef::from_raw(cur), xd.kcol[k])?;
                    let Some((ty, coll, vatt)) = lazy_trace_var_att(PgRef::from_raw(cur), traced, srel)? else {
                        ok = false;
                        break;
                    };
                    let bt = native_ast::base_type(ty)? as u32;
                    if !lazy_key_type_ok(bt) {
                        ok = false;
                    } else {
                        spec.key_attnum[k] = vatt;
                        spec.key_typid[k] = bt;
                        spec.key_coll[k] = coll;
                    }
                }
                for p in 0..(xd.npay as usize) {
                    if !ok {
                        break;
                    }
                    let traced = trace_var(ps, PgRef::from_raw(cur), xd.pcol[p])?;
                    if let Some((_, _, vatt)) = lazy_trace_var_att(PgRef::from_raw(cur), traced, srel)? {
                        *pay_att_p.add(p) = vatt;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok && !ups.is_null() {
                    let ui = star_lazy::star_lazy_planstate_plan_fields_1_6(PgRef::from_raw(ups))?;
                    if ui.0 as i32 != xd.nkeys
                        || !cols_match(spec, PgRef::from_raw(ups), PgRef::from_raw(cur), srel, ui.1, xd.nkeys)?
                    {
                        ok = false;
                    }
                }
                if ok && !sps.is_null() {
                    let si = star_lazy::star_lazy_planstate_plan_fields_1_4(PgRef::from_raw(sps))?;
                    ok = (si.0 as i32) >= xd.nkeys
                        && cols_match(spec, PgRef::from_raw(sps), PgRef::from_raw(cur), srel, si.1, xd.nkeys)?
                        && extract_tb(
                            PgRef::from_raw(lz),
                            spec,
                            PgRef::from_raw(sps),
                            PgRef::from_raw(cur),
                            srel,
                            xd.nkeys,
                        )?;
                }
                if ok {
                    let cur_tag = star_lazy::planstate_plan_fields(PgRef::from_raw(cur))?.0 & 0xff;
                    let sc3 = star_lazy::star_lazy_planstate_plan_fields_1_3(PgRef::from_raw(cur))?;
                    let mut quals =
                        ast::copy_list(node_ptr(star_leaves::planstate_plan_fields(PgRef::from_raw(cur))?))?;
                    let mut scix = 0u32;
                    if cur_tag == 1 {
                        quals = ast::concat(quals, ast::copy_list(node_ptr(sc3.1))?)?;
                        scix = star_leaves::relation_info(PgRef::from_raw(node_ptr(sc3.0)))? as u32;
                    } else if cur_tag == 2 {
                        quals = with_current(|memory| {
                            star_lazy::star_lazy_rewrite_ios_expr(memory, (quals) as usize as u64, sc3.2)
                                .map(|node| node.as_ptr())
                        })?;
                        quals = ast::concat(
                            quals,
                            with_current(|memory| {
                                star_lazy::star_lazy_rewrite_ios_expr(memory, sc3.1, sc3.2).map(|node| node.as_ptr())
                            })?,
                        )?;
                        scix = star_leaves::relation_info(PgRef::from_raw(node_ptr(sc3.0)))? as u32;
                    } else if cur_tag == 4 {
                        quals = ast::concat(quals, ast::copy_list(node_ptr(sc3.1))?)?;
                        if sc3.3 != 0 {
                            scix = star_leaves::relation_info(PgRef::from_raw(node_ptr(sc3.3)))? as u32;
                        }
                    }
                    if !ups.is_null() && sps.is_null() {
                        if sc3.0 == 0 {
                            ok = false;
                        } else {
                            spec.dir = sc3.3 as u32 as i32;
                            ok = pick_ix(
                                PgRef::from_raw(lz),
                                spec,
                                PgRef::from_raw(heap.cast()),
                                None,
                                None,
                                srel,
                                scix,
                                PgRef::from_raw(node_ptr(sc3.0)),
                                false,
                                false,
                                PgRef::from_raw(quals.cast()),
                            )?;
                        }
                    } else {
                        let wtb = spec.ntb > 0;
                        ok = pick_ix(
                            PgRef::from_raw(lz),
                            spec,
                            PgRef::from_raw(heap.cast()),
                            None,
                            None,
                            srel,
                            scix,
                            None,
                            true,
                            wtb,
                            PgRef::from_raw(quals.cast()),
                        )?;
                    }
                }
            }
        }
        let reltuples = heap.cast::<sift_abi::HostRel>().as_ref().map_or(0.0, |rel| f64::from(rel.row_estimate()));
        if !ok || !lazy_fact_ratio_ok(unfiltered_fact_rows, reltuples) {
            drop(mcxt_lz);
            let _ = star_lazy::close(PgRef::from_raw(lz))?;
            return Ok(false);
        }
        let ix_rel = star_lazy::lazy_probe_state(PgRef::from_raw(lz))?[2];
        spec.heap_relid = star_leaves::relation_info(PgRef::from_raw(heap.cast()))? as u32;
        spec.index_relid = star_leaves::relation_info(ix_rel)? as u32;
        let idx_col_p = star_lazy::starlazy_idx_col_fields(PgRef::from_raw(lz))?[1].as_ptr().cast::<i16>();
        let lc = (spec.nconst + spec.nkeys - 1) as usize;
        let indopt = star_lazy::index_shape(ix_rel)?.options.get(lc).copied().unwrap_or(0);
        let mut col_to_key = [0u8; STAR_MAX_KEYS];
        let (ok_r, lk) = lazy_col_to_key_and_range_ok(
            spec.dir,
            spec.nconst,
            spec.nkeys,
            opt_slice(idx_col_p, nk),
            &kcls[..nk],
            indopt,
            &mut col_to_key[..nk],
        );
        let c2k_p = u64_ptr::<u8>(star_lazy::starlazy_col_to_key_fields(PgRef::from_raw(lz))?.1);
        opt_slice_mut(c2k_p, nk).copy_from_slice(&col_to_key[..nk]);
        if ok_r {
            let kt = spec.key_typid[lk];
            let ge = star_lazy::btree_strategy_function(ix_rel, lc as u64, u64::from(kt), BT_GE_STRATEGY)?;
            let le = star_lazy::btree_strategy_function(ix_rel, lc as u64, u64::from(kt), BT_LE_STRATEGY)?;
            if ge != 0 && le != 0 {
                let _ = star_lazy::set_starlazy_can_range_fields(PgRef::from_raw(lz), ge, le)?;
            }
        }
        lazy_shared_bind(PgRef::from_raw(lz), estate, PgRef::from_raw(heap), budget)?;
        let sh_ptr = crate::plan::host::exec::leaf::lazy::initialize(&mut *lz.cast(), ps, u64::from(xd.probed))?;
        drop(mcxt_lz);
        let _mcxt_cx = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr().cast());
        {
            let dim = &mut *dim_u64.as_ptr().cast::<CSiftStarDim>();
            sift_star_dim_init(dim, sh_ptr.as_ptr().cast());
            dim.dense = false;
            dim.unique_keys = true;
            dim.finished = true;
            dim.lazy = lz.cast();
        }
        Ok(true)
    }
}
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_lazy_close(lz: *mut c_void) {
    if !lz.is_null() {
        unsafe {
            s1_pg_call((), || {
                let _ = star_lazy::close(PgRef::from_raw(lz.cast()))?;
                Ok(())
            })
        };
    }
}
#[cfg(feature = "host-pg")]
pub unsafe fn sift_star_lazy_same(a: NodeOpt<'_>, b: NodeOpt<'_>) -> bool {
    if a.is_none() || b.is_none() {
        return a.as_ptr().cast_const() == b.as_ptr().cast_const();
    }
    unsafe {
        s1_pg_call(false, || {
            let sa = star_lazy::starlazy_spec_fields(a)?.1.as_ptr().cast::<SiftRsLazySpecPrefix>();
            let sb = star_lazy::starlazy_spec_fields(b)?.1.as_ptr().cast::<SiftRsLazySpecPrefix>();
            lazy_spec_eq(&*sa, &*sb, false)
        })
    }
}
#[cfg(feature = "host-pg")]
pub unsafe fn sift_star_lazy_same_pay(a: NodeOpt<'_>, pa: c_int, b: NodeOpt<'_>, pb: c_int) -> bool {
    if a.is_none() || b.is_none() {
        return false;
    }
    unsafe {
        s1_pg_call(false, || {
            let (au, bu) = (a.as_ptr(), b.as_ptr());
            let na = (star_lazy::starlazy_col_to_key_fields(PgRef::from_raw(au))?.0 & 0xffff_ffff) as i32;
            let nb = (star_lazy::starlazy_col_to_key_fields(PgRef::from_raw(bu))?.0 & 0xffff_ffff) as i32;
            let aa = if pa >= 0 && pa < na {
                *star_lazy::starlazy_idx_col_fields(PgRef::from_raw(au))?[0].as_ptr().cast::<i16>().add(pa as usize)
            } else {
                0
            };
            let ab = if pb >= 0 && pb < nb {
                *star_lazy::starlazy_idx_col_fields(PgRef::from_raw(bu))?[0].as_ptr().cast::<i16>().add(pb as usize)
            } else {
                0
            };
            Ok(lazy_same_pay(na, pa, aa, nb, pb, ab))
        })
    }
}
use crate::plan::fields::child;
