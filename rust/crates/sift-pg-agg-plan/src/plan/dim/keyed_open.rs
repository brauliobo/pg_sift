//! Keyed dimension shape check, open, next, and close (`src/agg/ffi.h`).

use crate::plan::node::ca::{self, Request};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::HostRel;
use sift_agg_vexpr::dim_cache_keyed::{RelLoc, ScopeAttrDesc, build_scope_key, is_custom_type_oid};
use sift_host::SiftError;

use crate::c_host::sift_host_hash_bytes_ext;
use crate::hooks::{
    caches_sift_cache_delete_context as sift_cache_delete_context,
    caches_sift_cache_limit_bytes as sift_cache_limit_bytes,
};
use crate::hooks::{pg_children_iter, pg_op};
use crate::plan::dim::keyed_driver::CShmKeyedScopeKey;
use crate::plan::dim::keyed_driver::run::{
    keyed_close_run, keyed_fallback_open_run, keyed_next_run, keyed_shm_open_run,
};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::ffi::CSiftConnStamp;
use sift_pg_agg_abi::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;

use crate::plan::dim::cache::{SiftDimTry, dimcache_journal_try, dimcache_unstable};
use crate::plan::dim::keyed::{
    RsKeyedDim, drop_rs_keyed_dim, drop_slot, nestloop_params, shm_attach, shm_epochs,
};
use crate::plan::node::{
    INT8OID, SIFT_FIB64, own_in_cx, pg_bms_add, pg_bms_free, pg_bms_subset, pg_gucs, pg_list_len,
    pg_list_nth, pg_mcxt_create, rs_out, rs_void,
};

