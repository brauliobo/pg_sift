use crate::c::sift_host_hash_bytes_ext;
use crate::hooks::pg_children_iter;
use crate::hooks::pg_fields;
use crate::hooks::{
    caches_sift_cache_delete_context as sift_cache_delete_context,
    caches_sift_cache_limit_bytes as sift_cache_limit_bytes,
};
use crate::plan::dim::cache::{SiftDimTry, dimcache_journal_try, dimcache_unstable};
use crate::plan::dim::keyed::{
    RsKeyedDim, drop_rs_keyed_dim, drop_slot, nestloop_params, shm_attach, shm_epochs,
};
use crate::plan::dim::keyed_driver::CShmKeyedScopeKey;
use crate::plan::dim::keyed_driver::run::{
    keyed_close_run, keyed_fallback_open_run, keyed_next_run, keyed_shm_open_run,
};
use crate::plan::node::ca::{self, Request};
use crate::plan::node::snapshot;
use crate::plan::node::{
    INT8OID, SIFT_FIB64, own_in_cx, pg_bms_add, pg_bms_free, pg_bms_subset, pg_gucs, pg_list_len,
    pg_list_nth, pg_mcxt_create, rs_out, rs_void,
};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::{CRelFileLocator, CSiftConnStamp};
use sift_agg_vexpr::dim_cache_keyed::{RelLoc, ScopeAttrDesc, build_scope_key, is_custom_type_oid};
use sift_host::SiftError;
use sift_pg_agg_abi::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;
use sift_pg_core::sys::crt::host_cb as native_ast;
fn custom_type_walk(node: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    let mut stack = vec![node.cast_mut()];
    while let Some(cur) = stack.pop() {
        if cur.is_null() {
            continue;
        }
        let tag = pg_fields::tag(cur as *const _) as u32;
        let is_extra = if tag == 99 {
            let ea = snapshot::expression(cur as usize as *mut sift_abi::PgNode)?;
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
            stack.push(ch as usize as *mut sift_abi::PgNode);
        }
    }
    Ok(false)
}
fn heap_btree_meta(
    heap: *mut HostRel,
    btree: *mut sift_abi::PgNode,
) -> Result<ca::Predicate, SiftError> {
    let (mut loc_h, mut loc_b) = (CRelFileLocator::default(), CRelFileLocator::default());
    let mut ha = ca::Predicate::default();
    ha.oid0 = 2;
    ha.arg0 = heap.cast();
    ha.arg1 = btree;
    ha.arg4 = (&raw mut loc_h).cast();
    ha.arg5 = (&raw mut loc_b).cast();
    ha.execute()?;
    Ok(ha)
}
fn keyed_is_type_sensitive(
    inner: *mut sift_abi::PgNode,
    heap: *mut HostRel,
    btree: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let ia = snapshot::plan_state(inner, false)?;
    let scan_ps = ia.outer;
    let sa = snapshot::plan_state(scan_ps, false)?;
    let scan_plan = sa.plan;
    let ha = heap_btree_meta(heap, btree)?;
    let (natts, desc, pred) = (ha.index0, ha.arg3, ha.arg2);
    for i in 0..natts {
        let aa = ca::Attr {
            oid0: 3,
            index0: i,
            arg0: desc,
            ..Default::default()
        }
        .run()?;
        if !aa.flag1 && is_custom_type_oid(aa.oid1) {
            return Ok(true);
        }
    }
    let p0 = snapshot::plan_tree(scan_plan, ptr::null_mut())?;
    if custom_type_walk(p0.targets)? || custom_type_walk(p0.quals)? || custom_type_walk(pred)? {
        return Ok(true);
    }
    let p1 = snapshot::plan_details(scan_plan)?;
    if !p1.ordering.is_null() {
        Ok(custom_type_walk(p1.expressions)?
            || custom_type_walk(p1.secondary)?
            || custom_type_walk(p1.keys)?
            || custom_type_walk(p1.ordering)?)
    } else if p1.index_id != 0 {
        Ok(custom_type_walk(p1.expressions)? || custom_type_walk(p1.keys)?)
    } else {
        Ok(true)
    }
}
fn keyed_shape(
    mut ps: *mut sift_abi::PgNode,
    k: &mut RsKeyedDim,
) -> Result<Option<(*mut sift_abi::PgNode, *mut sift_abi::PgNode)>, SiftError> {
    loop {
        let b = snapshot::scan_state(ps, ptr::null_mut())?;
        if b.kind == 3 && b.simple {
            if b.returns_set {
                return Ok(None);
            }
            k.wrappers.insert(0, ps);
            ps = b.child_or_index;
        } else {
            break;
        }
    }
    let a = snapshot::plan_state(ps, false)?;
    let b = snapshot::scan_state(ps, ptr::null_mut())?;
    if b.kind != 8 || !b.simple {
        return Ok(None);
    }
    k.loop_ps = ps;
    k.inner = a.inner;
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
    let ib = snapshot::scan_state(k.inner, ptr::null_mut())?;
    if (nlp.option != 0 && nlp.option != 1)
        || !nlp.expressions.is_null()
        || nlp.secondary.is_null()
        || !op1.aggregate
        || ib.kind != 9
        || !ib.simple
    {
        return Ok(None);
    }
    let ia = snapshot::plan_state(k.inner, false)?;
    let lim1 = snapshot::plan_details(ia.plan)?;
    let lim_count = lim1.expressions;
    let lim_offset = lim1.secondary;
    if lim1.option != 0 || !lim_offset.is_null() || lim_count.is_null() {
        return Ok(None);
    }
    if pg_fields::tag(lim_count as *const _) != 2 {
        return Ok(None);
    }
    let cpack = pg_fields::const_info(lim_count as *const _);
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
    let mut params_bms = ptr::null_mut();
    let np = pg_list_len(nlp.secondary.cast())?;
    for i in 0..np {
        let p = pg_list_nth(nlp.secondary.cast(), i)?;
        let (paramno, var) = crate::plan::node::nlp_param(p)?;
        let vpacked = pg_fields::var_info(var as *const _);
        let varno = (vpacked & 0xffff) as i32;
        let varattno = ((vpacked >> 16) & 0xffff) as i16;
        if (varno != 65534 && varno != 65001) || varattno <= 0 {
            pg_bms_free(params_bms)?;
            return Ok(None);
        }
        params_bms = pg_bms_add(params_bms, paramno)?.cast();
    }
    let ip0 = snapshot::plan_tree(ia.plan, ptr::null_mut())?;
    let subset = pg_bms_subset(ip0.pruning_or_params, params_bms)?;
    pg_bms_free(params_bms)?;
    if !subset {
        return Ok(None);
    }
    let heap = sb.relation;
    let btree = sb.child_or_index;
    let ha = heap_btree_meta(heap.cast(), btree)?;
    if !ha.flag0 || dimcache_unstable(ha.arg2)? {
        return Ok(None);
    }
    Ok(Some((heap, btree)))
}
fn keyed_open_inner(ps: *mut sift_abi::PgNode, k: &mut RsKeyedDim) -> Result<bool, SiftError> {
    unsafe {
        let psa = snapshot::plan_state(ps, false)?;
        let snap = psa.snapshot;
        let Some((heap, btree)) = keyed_shape(ps, k)? else {
            return Ok(false);
        };
        if !dimcache_journal_try(&mut k.t, heap.cast(), snap.cast())? {
            return Ok(false);
        }
        let params = nestloop_params(k.loop_ps)?;
        let ia = snapshot::plan_state(k.inner, false)?;
        let scan_ps = ia.outer;
        let id_a = snapshot::scan_state(scan_ps, params)?;
        if id_a.identity.is_null() {
            return Ok(false);
        }
        let sig = CStr::from_ptr(id_a.identity.cast::<c_char>())
            .to_string_lossy()
            .into_owned();
        let (mut loc_h, mut loc_b) = (CRelFileLocator::default(), CRelFileLocator::default());
        let mut ha = ca::Predicate::default();
        ha.oid0 = 2;
        ha.arg0 = heap;
        ha.arg1 = btree;
        ha.arg4 = (&raw mut loc_h).cast();
        ha.arg5 = (&raw mut loc_b).cast();
        ha.execute()?;
        if shm_attach(true)?
            && let Some((se, st)) = shm_epochs()
        {
            k.t.type_sensitive = keyed_is_type_sensitive(k.inner, heap.cast(), btree)?;
            let natts = ha.index0.max(0) as usize;
            let desc = ha.arg3;
            let mut attrs = Vec::with_capacity(natts);
            for i in 0..natts {
                let aa = ca::Attr {
                    oid0: 3,
                    index0: i as i32,
                    arg0: desc,
                    ..Default::default()
                }
                .run()?;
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
            let h1 = sift_host_hash_bytes_ext(sig.as_ptr(), sig.len(), 0);
            let h2 = sift_host_hash_bytes_ext(sig.as_ptr(), sig.len(), SIFT_FIB64);
            let (skey, set) = build_scope_key(sift_agg_vexpr::dim_cache_keyed::BuildScopeKeyArgs {
                h1,
                h2,
                natts: ha.index0,
                tdtypeid: ha.oid1,
                tdtypmod: ha.index1,
                num_defval: ha.oid2,
                attrs: &attrs,
                heap_loc: RelLoc {
                    spc_oid: loc_h.spc_oid,
                    db_oid: loc_h.db_oid,
                    rel_number: loc_h.rel_number,
                },
                btree_loc: RelLoc {
                    spc_oid: loc_b.spc_oid,
                    db_oid: loc_b.db_oid,
                    rel_number: loc_b.rel_number,
                },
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
            let (mut generation, mut stamp) = (0u64, CSiftConnStamp::default());
            let mut lcache = ptr::null_mut();
            let ok =
                keyed_shm_open_run(crate::plan::dim::keyed_driver::run::KeyedShmOpenRunArgs {
                    k: ptr::from_mut(k).cast(),
                    set,
                    sk: &c_skey,
                    cur_expr: se,
                    cur_type: st,
                    type_sensitive: k.t.type_sensitive,
                    limit_bytes: limit,
                    g_out: &mut generation,
                    st_out: &mut stamp,
                    c_out: &mut lcache,
                })?;
            if !ok {
                return Ok(false);
            }
            k.shm_gen = generation;
            k.shm_stamp = stamp;
            k.local_cache = lcache;
            k.shm_active = true;
        } else {
            k.t.key = format!(
                "{}:{}:{}:{}",
                sig, loc_b.spc_oid, loc_b.db_oid, loc_b.rel_number
            );
            if !keyed_fallback_open_run(ptr::from_mut(k).cast())? {
                return Ok(false);
            }
        }
        k.scratch = pg_mcxt_create(5, k.t.mcx, c"sift keyed dimension tuple")?;
        sift_pg_base::host_result!(super::keyed::sift_keyed_slots(
            params.cast(),
            k.inner.cast(),
            (&raw mut k.key_slot).cast(),
            (&raw mut k.hit_slot).cast()
        ))?;
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_dimcache_keyed_open(
    ps: *mut c_void,
    parent: *mut sift_abi::HostMemCtx,
) -> *mut RsKeyedDim {
    rs_out(|| {
        let gucs = pg_gucs()?;
        if !gucs.flag1 || unsafe { sift_cache_limit_bytes() } == 0 {
            return Ok(ptr::null_mut());
        }
        let b = snapshot::scan_state(ps.cast(), ptr::null_mut())?;
        if (b.kind != 3 && b.kind != 8) || b.recheck_or_backward {
            return Ok(ptr::null_mut());
        }
        let cx = pg_mcxt_create(5, parent, c"sift keyed dimension read")?;
        let old = unsafe { sift_r3_mcxt_switch(cx) };
        let k = Box::into_raw(Box::new(RsKeyedDim {
            t: SiftDimTry {
                mcx: cx,
                rcx: ptr::null_mut(),
                snap: ptr::null_mut(),
                heap: ptr::null_mut(),
                index: 0,
                index_loc: CRelFileLocator::default(),
                stamp: CSiftConnStamp::default(),
                stamps: Vec::new(),
                key: String::new(),
                expr_epoch: 0,
                type_epoch: 0,
                type_sensitive: true,
                stamped: false,
                _owned: ptr::null_mut(),
            },
            loop_ps: ptr::null_mut(),
            wrappers: Vec::new(),
            inner: ptr::null_mut(),
            ent: ptr::null_mut(),
            pin: ptr::null_mut(),
            local_cache: ptr::null_mut(),
            scratch: ptr::null_mut(),
            key_slot: ptr::null_mut(),
            hit_slot: ptr::null_mut(),
            shm_gen: 0,
            shm_expr_epoch: 0,
            shm_type_epoch: 0,
            shm_stamp: core::default::Default::default(),
            shm_active: false,
            dirty: false,
            _owned: ptr::null_mut(),
        }));
        let owned = own_in_cx(cx, k.cast(), drop_rs_keyed_dim)?;
        unsafe { (*k)._owned = owned };
        let open_res = keyed_open_inner(ps.cast(), unsafe { &mut *k });
        unsafe { sift_r3_mcxt_switch(old) };
        match open_res {
            Ok(true) => Ok(k),
            Ok(false) => {
                unsafe { sift_cache_delete_context(cx) };
                Ok(ptr::null_mut())
            }
            Err(e) => {
                unsafe { sift_cache_delete_context(cx) };
                Err(e)
            }
        }
    })
}
pub(crate) unsafe fn keyed_next(k: *mut RsKeyedDim) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe { keyed_next_run(k.cast(), (*k).shm_active, (*k).shm_gen, (*k).local_cache) }
}
pub unsafe extern "C" fn sift_dimcache_keyed_close(k_ptr: *mut RsKeyedDim) {
    unsafe {
        rs_void(|| {
            let (hit, key, mcx, shm_active, shm_gen, se, st, le, lt, ts, lc) = {
                let k = &*k_ptr;
                (
                    k.hit_slot,
                    k.key_slot,
                    k.t.mcx,
                    k.shm_active,
                    k.shm_gen,
                    k.shm_expr_epoch,
                    k.shm_type_epoch,
                    k.t.expr_epoch,
                    k.t.type_epoch,
                    k.t.type_sensitive,
                    k.local_cache,
                )
            };
            drop_slot(hit.cast())?;
            drop_slot(key.cast())?;
            keyed_close_run(crate::plan::dim::keyed_driver::run::KeyedCloseRunArgs {
                k: k_ptr.cast(),
                shm_active,
                shm_gen,
                shm_expr_open: se,
                shm_type_open: st,
                local_expr_open: le,
                local_type_open: lt,
                type_sensitive: ts,
                local_cache: lc,
            })?;
            sift_cache_delete_context(mcx);
            Ok(())
        });
    }
}
