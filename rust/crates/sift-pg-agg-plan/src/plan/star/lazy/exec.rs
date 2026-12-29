use super::*;
use crate::hooks::{
    caches_sift_cache_delete_context as sift_cache_delete_context,
    caches_sift_cache_limit_bytes as sift_cache_limit_bytes, pg_fields,
};
use crate::plan::dim::cache::{
    CACHE_CX, SiftDimTry, dimcache_init, dimcache_journal_stamp, dimcache_journal_try,
    dimcache_readable, dimcache_unstable, index_loc_and_hash, rel_meta,
};
use crate::plan::dim::registry::{expr_epoch, type_epoch};
use crate::plan::node::{pg_gucs, pg_mcxt_create};
use crate::plan::s1::ast;
use crate::plan::s1::exec::star_lazy;
use crate::plan::s1::exec::star_leaves;
use crate::plan::star::lazy_probe;
use core::ffi::c_void;
use core::ptr;
use sift_abi::ffi::{CRelFileLocator, CSiftConnStamp};
use sift_abi::{PgList, PgNode};
use sift_cost::star::lazy::LazyTryEligibleArgs;
use sift_pg_core::sys::crt::host_cb as native_ast;
const LAZY_PERSIST_MAX: usize = 8;
#[allow(clippy::too_many_arguments)]
unsafe fn lazy_persist_bind(
    heap: *mut sift_abi::PgNode,
    lz_snap: *mut sift_abi::HostSnap,
    lz_spec: *const SiftRsLazySpecPrefix,
    lz_att: &[i16],
    lz_cls: &[u8],
    budget: u64,
) -> Result<Option<(u64, bool, [i8; STAR_MAX_PAY], u32)>, SiftError> {
    unsafe {
        let limit = sift_cache_limit_bytes();
        if heap.is_null() || limit == 0 || !pg_gucs()?.flag1 {
            return Ok(None);
        }
        if dimcache_unstable((*lz_spec).qual_nodes.cast())? {
            return Ok(None);
        }
        dimcache_init()?;
        let cache_cx = CACHE_CX.get();
        if cache_cx.is_null() {
            return Ok(None);
        }
        let mut t = SiftDimTry {
            mcx: ptr::null_mut(),
            rcx: ptr::null_mut(),
            snap: lz_snap,
            heap: ptr::null_mut(),
            index: 0,
            index_loc: CRelFileLocator::default(),
            stamp: CSiftConnStamp::default(),
            stamps: Vec::new(),
            key: String::new(),
            expr_epoch: 0,
            type_epoch: 0,
            type_sensitive: false,
            stamped: false,
            _owned: ptr::null_mut(),
        };
        if !dimcache_journal_try(&mut t, heap.cast(), lz_snap)? {
            return Ok(None);
        }
        let mut heap_loc = CRelFileLocator::default();
        let (_, rel_hash, userid, _, _) = rel_meta(heap.cast(), &mut heap_loc, ptr::null_mut())?;
        let (btree_loc, index_hash) = index_loc_and_hash((*lz_spec).index_relid)?;
        let cur_expr = expr_epoch();
        let cur_type = type_epoch();
        let npay = lz_att.len();
        let mut stale_cxs: Vec<*mut sift_abi::HostMemCtx> = Vec::new();
        let mut hit_res: Option<(u64, bool, [i8; STAR_MAX_PAY], u32)> = None;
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
            let Some((
                sh,
                e_uid,
                e_hloc,
                e_bloc,
                e_jidx,
                e_jloc,
                e_stamp,
                e_expr,
                e_type,
                e_stale,
            )) = cand_sh
            else {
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
            let valid = !e_stale
                && e_expr == cur_expr
                && e_type == cur_type
                && dimcache_readable(&t, &e_stamp)?;
            if !valid {
                let removed = LAZY_PERSIST_REGS.with(|cell| cell.borrow_mut().remove(idx));
                stale_cxs.push(removed.cx);
                continue;
            }
            let c = &mut *sh;
            let cur = c.npay as usize;
            if let Some(m) = lazy_shared_merge_pay(
                &c.pay_attnum[..cur],
                &c.pay_cls[..cur],
                lz_att,
                lz_cls,
            ) {
                c.pay_attnum[cur..(cur + m.nadd)].copy_from_slice(&m.add_att[..m.nadd]);
                c.pay_cls[cur..(cur + m.nadd)].copy_from_slice(&m.add_cls[..m.nadd]);
                c.npay = m.new_npay as c_int;
                c.snapshot = lz_snap;
                let mut pay_map = [0i8; STAR_MAX_PAY];
                pay_map[..npay].copy_from_slice(&m.pay_map[..npay]);
                hit_res = Some((sh as u64, true, pay_map, m.pay_mask));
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
            if regs.len() >= LAZY_PERSIST_MAX {
                Some(regs.remove(0).cx)
            } else {
                None
            }
        });
        if let Some(cx) = evicted {
            sift_cache_delete_context(cx);
        }
        let pcx = pg_mcxt_create(5, cache_cx.cast(), c"sift lazy persist")?;
        let (mask, eff0) = lazy_shared_init_meta(npay, budget);
        let eff = eff0.min((limit as u64 / 4).max(65_536));
        let old = crate::plan::host::pg::switch(pcx.cast());
        let sh_u64 = crate::plan::host::pg::context_zero(pcx.cast(), size_of::<CLazyShared>() as u64)?;
        let sh = &mut *sh_u64.cast::<CLazyShared>();
        sh.cx = pcx.cast();
        sh.snapshot = lz_snap;
        sh.spec = *lz_spec;
        sh.spec.qual_nodes = (native_ast::copy(sh.spec.qual_nodes as *const _)? as usize
            as *mut sift_abi::PgNode)
            .cast();
        sh.npay = npay as c_int;
        sh.pay_attnum[..npay].copy_from_slice(lz_att);
        sh.pay_cls[..npay].copy_from_slice(lz_cls);
        sh.cap = 64;
        sh.ht = (crate::plan::host::pg::context_zero(
            pcx.cast(),
            (64 * size_of::<lazy_probe::CLazySharedEnt>()) as u64,
        )?)
        .cast();
        sh.arena_cap = 1024;
        sh.arena = crate::plan::host::pg::context_alloc(pcx.cast(), 1024)?.cast();
        sh.budget = eff;
        let _ = crate::plan::host::pg::switch(old);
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
        Ok(Some((sh_u64 as usize as u64, false, pay_map, mask)))
    }
}
pub fn lazy_shared_bind(
    lz: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgNode,
    heap: *mut sift_abi::PgNode,
    budget: u64,
) -> Result<(), SiftError> {
    unsafe {
        if estate.is_null() {
            return Ok(());
        }
        let qcx = star_leaves::estate_es_query_cxt(estate)?;
        if qcx.is_null() {
            return Ok(());
        }
        let m1 = star_lazy::starlazy_spec_fields(lz)?;
        let lz_spec = m1.1.cast::<SiftRsLazySpecPrefix>();
        let m8 = star_lazy::starlazy_col_to_key_fields(lz)?;
        let npay = (m8.0 & 0xffff_ffff) as usize;
        let pay_att_p = star_lazy::starlazy_idx_col_fields(lz)?[0].cast::<i16>();
        let lz_snap = star_lazy::lazy_probe_state(lz)?[1].cast::<sift_abi::HostSnap>();
        let mut lz_att = [0i16; STAR_MAX_PAY];
        let mut lz_cls = [0u8; STAR_MAX_PAY];
        lz_att[..npay].copy_from_slice(opt_slice(pay_att_p, npay));
        for p in 0..npay {
            lz_cls[p] = ((star_lazy::cell_flags(lz, p as u64)? >> 16) & 0xff) as u8;
        }
        if let Some((chosen, hit, pay_map, pay_mask)) =
            lazy_persist_bind(heap, lz_snap, lz_spec, &lz_att[..npay], &lz_cls[..npay], budget)?
        {
            opt_slice_mut(m8.2 as usize as *mut i8, npay).copy_from_slice(&pay_map[..npay]);
            let qn = (*lz_spec).qual_nodes;
            let qst = star_lazy::lazy_slot_state(lz)?[3];
            let _ = star_lazy::set_starlazy_spec_qual_nodes_fields(
                lz,
                qn.cast(),
                qst,
                chosen,
                u64::from(hit),
                u64::from(pay_mask),
            )?;
            return Ok(());
        }
        let (key, mut ptrs, mut found) = ((estate as usize as u64) as usize, Vec::new(), false);
        LAZY_SHARED_REGS.with(|cell| {
            if let Some((_, list)) = cell.borrow().iter().find(|(k, _)| *k == key) {
                found = true;
                ptrs.extend(list.iter().rev().copied());
            }
        });
        if !found {
            let _ = star_lazy::on_reset(
                qcx,
                estate,
                (lazy_shared_reg_gone as *const ()).cast_mut().cast(),
            )?;
        }
        let (mut chosen, mut hit, mut pay_mask) = (0u64, false, 0u32);
        let mut pay_map = [0i8; STAR_MAX_PAY];
        for cand in ptrs {
            let c = &mut *(cand as *mut CLazyShared);
            if (c.snapshot).cast::<c_void>() != lz_snap.cast::<c_void>()
                || !lazy_spec_eq(&c.spec, lz_spec, true)?
            {
                continue;
            }
            let cur = c.npay as usize;
            if let Some(m) = lazy_shared_merge_pay(
                &c.pay_attnum[..cur],
                &c.pay_cls[..cur],
                &lz_att[..npay],
                &lz_cls[..npay],
            ) {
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
            let old = crate::plan::host::pg::switch(qcx);
            let sh_u64 = crate::plan::host::pg::context_zero(qcx, size_of::<CLazyShared>() as u64)?;
            let sh = &mut *sh_u64.cast::<CLazyShared>();
            sh.cx = qcx.cast();
            sh.snapshot = lz_snap;
            sh.spec = *lz_spec;
            sh.spec.qual_nodes = (native_ast::copy(sh.spec.qual_nodes as *const _)? as usize
                as *mut sift_abi::PgNode)
                .cast();
            sh.npay = npay as c_int;
            sh.pay_attnum[..npay].copy_from_slice(&lz_att[..npay]);
            sh.pay_cls[..npay].copy_from_slice(&lz_cls[..npay]);
            sh.cap = 64;
            sh.ht = (crate::plan::host::pg::context_zero(
                qcx,
                (64 * size_of::<lazy_probe::CLazySharedEnt>()) as u64,
            )?)
            .cast();
            sh.arena_cap = 1024;
            sh.arena = crate::plan::host::pg::context_alloc(qcx, 1024)?.cast();
            sh.budget = eff;
            let _ = crate::plan::host::pg::switch(old);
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
        opt_slice_mut(m8.2 as usize as *mut i8, npay).copy_from_slice(&pay_map[..npay]);
        let qn = (*lz_spec).qual_nodes;
        let qst = star_lazy::lazy_slot_state(lz)?[3];
        let _ = star_lazy::set_starlazy_spec_qual_nodes_fields(
            lz,
            qn.cast(),
            qst,
            chosen,
            u64::from(hit),
            u64::from(pay_mask),
        )?;
        Ok(())
    }
}
#[inline]
pub fn lazy_new_mcxt(
    parent: *mut sift_abi::PgNode,
    name: &core::ffi::CStr,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(crate::plan::host::pg::create_context(
        parent,
        name.as_ptr().cast_mut().cast(),
    )?)
}
#[inline]
pub fn lazy_trace_var_att(
    cur: *mut sift_abi::PgNode,
    var_expr: *mut sift_abi::PgNode,
    srel: u32,
) -> Result<Option<(*mut PgNode, i16)>, SiftError> {
    let v = star_lazy::star_lazy_resolve_ios_var(cur, var_expr)?.cast::<PgNode>();
    if v.is_null() {
        return Ok(None);
    }
    let vp = pg_fields::var_info(v.cast_const());
    let (vno, vatt) = ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
    if vno != srel || vatt <= 0 {
        Ok(None)
    } else {
        Ok(Some((v, vatt)))
    }
}
#[derive(Debug)]
pub struct StarLazyTryArgs {
    pub ps: *mut sift_abi::PgNode,
    pub x_u64: *mut sift_abi::PgNode,
    pub d: i32,
    pub budget: u64,
    pub unfiltered_fact_rows: f64,
    pub fact: *mut sift_abi::PgNode,
    pub cx: *mut sift_abi::PgNode,
    pub dim_u64: *mut sift_abi::PgNode,
    pub allow_cube_outer: bool,
}
pub fn star_lazy_try(
    StarLazyTryArgs {
        ps,
        x_u64,
        d,
        budget,
        unfiltered_fact_rows,
        fact,
        cx,
        dim_u64,
        allow_cube_outer,
    }: StarLazyTryArgs,
) -> Result<bool, SiftError> {
    unsafe {
        if ps.is_null() {
            return Ok(false);
        }
        let x = &*x_u64.cast::<CSiftAggExt>();
        let xd = &x.dim[d as usize];
        if xd.nkeys < 1 || (xd.nkeys as usize) > STAR_MAX_KEYS {
            return Ok(false);
        }
        let nk = xd.nkeys as usize;
        let lzcx = lazy_new_mcxt(cx, c"sift star lazy lookup")?;
        let old = crate::plan::host::pg::switch(lzcx);
        let lz = star_lazy::allocate(lzcx)?;
        let m1 = star_lazy::starlazy_spec_fields(lz)?;
        let _ = star_lazy::star_read_of(x_u64, budget, m1.2, i64::from(d))?;
        let mut kcls = [0u32; STAR_MAX_KEYS];
        let mut knat = [false; STAR_MAX_KEYS];
        for k in 0..nk {
            let ki = star_lazy::cell_flags(lz, k as u64)?;
            kcls[k] = ki as u8 as u32;
            knat[k] = ((ki >> 8) & 1) != 0;
        }
        let sh = &*m1.2.cast::<CSiftStarShape>();
        let skip_unsafe = star_lazy::lookup_skip_unsafe(ps, u64::from(xd.probed), fact)? != 0;
        if !lazy_try_eligible(LazyTryEligibleArgs {
            mode: xd.mode as u8,
            null_safe: xd.null_safe,
            nkeys: xd.nkeys,
            has_on: !x.on[d as usize].is_null(),
            guard_dims: xd.guard_dims,
            date_to_ts_mask: sh.date_to_ts_mask,
            dim_date_to_ts_mask: sh.dim_date_to_ts_mask,
            key_cls: &kcls[..nk],
            key_native: &knat[..nk],
            skip_unsafe,
        }) {
            let _ = crate::plan::host::pg::switch(old);
            let _ = crate::plan::host::pg::delete_context(lzcx)?;
            return Ok(false);
        }
        let pcx = lazy_new_mcxt(lzcx, c"sift star lazy probe")?;
        let estate = star_leaves::planstate_state(ps)?;
        let _ = star_lazy::set_planstate_state_fields(lz, lzcx, cx, pcx, ps, budget)?;
        let _ = star_lazy::set_starlazy_npay(lz, xd.npay as u64)?;
        let spec = &mut *m1.1.cast::<SiftRsLazySpecPrefix>();
        spec.nkeys = xd.nkeys;
        for k in 0..nk {
            spec.key_cls[k] = kcls[k] as u8;
        }
        let pay_att_p = star_lazy::starlazy_idx_col_fields(lz)?[0].cast::<i16>();
        let (mut ok, mut heap) = (false, ptr::null_mut::<sift_abi::PgNode>());
        if xd.probed {
            let (inner_v, outer_v, _) = s1_special_vars()?;
            let (inner16, outer16) = (inner_v & 0xffff, outer_v & 0xffff);
            let (pss, nodes) = collect_chain(ps, true)?;
            if let Some(ch) = classify_probed_chain(&nodes) {
                let join = pss[ch.join_idx];
                let limit_ps = pss[ch.limit_idx];
                let sort_ps = if ch.sort_idx >= 0 {
                    pss[ch.sort_idx as usize]
                } else {
                    ptr::null_mut::<sift_abi::PgNode>().cast()
                };
                let inner = pss[ch.scan_idx];
                let outer_j =
                    star_lazy::planstate_plan_fields(join)?.1 as usize as *mut sift_abi::PgNode;
                let veto = !allow_cube_outer
                    && !outer_j.is_null()
                    && star_lazy::outer_keeps_cubes(outer_j)? != 0;
                if !veto {
                    let sc2 = star_lazy::star_lazy_planstate_plan_fields(inner)?;
                    let srel = sc2.0 as u32;
                    heap = (sc2.2 as usize as *mut sift_abi::PgNode).cast();
                    let sc3 = star_lazy::star_lazy_planstate_plan_fields_1_3(inner)?;
                    let pix = sc3.0 as usize as *mut sift_abi::PgNode;
                    spec.dir = sc3.3 as u32 as i32;
                    let (iqo, pq) = if sc3.2 != 0
                        && star_lazy::planstate_plan_fields(inner)?.0 & 0xff == 2
                    {
                        let pq0 = star_leaves::planstate_plan_fields(inner)?;
                        (
                            star_lazy::star_lazy_rewrite_ios_expr(sc3.1, sc3.2)?.cast::<PgList>(),
                            star_lazy::star_lazy_rewrite_ios_expr(pq0, sc3.2)?,
                        )
                    } else {
                        (
                            sc3.1 as usize as *mut PgList,
                            sc3.2 as usize as *mut sift_abi::PgNode,
                        )
                    };
                    let nest_params =
                        star_lazy::star_lazy_planstate_plan_fields(join)?.1 as usize as *mut PgList;
                    let nnp = pg_fields::length(nest_params.cast_const()) as i64;
                    let (mut quals, mut mk) = (ptr::null_mut::<sift_abi::PgNode>(), 0u32);
                    for qi in 0..(pg_fields::length(iqo.cast_const()) as i64) {
                        let q = pg_fields::nth(iqo.cast_const(), qi).cast::<PgNode>();
                        let mut isk = false;
                        if pg_fields::tag(q.cast_const()) == TAG_OPEXPR {
                            let args = pg_fields::op_args(q.cast_const());
                            if pg_fields::length(args.cast_const()) == 2 {
                                let opno = pg_fields::operator(q.cast_const()) as u32;
                                for side in 0..2 {
                                    if isk {
                                        break;
                                    }
                                    let v = pg_fields::strip(
                                        (pg_fields::nth(args.cast_const(), side)).cast(),
                                    )
                                    .cast::<PgNode>();
                                    let prm = pg_fields::strip(
                                        (pg_fields::nth(args.cast_const(), 1 - side)).cast(),
                                    )
                                    .cast::<PgNode>();
                                    if prm.is_null()
                                        || pg_fields::tag(prm.cast_const()) != TAG_PARAM
                                        || v.is_null()
                                        || pg_fields::tag(v.cast_const()) != TAG_VAR
                                    {
                                        continue;
                                    }
                                    let pp = native_ast::param(prm.cast_const());
                                    if (pp & 0xff) != PARAM_EXEC {
                                        continue;
                                    }
                                    let pid = ((pp >> 8) & 0xffff) as i16 as i32;
                                    let vp = pg_fields::var_info(v.cast_const());
                                    let (vno, vatt) =
                                        ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
                                    let vt = pg_fields::var_type(v.cast_const()) as u32;
                                    if vno != srel
                                        || vatt <= 0
                                        || opno != star_lazy::type_cache(u64::from(vt))? as u32
                                    {
                                        continue;
                                    }
                                    let mut nlp_att = -1i16;
                                    for ni in 0..nnp {
                                        let nli = star_lazy::var_attno(pg_fields::nth(
                                            nest_params.cast_const(),
                                            ni,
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
                                        let kv = trace_var(ps, join, xd.kcol[k])?.cast::<PgNode>();
                                        if !kv.is_null() {
                                            let kvp = pg_fields::var_info(kv.cast_const());
                                            if (kvp & 0xffff) as u32 == outer16
                                                && ((kvp >> 16) & 0xffff) as i16 == nlp_att
                                            {
                                                spec.key_attnum[k] = vatt;
                                                spec.key_typid[k] =
                                                    native_ast::base_type(u32::from(vt))? as u32;
                                                spec.key_coll[k] =
                                                    pg_fields::var_collation(v.cast_const()) as u32;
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
                    let inner_j =
                        star_lazy::planstate_plan_fields(join)?.2 as usize as *mut sift_abi::PgNode;
                    for p in 0..(xd.npay as usize) {
                        if !ok {
                            break;
                        }
                        let v0 = trace_var(ps, join, xd.pcol[p])?.cast::<PgNode>();
                        if v0.is_null()
                            || (pg_fields::var_info(v0.cast_const()) & 0xffff) as u32 != inner16
                        {
                            ok = false;
                            break;
                        }
                        let v1 = trace_var(
                            inner_j,
                            inner,
                            ((pg_fields::var_info(v0.cast_const()) >> 16) & 0xffff) as i16,
                        )?;
                        if let Some((_, vatt)) = lazy_trace_var_att(inner, v1, srel)? {
                            *pay_att_p.add(p) = vatt;
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    quals = ast::concat(quals.cast(), ast::copy_list(pq)?)?.cast();
                    if ok && !sort_ps.is_null() {
                        ok = extract_tb(lz, spec, sort_ps, inner, srel, 0)?;
                    }
                    if ok {
                        let scix = star_leaves::relation_info(pix)? as u32;
                        ok = pick_ix(PickIxArgs {
                            lz,
                            spec,
                            heap: heap.cast(),
                            limit_ps,
                            iss_ps: inner,
                            srel,
                            scix,
                            pix,
                            fb: true,
                            wtb: !sort_ps.is_null(),
                            quals: quals.cast(),
                        })?;
                    }
                }
            }
        } else {
            let (pss, nodes) = collect_chain(ps, false)?;
            if let Some(ch) = classify_unprobed_chain(&nodes, xd.first_row) {
                let ups = if ch.uniq_idx >= 0 {
                    pss[ch.uniq_idx as usize]
                } else {
                    ptr::null_mut::<sift_abi::PgNode>().cast()
                };
                let sps = if ch.sort_idx >= 0 {
                    pss[ch.sort_idx as usize]
                } else {
                    ptr::null_mut::<sift_abi::PgNode>().cast()
                };
                let cur = pss[ch.scan_idx];
                let sc2 = star_lazy::star_lazy_planstate_plan_fields(cur)?;
                let srel = sc2.0 as u32;
                heap = (sc2.2 as usize as *mut sift_abi::PgNode).cast();
                if !heap.is_null() {
                    let hsz = star_lazy::heap_size(heap.cast())?;
                    ok = lazy_heap_size_ok(f64::from_bits(hsz.1), hsz.0 as u32);
                }
                for k in 0..nk {
                    if !ok {
                        break;
                    }
                    let traced = trace_var(ps, cur, xd.kcol[k])?;
                    let Some((v, vatt)) = lazy_trace_var_att(cur, traced, srel)? else {
                        ok = false;
                        break;
                    };
                    let bt =
                        native_ast::base_type((pg_fields::var_type(v.cast_const())) as u32)? as u32;
                    if !lazy_key_type_ok(bt) {
                        ok = false;
                    } else {
                        spec.key_attnum[k] = vatt;
                        spec.key_typid[k] = bt;
                        spec.key_coll[k] = pg_fields::var_collation(v.cast_const()) as u32;
                    }
                }
                for p in 0..(xd.npay as usize) {
                    if !ok {
                        break;
                    }
                    let traced = trace_var(ps, cur, xd.pcol[p])?;
                    if let Some((_, vatt)) = lazy_trace_var_att(cur, traced, srel)? {
                        *pay_att_p.add(p) = vatt;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok && !ups.is_null() {
                    let ui = star_lazy::star_lazy_planstate_plan_fields_1_6(ups)?;
                    if ui.0 as i32 != xd.nkeys || !cols_match(spec, ups, cur, srel, ui.1, xd.nkeys)?
                    {
                        ok = false;
                    }
                }
                if ok && !sps.is_null() {
                    let si = star_lazy::star_lazy_planstate_plan_fields_1_4(sps)?;
                    ok = (si.0 as i32) >= xd.nkeys
                        && cols_match(spec, sps, cur, srel, si.1, xd.nkeys)?
                        && extract_tb(lz, spec, sps, cur, srel, xd.nkeys)?;
                }
                if ok {
                    let cur_tag = star_lazy::planstate_plan_fields(cur)?.0 & 0xff;
                    let sc3 = star_lazy::star_lazy_planstate_plan_fields_1_3(cur)?;
                    let mut quals =
                        ast::copy_list(star_leaves::planstate_plan_fields(cur)? as usize
                            as *mut sift_abi::PgNode)?;
                    let mut scix = 0u32;
                    if cur_tag == 1 {
                        quals = ast::concat(
                            quals,
                            ast::copy_list(sc3.1 as usize as *mut sift_abi::PgNode)?,
                        )?;
                        scix = star_leaves::relation_info(sc3.0 as usize as *mut sift_abi::PgNode)?
                            as u32;
                    } else if cur_tag == 2 {
                        quals =
                            star_lazy::star_lazy_rewrite_ios_expr((quals) as usize as u64, sc3.2)?;
                        quals = ast::concat(
                            quals,
                            star_lazy::star_lazy_rewrite_ios_expr(sc3.1, sc3.2)?,
                        )?;
                        scix = star_leaves::relation_info(sc3.0 as usize as *mut sift_abi::PgNode)?
                            as u32;
                    } else if cur_tag == 4 {
                        quals = ast::concat(
                            quals,
                            ast::copy_list(sc3.1 as usize as *mut sift_abi::PgNode)?,
                        )?;
                        if sc3.3 != 0 {
                            scix = star_leaves::relation_info(
                                sc3.3 as usize as *mut sift_abi::PgNode,
                            )? as u32;
                        }
                    }
                    if !ups.is_null() && sps.is_null() {
                        if sc3.0 == 0 {
                            ok = false;
                        } else {
                            spec.dir = sc3.3 as u32 as i32;
                            ok = pick_ix(PickIxArgs {
                                lz,
                                spec,
                                heap: heap.cast(),
                                limit_ps: ptr::null_mut(),
                                iss_ps: ptr::null_mut(),
                                srel,
                                scix,
                                pix: sc3.0 as usize as *mut sift_abi::PgNode,
                                fb: false,
                                wtb: false,
                                quals: quals.cast(),
                            })?;
                        }
                    } else {
                        let wtb = spec.ntb > 0;
                        ok = pick_ix(PickIxArgs {
                            lz,
                            spec,
                            heap: heap.cast(),
                            limit_ps: ptr::null_mut(),
                            iss_ps: ptr::null_mut(),
                            srel,
                            scix,
                            pix: ptr::null_mut(),
                            fb: true,
                            wtb,
                            quals: quals.cast(),
                        })?;
                    }
                }
            }
        }
        let reltuples = if !heap.is_null() {
            f64::from_bits(star_lazy::heap_size(heap.cast())?.1)
        } else {
            0.0
        };
        if !ok || !lazy_fact_ratio_ok(unfiltered_fact_rows, reltuples) {
            let _ = crate::plan::host::pg::switch(old);
            let _ = star_lazy::close(lz)?;
            return Ok(false);
        }
        let ix_rel = star_lazy::lazy_probe_state(lz)?[2];
        spec.heap_relid = star_leaves::relation_info(heap.cast())? as u32;
        spec.index_relid = star_leaves::relation_info(ix_rel)? as u32;
        let idx_col_p = star_lazy::starlazy_idx_col_fields(lz)?[1].cast::<i16>();
        let lc = (spec.nconst + spec.nkeys - 1) as usize;
        let indopt =
            *opt_slice(star_lazy::index_shape(ix_rel)?.2.cast::<i16>(), lc + 1).get_unchecked(lc);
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
        let c2k_p = star_lazy::starlazy_col_to_key_fields(lz)?.1 as usize as *mut u8;
        opt_slice_mut(c2k_p, nk).copy_from_slice(&col_to_key[..nk]);
        if ok_r {
            let kt = spec.key_typid[lk];
            let ge = star_lazy::btree_strategy_function(
                ix_rel,
                lc as u64,
                u64::from(kt),
                BT_GE_STRATEGY,
            )?;
            let le = star_lazy::btree_strategy_function(
                ix_rel,
                lc as u64,
                u64::from(kt),
                BT_LE_STRATEGY,
            )?;
            if ge != 0 && le != 0 {
                let _ = star_lazy::set_starlazy_can_range_fields(lz, ge, le)?;
            }
        }
        lazy_shared_bind(lz, estate, heap, budget)?;
        let sh_ptr = star_lazy::initialize(lz, ps, u64::from(xd.probed))?;
        let _ = crate::plan::host::pg::switch(cx);
        {
            let dim = &mut *dim_u64.cast::<CSiftStarDim>();
            sift_star_dim_init(dim, sh_ptr.cast());
            dim.dense = false;
            dim.unique_keys = true;
            dim.finished = true;
            dim.lazy = lz.cast();
        }
        let _ = crate::plan::host::pg::switch(old);
        Ok(true)
    }
}
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_lazy_close(lz: *mut c_void) {
    if !lz.is_null() {
        unsafe {
            s1_pg_call((), || {
                let _ = star_lazy::close(lz.cast())?;
                Ok(())
            })
        };
    }
}
#[cfg(feature = "host-pg")]
pub unsafe fn sift_star_lazy_same(a: *const sift_abi::PgNode, b: *const sift_abi::PgNode) -> bool {
    if a.is_null() || b.is_null() {
        return a == b;
    }
    unsafe {
        s1_pg_call(false, || {
            let sa = star_lazy::starlazy_spec_fields(a.cast_mut())?
                .1
                .cast::<SiftRsLazySpecPrefix>();
            let sb = star_lazy::starlazy_spec_fields(b.cast_mut())?
                .1
                .cast::<SiftRsLazySpecPrefix>();
            lazy_spec_eq(sa, sb, false)
        })
    }
}
#[cfg(feature = "host-pg")]
pub unsafe fn sift_star_lazy_same_pay(
    a: *const sift_abi::PgNode,
    pa: c_int,
    b: *const sift_abi::PgNode,
    pb: c_int,
) -> bool {
    if a.is_null() || b.is_null() {
        return false;
    }
    unsafe {
        s1_pg_call(false, || {
            let (au, bu) = (a.cast_mut(), b.cast_mut());
            let na = (star_lazy::starlazy_col_to_key_fields(au)?.0 & 0xffff_ffff) as i32;
            let nb = (star_lazy::starlazy_col_to_key_fields(bu)?.0 & 0xffff_ffff) as i32;
            let aa = if pa >= 0 && pa < na {
                *star_lazy::starlazy_idx_col_fields(au)?[0]
                    .cast::<i16>()
                    .add(pa as usize)
            } else {
                0
            };
            let ab = if pb >= 0 && pb < nb {
                *star_lazy::starlazy_idx_col_fields(bu)?[0]
                    .cast::<i16>()
                    .add(pb as usize)
            } else {
                0
            };
            Ok(lazy_same_pay(na, pa, aa, nb, pb, ab))
        })
    }
}