fn custom_type_walk(node: *const c_void) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    let mut stack = vec![node as usize as u64];
    while let Some(cur) = stack.pop() {
        if cur == 0 {
            continue;
        }
        let tag = pg_op(9, cur, 0, 0)? as u32;
        let is_extra = if tag == 99 {
            let ea = crate::plan::node::snapshot::expression(cur as usize as *mut c_void)?;
            (ea.case_or_array, ea.case_when)
        } else {
            (false, false)
        };
        if !matches!(tag, 1..=11 | 19 | 38 | 42) && !is_extra.0 {
            return Ok(true);
        }
        if !matches!(tag, 19 | 38) && !is_extra.1 {
            let typid = pg_op(6, cur, 0, 0)? as u32;
            if is_custom_type_oid(typid) {
                return Ok(true);
            }
        }
        for ch in pg_children_iter(cur, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(false)
}

fn heap_btree_meta(heap: *mut HostRel, btree: *mut c_void) -> Result<ca::Predicate, SiftError> {
    let mut loc_h = CRelFileLocator::default();
    let mut loc_b = CRelFileLocator::default();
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
    inner: *mut c_void,
    heap: *mut HostRel,
    btree: *mut c_void,
) -> Result<bool, SiftError> {
    let ia = crate::plan::node::snapshot::plan_state(inner, false)?;
    let scan_ps = ia.outer;
    let sa = crate::plan::node::snapshot::plan_state(scan_ps, false)?;
    let scan_plan = sa.plan;

    let ha = heap_btree_meta(heap, btree)?;
    let natts = ha.index0;
    let desc = ha.arg3;
    let pred = ha.arg2;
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
    let p0 = crate::plan::node::snapshot::plan_tree(scan_plan, ptr::null_mut())?;
    if custom_type_walk(p0.targets)? || custom_type_walk(p0.quals)? || custom_type_walk(pred)? {
        return Ok(true);
    }
    let p1 = crate::plan::node::snapshot::plan_details(scan_plan)?;
    // IndexScan: p1.expressions=indexqual, p1.keys=indexorderby
    // IndexOnlyScan: p1.expressions=indexqual, p1.secondary=recheckqual, p1.keys=indexorderby, p1.ordering=indextlist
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
    mut ps: *mut c_void,
    k: &mut RsKeyedDim,
) -> Result<Option<(*mut c_void, *mut c_void)>, SiftError> {
    loop {
        let b = crate::plan::node::snapshot::scan_state(ps, core::ptr::null_mut())?;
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
    let a = crate::plan::node::snapshot::plan_state(ps, false)?;
    let b = crate::plan::node::snapshot::scan_state(ps, core::ptr::null_mut())?;
    if b.kind != 8 || !b.simple {
        // w[1] == 8 denotes NestLoopState
        return Ok(None);
    }
    k.loop_ps = ps;
    k.inner = a.inner;
    let nl_plan = a.plan;
    let oa = crate::plan::node::snapshot::plan_state(a.outer, false)?;
    let mut outer_plan = oa.plan;
    loop {
        let op0 = crate::plan::node::snapshot::plan_tree(outer_plan, ptr::null_mut())?;
        if op0.sort_or_gather {
            // Sort / IncrementalSort / Gather / GatherMerge
            outer_plan = op0.left;
        } else {
            break;
        }
    }
    let nlp = crate::plan::node::snapshot::plan_details(nl_plan)?;
    let op1 = crate::plan::node::snapshot::plan_details(outer_plan)?;
    let ib = crate::plan::node::snapshot::scan_state(k.inner, core::ptr::null_mut())?;
    // JOIN_INNER=0, JOIN_LEFT=1; joinqual==NIL; nestParams!=NIL; outer is sift_agg_plan_methods; inner is plain LimitState.
    if (nlp.option != 0 && nlp.option != 1)
        || !nlp.expressions.is_null()
        || nlp.secondary.is_null()
        || !op1.aggregate
        || ib.kind != 9
        || !ib.simple
    {
        return Ok(None);
    }
    let ia = crate::plan::node::snapshot::plan_state(k.inner, false)?;
    let lim1 = crate::plan::node::snapshot::plan_details(ia.plan)?;
    let lim_count = lim1.expressions;
    let lim_offset = lim1.secondary;
    if lim1.option != 0 || !lim_offset.is_null() || lim_count.is_null() {
        return Ok(None);
    }
    if pg_op(9, lim_count as usize as u64, 0, 0)? != 2 {
        return Ok(None);
    }
    let cpack = pg_op(11, lim_count as usize as u64, 0, 0)?;
    let ctype = (cpack & 0xffff_ffff) as u32;
    let cnull = (cpack >> 32) != 0;
    let cv = crate::plan::node::snapshot::expression(lim_count)?;
    if cnull || ctype != INT8OID || cv.value != 1 {
        return Ok(None);
    }
    let scan_ps = ia.outer;
    let sa = crate::plan::node::snapshot::plan_state(scan_ps, false)?;
    let sb = crate::plan::node::snapshot::scan_state(scan_ps, core::ptr::null_mut())?;
    if sa.has_subplans || sb.parallel || sb.kind != 10 {
        // w[1] == 10 denotes IndexScanState or IndexOnlyScanState; sb.parallel = parallel_aware
        return Ok(None);
    }
    let mut params_bms = ptr::null_mut();
    let np = pg_list_len(nlp.secondary.cast())?;
    for i in 0..np {
        let p = pg_list_nth(nlp.secondary.cast(), i)?;
        let (paramno, var) = crate::plan::node::nlp_param(p)?;
        let vpacked = pg_op(10, var as usize as u64, 0, 0)?;
        let varno = (vpacked & 0xffff) as i32;
        let varattno = ((vpacked >> 16) & 0xffff) as i16;
        if (varno != 65534 && varno != 65001) || varattno <= 0 {
            pg_bms_free(params_bms)?;
            return Ok(None);
        }
        params_bms = pg_bms_add(params_bms, paramno)?.cast();
    }
    let ip0 = crate::plan::node::snapshot::plan_tree(ia.plan, ptr::null_mut())?;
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

fn keyed_open_inner(ps: *mut c_void, k: &mut RsKeyedDim) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let psa = crate::plan::node::snapshot::plan_state(ps, false)?;
        let snap = psa.snapshot;
        let Some((heap, btree)) = keyed_shape(ps, k)? else {
            return Ok(false);
        };
        if !dimcache_journal_try(&mut k.t, heap.cast(), snap.cast())? {
            return Ok(false);
        }
        let params = nestloop_params(k.loop_ps)?;
        let ia = crate::plan::node::snapshot::plan_state(k.inner, false)?;
        let scan_ps = ia.outer;
        let id_a = crate::plan::node::snapshot::scan_state(scan_ps, params)?;
        if id_a.identity.is_null() {
            return Ok(false);
        }
        let sig = CStr::from_ptr(id_a.identity.cast::<c_char>())
            .to_string_lossy()
            .into_owned();
        let mut loc_h = CRelFileLocator::default();
        let mut loc_b = CRelFileLocator::default();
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
            let (skey, set) = build_scope_key(
                h1,
                h2,
                ha.index0,
                ha.oid1,
                ha.index1,
                ha.oid2,
                &attrs,
                RelLoc {
                    spc_oid: loc_h.spc_oid,
                    db_oid: loc_h.db_oid,
                    rel_number: loc_h.rel_number,
                },
                RelLoc {
                    spc_oid: loc_b.spc_oid,
                    db_oid: loc_b.db_oid,
                    rel_number: loc_b.rel_number,
                },
                RelLoc {
                    spc_oid: k.t.index_loc.spc_oid,
                    db_oid: k.t.index_loc.db_oid,
                    rel_number: k.t.index_loc.rel_number,
                },
            );
            k.shm_expr_epoch = se;
            k.shm_type_epoch = st;
            let c_skey: CShmKeyedScopeKey = skey.into();
            let limit = sift_cache_limit_bytes();
            let mut generation = 0u64;
            let mut stamp = CSiftConnStamp::default();
            let mut lcache = ptr::null_mut();
            let ok = keyed_shm_open_run(
                core::ptr::from_mut(k).cast(),
                set,
                &c_skey,
                se,
                st,
                k.t.type_sensitive,
                limit,
                &mut generation,
                &mut stamp,
                &mut lcache,
            )?;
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
            if !keyed_fallback_open_run(core::ptr::from_mut(k).cast())? {
                return Ok(false);
            }
        }
        k.scratch = pg_mcxt_create(5, k.t.mcx, c"sift keyed dimension tuple")?;

        sift_pg_base::host_result!(super::keyed::sift_keyed_slots(
            params,
            k.inner,
            &mut k.key_slot,
            &mut k.hit_slot
        ))?;
        Ok(true)
    }
}

