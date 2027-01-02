use crate::hooks::{
    cachebudget_evict_sift_cache_limit_bytes as sift_cache_limit_bytes,
    cachebudget_ops_sift_cache_delete_context as sift_cache_delete_context, pg_children_iter, pg_fields,
};
use crate::pg::planner_node;
use crate::plan::common::StoredHandle;
use crate::plan::dim::cache::{SiftDimTry, dimcache_journal_try, dimcache_unstable};
use crate::plan::dim::keyed::{KeyedExec, RsKeyedDim, shm_attach, shm_epochs};
use crate::plan::dim::keyed_driver::CShmKeyedScopeKey;
use crate::plan::dim::keyed_driver::run::{
    keyed_close_run, keyed_fallback_open_run, keyed_next_run, keyed_shm_open_run,
};
use crate::plan::node::ca::{self, Request};
use crate::plan::node::snapshot;
use crate::plan::node::{INT8OID, SIFT_FIB64, pg_gucs, pg_mcxt_create};
use core::ffi::{CStr, c_char};
use core::ptr::{self, NonNull};
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_agg_vexpr::dim_cache_keyed::{RelLoc, ScopeAttrDesc, build_scope_key, is_custom_type_oid};
use sift_host::SiftError;
use sift_pg_base::hash::hash_bytes_seeded;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg::PlanState;
fn custom_type_walk(node: Option<NonNull<sift_abi::PgNode>>) -> Result<bool, SiftError> {
    let Some(node) = node else { return Ok(false) };
    let mut stack = vec![node.as_ptr()];
    while let Some(cur) = stack.pop() {
        if cur.is_null() {
            continue;
        }
        let tag = pg_fields::tag(planner_node(&cur.cast())) as u32;
        let is_extra = if tag == 99 {
            let ea = snapshot::expression(cur)?;
            (ea.case_or_array, ea.case_when)
        } else {
            (false, false)
        };
        if !matches!(tag, 1..=11 | 19 | 38 | 42) && !is_extra.0 {
            return Ok(true);
        }
        if !matches!(tag, 19 | 38) && !is_extra.1 {
            let typid = native_ast::expr_type(cur as *const _)? as u32;
            if is_custom_type_oid(typid) {
                return Ok(true);
            }
        }
        for ch in pg_children_iter(cur as usize as u64, 0, 0, false)? {
            stack.push(crate::pg::node_ptr(ch));
        }
    }
    Ok(false)
}
fn heap_btree_meta(
    heap: PgRef<'_, HostRel>,
    btree: PgRef<'_, HostRel>,
) -> Result<(ca::Predicate, CRelFileLocator, CRelFileLocator), SiftError> {
    let (mut loc_h, mut loc_b) = (CRelFileLocator::default(), CRelFileLocator::default());
    let ha = ca::Predicate {
        oid0: 2,
        arg0: heap.as_ptr().cast(),
        arg1: btree.as_ptr().cast(),
        arg4: (&raw mut loc_h).cast(),
        arg5: (&raw mut loc_b).cast(),
        ..Default::default()
    }
    .run()?;
    Ok((ha, loc_h, loc_b))
}
fn keyed_is_type_sensitive(inner: PgRef<'_, PlanState>, ha: &ca::Predicate) -> Result<bool, SiftError> {
    let ia = snapshot::plan_state(inner.as_ptr().cast(), false)?;
    let sa = snapshot::plan_state(ia.outer, false)?;
    let scan_plan = sa.plan;
    let (natts, desc, pred) = (ha.index0, ha.arg3, ha.arg2);
    for i in 0..natts {
        let aa = ca::Attr { oid0: 3, index0: i, arg0: desc, ..Default::default() }.run()?;
        if !aa.flag1 && is_custom_type_oid(aa.oid1) {
            return Ok(true);
        }
    }
    let p0 = snapshot::plan_tree(scan_plan, ptr::null_mut())?;
    if custom_type_walk(NonNull::new(p0.targets))?
        || custom_type_walk(NonNull::new(p0.quals))?
        || custom_type_walk(NonNull::new(pred))?
    {
        return Ok(true);
    }
    let p1 = snapshot::plan_details(scan_plan)?;
    if !p1.ordering.is_null() {
        Ok(custom_type_walk(NonNull::new(p1.expressions))?
            || custom_type_walk(NonNull::new(p1.secondary))?
            || custom_type_walk(NonNull::new(p1.keys))?
            || custom_type_walk(NonNull::new(p1.ordering))?)
    } else if p1.index_id != 0 {
        Ok(custom_type_walk(NonNull::new(p1.expressions))? || custom_type_walk(NonNull::new(p1.keys))?)
    } else {
        Ok(true)
    }
}
fn keyed_shape<'a>(
    mut state: PgRef<'a, PlanState>,
    wrappers: &mut Vec<PgRef<'a, PlanState>>,
) -> Result<Option<(PgRef<'a, PlanState>, PgRef<'a, PlanState>, PgRef<'a, HostRel>, PgRef<'a, HostRel>)>, SiftError> {
    let (a, inner) = loop {
        let ps = state.as_ptr().cast();
        let b = snapshot::scan_state(ps, ptr::null_mut())?;
        if b.kind == 3 && b.simple {
            if b.returns_set {
                return Ok(None);
            }
            wrappers.push(state);
        } else if b.kind != 8 || !b.simple {
            return Ok(None);
        }
        // SAFETY: the projection child and nested loop inner are owned by this executor tree.
        unsafe {
            if b.kind == 8 {
                let a = snapshot::plan_state(ps, false)?;
                let Some(inner) = PgRef::<PlanState>::from_raw(a.inner.cast()) else { return Ok(None) };
                break (a, inner);
            }
            let Some(child) = PgRef::from_raw(b.child_or_index.cast()) else { return Ok(None) };
            state = child;
        }
    };
    wrappers.reverse();
    let nl_plan = a.plan;
    let oa = snapshot::plan_state(a.outer, false)?;
    let mut outer_plan = oa.plan;
    loop {
        let op0 = snapshot::plan_tree(outer_plan, ptr::null_mut())?;
        if op0.sort_or_gather {
            outer_plan = op0.left;
        } else {
            break;
        }
    }
    let nlp = snapshot::plan_details(nl_plan)?;
    let op1 = snapshot::plan_details(outer_plan)?;
    let ib = snapshot::scan_state(inner.as_ptr().cast(), ptr::null_mut())?;
    if (nlp.option != 0 && nlp.option != 1)
        || !nlp.expressions.is_null()
        || nlp.secondary.is_null()
        || !op1.aggregate
        || ib.kind != 9
        || !ib.simple
    {
        return Ok(None);
    }
    let ia = snapshot::plan_state(inner.as_ptr().cast(), false)?;
    let lim1 = snapshot::plan_details(ia.plan)?;
    let lim_count = lim1.expressions;
    let lim_offset = lim1.secondary;
    if lim1.option != 0 || !lim_offset.is_null() || lim_count.is_null() {
        return Ok(None);
    }
    if pg_fields::tag(planner_node(&lim_count.cast())) != 2 {
        return Ok(None);
    }
    let cpack = pg_fields::const_info(planner_node(&lim_count.cast()));
    let ctype = (cpack & 0xffff_ffff) as u32;
    let cnull = (cpack >> 32) != 0;
    let cv = snapshot::expression(lim_count)?;
    if cnull || ctype != INT8OID || cv.value != 1 {
        return Ok(None);
    }
    let scan_ps = ia.outer;
    let sa = snapshot::plan_state(scan_ps, false)?;
    let sb = snapshot::scan_state(scan_ps, ptr::null_mut())?;
    if sa.has_subplans || sb.parallel || sb.kind != 10 {
        return Ok(None);
    }
    let mut params_bms = std::collections::BTreeSet::new();
    // SAFETY: the nested-loop params, pruning set, and index scan relations stay live for the executor lifetime.
    unsafe {
        for p in sift_pg_base::pg::borrow::PgListRef::<sift_pg_sys::pg::Node>::from_raw(nlp.secondary.cast())
            .of::<sift_pg_sys::pg::NestLoopParam>()
        {
            let paramno = p.paramno();
            let vpacked = pg_fields::var_info(p.paramval());
            let varno = (vpacked & 0xffff) as i32;
            let varattno = ((vpacked >> 16) & 0xffff) as i16;
            if (varno != 65534 && varno != 65001) || varattno <= 0 {
                return Ok(None);
            }
            params_bms.insert(paramno as u32);
        }
        let ip0 = snapshot::plan_tree(ia.plan, ptr::null_mut())?;
        let subset = sift_pg_base::pg::borrow::PgSet::from_raw(ip0.pruning_or_params.cast())
            .iter()
            .all(|id| params_bms.contains(&id));
        if !subset {
            return Ok(None);
        }
        let (Some(heap), Some(btree)) =
            (PgRef::from_raw(sb.relation.cast()), PgRef::from_raw(sb.child_or_index.cast()))
        else {
            return Ok(None);
        };
        let (ha, _, _) = heap_btree_meta(heap, btree)?;
        if !ha.flag0 || dimcache_unstable(PgRef::from_raw(ha.arg2.cast()))? {
            return Ok(None);
        }
        Ok(Some((state, inner, heap, btree)))
    }
}
fn keyed_open_inner<'a>(ps: PgRef<'a, PlanState>, k: &mut RsKeyedDim<'a>) -> Result<bool, SiftError> {
    let psa = snapshot::plan_state(ps.as_ptr().cast(), false)?;
    if psa.snapshot.is_null() {
        return Ok(false);
    }
    let mut wrappers = Vec::new();
    let Some((loop_ps, inner, heap, btree)) = keyed_shape(ps, &mut wrappers)? else {
        return Ok(false);
    };
    // SAFETY: snapshot, open relation, scan identity, slots, and scratch context stay live for this keyed read.
    unsafe {
        let (Some(snap), Some(heap_ref)) = (psa.snapshot.cast::<sift_abi::HostSnap>().as_ref(), heap.as_ptr().as_ref())
        else {
            return Ok(false);
        };
        if !dimcache_journal_try(&mut k.t, heap_ref, snap)? {
            return Ok(false);
        }
        let state = snapshot::plan_state(loop_ps.as_ptr().cast(), false)?;
        let params = snapshot::plan_details(state.plan)?.secondary;
        let ia = snapshot::plan_state(inner.as_ptr().cast(), false)?;
        let scan_ps = ia.outer;
        let id_a = snapshot::scan_state(scan_ps, params)?;
        if id_a.identity.is_null() {
            return Ok(false);
        }
        let sig = CStr::from_ptr(id_a.identity.cast::<c_char>()).to_string_lossy().into_owned();
        let (ha, loc_h, loc_b) = heap_btree_meta(heap, btree)?;
        if shm_attach(true)?
            && let Some((se, st)) = shm_epochs()
        {
            k.t.type_sensitive = keyed_is_type_sensitive(inner, &ha)?;
            let natts = ha.index0.max(0) as usize;
            let desc = ha.arg3;
            let mut attrs = Vec::with_capacity(natts);
            for i in 0..natts {
                let aa = ca::Attr { oid0: 3, index0: i as i32, arg0: desc, ..Default::default() }.run()?;
                attrs.push(ScopeAttrDesc {
                    atttypid: aa.oid1,
                    atttypmod: aa.index1,
                    attcollation: aa.oid2,
                    attnotnull: aa.flag0,
                    attisdropped: aa.flag1,
                    atthasdef: aa.flag2,
                    atthasmissing: aa.flag3,
                    attgenerated: aa.oid3 as u8,
                    attidentity: aa.oid4 as u8,
                });
            }
            let h1 = hash_bytes_seeded(sig.as_bytes(), 0);
            let h2 = hash_bytes_seeded(sig.as_bytes(), SIFT_FIB64);
            let (skey, set) = build_scope_key(sift_agg_vexpr::dim_cache_keyed::BuildScopeKeyArgs {
                h1,
                h2,
                natts: ha.index0,
                tdtypeid: ha.oid1,
                tdtypmod: ha.index1,
                num_defval: ha.oid2,
                attrs: &attrs,
                heap_loc: RelLoc { spc_oid: loc_h.spc_oid, db_oid: loc_h.db_oid, rel_number: loc_h.rel_number },
                btree_loc: RelLoc { spc_oid: loc_b.spc_oid, db_oid: loc_b.db_oid, rel_number: loc_b.rel_number },
                index_loc: RelLoc {
                    spc_oid: k.t.index_loc.spc_oid,
                    db_oid: k.t.index_loc.db_oid,
                    rel_number: k.t.index_loc.rel_number,
                },
            });
            k.shm_expr_epoch = se;
            k.shm_type_epoch = st;
            let c_skey: CShmKeyedScopeKey = skey.into();
            let limit = sift_cache_limit_bytes();
            let Some((generation, stamp, lcache)) =
                keyed_shm_open_run(k, set, &c_skey, se, st, k.t.type_sensitive, limit)?
            else {
                return Ok(false);
            };
            k.shm_gen = generation;
            k.shm_stamp = stamp;
            k.local_cache = Some(lcache);
            k.shm_active = true;
        } else {
            k.t.key = format!("{}:{}:{}:{}", sig, loc_b.spc_oid, loc_b.db_oid, loc_b.rel_number);
            if !keyed_fallback_open_run(k)? {
                return Ok(false);
            }
        }
        let (mut key, mut hit) = (ptr::null_mut(), ptr::null_mut());
        let scratch = pg_mcxt_create(
            5,
            (k.t.mcx.borrow().as_ptr()).cast::<sift_abi::HostMemCtx>().as_ref(),
            c"sift keyed dimension tuple",
        )?
        .as_ptr();
        sift_pg_base::host_result!(super::keyed::sift_keyed_slots(
            params.cast(),
            inner.as_ptr().cast(),
            &mut key,
            &mut hit
        ))?;
        let (Some(key_slot), Some(hit_slot), Some(scratch)) =
            (PgRef::from_raw(key.cast()), PgRef::from_raw(hit.cast()), PgRef::from_raw(scratch))
        else {
            return Err(SiftError::invariant("incomplete keyed executor state"));
        };
        k.exec = Some(KeyedExec { loop_ps, wrappers, inner, scratch, key_slot, hit_slot });
    }
    Ok(true)
}
pub(crate) fn dimcache_keyed_open<'a>(
    ps: Option<PgRef<'a, PlanState>>,
    parent: Option<PgRef<'a, sift_abi::HostMemCtx>>,
) -> Result<Option<NonNull<RsKeyedDim<'a>>>, SiftError> {
    unsafe {
        let gucs = pg_gucs()?;
        if !gucs.flag1 || sift_cache_limit_bytes() == 0 {
            return Ok(None);
        }
        let Some(ps) = ps else {
            return Ok(None);
        };
        let b = snapshot::scan_state(ps.as_ptr().cast(), ptr::null_mut())?;
        if (b.kind != 3 && b.kind != 8) || b.recheck_or_backward {
            return Ok(None);
        }
        let cx = pg_mcxt_create(
            5,
            (parent.map_or(ptr::null_mut(), PgRef::as_ptr)).cast::<sift_abi::HostMemCtx>().as_ref(),
            c"sift keyed dimension read",
        )?
        .as_ptr();
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let mut t = SiftDimTry::new(Some(sift_pg_base::pg::McxtRef::from_raw(cx)), None);
        t.type_sensitive = true;
        let (k, _) = sift_pg_base::pg::mcxt::pg_own_box(
            cx,
            RsKeyedDim {
                t,
                exec: None,
                ent: None,
                pin: None,
                local_cache: None,
                shm_gen: 0,
                shm_expr_epoch: 0,
                shm_type_epoch: 0,
                shm_stamp: core::default::Default::default(),
                shm_active: false,
                dirty: core::cell::Cell::new(false),
            },
        )?;
        let open_res = keyed_open_inner(ps, &mut *k);
        drop(_old_mcxt);
        match open_res {
            Ok(true) => Ok(NonNull::new(k)),
            Ok(false) => {
                sift_cache_delete_context(cx);
                Ok(None)
            }
            Err(e) => {
                sift_cache_delete_context(cx);
                Err(e)
            }
        }
    }
}
pub(crate) fn keyed_next(k: &mut RsKeyedDim<'_>) -> Result<Option<NonNull<sift_abi::HostSlot>>, SiftError> {
    let mut cache = k.local_cache.take();
    let result = keyed_next_run(k, cache.as_deref_mut());
    k.local_cache = cache;
    result
}
pub(crate) fn dimcache_keyed_close(mut k_ptr: NonNull<RsKeyedDim<'_>>) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `k_ptr` is a live `RsKeyedDim` being closed.
    unsafe {
        let k = k_ptr.as_mut();
        let mcx = k.t.mcx.borrow().as_ptr();
        let exec = k.executor()?;
        crate::plan::host::pg::drop_slot(exec.hit_slot.as_ptr().cast())?;
        crate::plan::host::pg::drop_slot(exec.key_slot.as_ptr().cast())?;
        keyed_close_run(k)?;
        sift_cache_delete_context(mcx);
        Ok(())
    }
}