/// Opens a keyed dimension probe cache (`sift_dimcache_keyed_open`).
///
/// # Safety
/// `ps` and `parent` must be valid pointers.
pub unsafe extern "C" fn sift_dimcache_keyed_open(
    ps: *mut c_void,
    parent: *mut sift_abi::HostMemCtx,
) -> *mut RsKeyedDim {
    rs_out(|| {
        let gucs = pg_gucs()?;
        if !gucs.flag1 || unsafe { sift_cache_limit_bytes() } == 0 {
            return Ok(ptr::null_mut());
        }
        let b = crate::plan::node::snapshot::scan_state(ps, core::ptr::null_mut())?;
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
            shm_stamp: CSiftConnStamp::default(),
            shm_active: false,
            dirty: false,
            _owned: ptr::null_mut(),
        }));
        let owned = own_in_cx(cx, k.cast(), drop_rs_keyed_dim)?;
        unsafe { (*k)._owned = owned };
        let open_res = keyed_open_inner(ps, unsafe { &mut *k });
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

pub(crate) unsafe fn keyed_next(k: *mut RsKeyedDim) -> Result<*mut c_void, SiftError> {
    // SAFETY: the star executor owns the open dimension until keyed_close.
    unsafe { keyed_next_run(k.cast(), (*k).shm_active, (*k).shm_gen, (*k).local_cache) }
}

/// Closes keyed dimension cache (`sift_dimcache_keyed_close`).
///
/// # Safety
/// `k` must be a valid `SiftKeyedDim` pointer not yet closed.
pub unsafe extern "C" fn sift_dimcache_keyed_close(k_ptr: *mut RsKeyedDim) {
    rs_void(|| {
        // SAFETY: caller guarantees `k_ptr` is valid.
        let (hit, key, mcx, shm_active, shm_gen, se, st, le, lt, ts, lc) = unsafe {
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
        keyed_close_run(k_ptr.cast(), shm_active, shm_gen, se, st, le, lt, ts, lc)?;
        // SAFETY: `mcx` owns `RsKeyedDim` via `owned` callback, so deleting `mcx` drops `RsKeyedDim`.
        unsafe { sift_cache_delete_context(mcx) };
        Ok(())
    });
}
