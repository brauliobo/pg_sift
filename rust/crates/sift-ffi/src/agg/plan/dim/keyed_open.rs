//! Keyed dimension shape check, open, next, and close (`src/agg/dim_cache.h`).

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_agg_vexpr::dim_cache_keyed::{RelLoc, ScopeAttrDesc, build_scope_key, is_custom_type_oid};
use sift_host::SiftError;

use crate::agg::plan::dim::keyed_driver::CShmKeyedScopeKey;
use crate::agg::plan::dim::keyed_driver::run::{
    keyed_close_run, keyed_fallback_open_run, keyed_next_run, keyed_shm_open_run,
};
use crate::c_host::sift_host_hash_bytes_ext;
use crate::f2b_scope_ffi::scope_caches::{sift_cache_delete_context, sift_cache_limit_bytes};
use crate::r3_aex_ffi::sift_r3_mcxt_switch;
use crate::r3_core_ffi::CRelFileLocator;
use crate::r3_core_ffi::host_cb::{pg_children, pg_op};
use crate::r3_tbl2_ffi::col_am_conn::CSiftConnStamp;

use crate::agg::plan::dim::cache::{SiftDimTry, dimcache_journal_try, dimcache_unstable};
use crate::agg::plan::dim::keyed::{
    RsKeyedDim, drop_rs_keyed_dim, drop_slot, nestloop_params, shm_attach, shm_epochs,
};
use crate::agg::plan::node::{
    CoreAArgs, INT8OID, SIFT_FIB64, ca_op, own_in_cx, pg_bms_add, pg_bms_free, pg_bms_subset,
    pg_gucs, pg_list_len, pg_list_nth, pg_mcxt_create, rs_out, rs_void,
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
            let ea = crate::agg::plan::node::ca_call(
                22,
                5,
                0,
                cur as usize as *mut c_void,
                ptr::null_mut(),
            )?;
            (ea.b[1], ea.b[2])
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
        for ch in pg_children(cur, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(false)
}

fn heap_btree_meta(heap: *mut c_void, btree: *mut c_void) -> Result<CoreAArgs, SiftError> {
    let mut loc_h = CRelFileLocator::default();
    let mut loc_b = CRelFileLocator::default();
    let mut ha = CoreAArgs::default();
    ha.w[0] = 2;
    ha.p[0] = heap;
    ha.p[1] = btree;
    ha.p[4] = (&raw mut loc_h).cast();
    ha.p[5] = (&raw mut loc_b).cast();
    ca_op(23, &mut ha)?;
    Ok(ha)
}

fn keyed_is_type_sensitive(
    inner: *mut c_void,
    heap: *mut c_void,
    btree: *mut c_void,
) -> Result<bool, SiftError> {
    let ia = crate::agg::plan::node::ca_call(23, 0, 0, inner, ptr::null_mut())?;
    let scan_ps = ia.p[2];
    let sa = crate::agg::plan::node::ca_call(23, 0, 0, scan_ps, ptr::null_mut())?;
    let scan_plan = sa.p[4];

    let ha = heap_btree_meta(heap, btree)?;
    let natts = ha.s[0];
    let desc = ha.p[3];
    let pred = ha.p[2];
    for i in 0..natts {
        let aa = crate::agg::plan::node::ca_call(23, 3, i, desc, ptr::null_mut())?;
        if !aa.b[1] && is_custom_type_oid(aa.w[1]) {
            return Ok(true);
        }
    }
    let p0 = crate::agg::plan::node::ca_call(24, 0, 0, scan_plan, ptr::null_mut())?;
    if custom_type_walk(p0.p[4])? || custom_type_walk(p0.p[5])? || custom_type_walk(pred)? {
        return Ok(true);
    }
    let p1 = crate::agg::plan::node::ca_call(24, 1, 0, scan_plan, ptr::null_mut())?;
    // IndexScan: p1.p[2]=indexqual, p1.p[4]=indexorderby
    // IndexOnlyScan: p1.p[2]=indexqual, p1.p[3]=recheckqual, p1.p[4]=indexorderby, p1.p[5]=indextlist
    if !p1.p[5].is_null() {
        Ok(custom_type_walk(p1.p[2])?
            || custom_type_walk(p1.p[3])?
            || custom_type_walk(p1.p[4])?
            || custom_type_walk(p1.p[5])?)
    } else if p1.w[1] != 0 {
        Ok(custom_type_walk(p1.p[2])? || custom_type_walk(p1.p[4])?)
    } else {
        Ok(true)
    }
}

fn keyed_shape(
    mut ps: *mut c_void,
    k: &mut RsKeyedDim,
) -> Result<Option<(*mut c_void, *mut c_void)>, SiftError> {
    loop {
        let b = crate::agg::plan::node::ca_call(23, 1, 0, ps, ptr::null_mut())?;
        if b.w[1] == 3 && b.b[0] {
            if b.b[1] {
                return Ok(None);
            }
            k.wrappers.insert(0, ps);
            ps = b.p[1];
        } else {
            break;
        }
    }
    let a = crate::agg::plan::node::ca_call(23, 0, 0, ps, ptr::null_mut())?;
    let b = crate::agg::plan::node::ca_call(23, 1, 0, ps, ptr::null_mut())?;
    if b.w[1] != 8 || !b.b[0] {
        // w[1] == 8 denotes NestLoopState
        return Ok(None);
    }
    k.loop_ps = ps;
    k.inner = a.p[3];
    let nl_plan = a.p[4];
    let oa = crate::agg::plan::node::ca_call(23, 0, 0, a.p[2], ptr::null_mut())?;
    let mut outer_plan = oa.p[4];
    loop {
        let op0 = crate::agg::plan::node::ca_call(24, 0, 0, outer_plan, ptr::null_mut())?;
        if op0.b[3] {
            // Sort / IncrementalSort / Gather / GatherMerge
            outer_plan = op0.p[2];
        } else {
            break;
        }
    }
    let nlp = crate::agg::plan::node::ca_call(24, 1, 0, nl_plan, ptr::null_mut())?;
    let op1 = crate::agg::plan::node::ca_call(24, 1, 0, outer_plan, ptr::null_mut())?;
    let ib = crate::agg::plan::node::ca_call(23, 1, 0, k.inner, ptr::null_mut())?;
    // JOIN_INNER=0, JOIN_LEFT=1; joinqual==NIL; nestParams!=NIL; outer is sift_agg_plan_methods; inner is plain LimitState.
    if (nlp.s[1] != 0 && nlp.s[1] != 1)
        || !nlp.p[2].is_null()
        || nlp.p[3].is_null()
        || !op1.b[2]
        || ib.w[1] != 9
        || !ib.b[0]
    {
        return Ok(None);
    }
    let ia = crate::agg::plan::node::ca_call(23, 0, 0, k.inner, ptr::null_mut())?;
    let lim1 = crate::agg::plan::node::ca_call(24, 1, 0, ia.p[4], ptr::null_mut())?;
    let lim_count = lim1.p[2];
    let lim_offset = lim1.p[3];
    if lim1.s[1] != 0 || !lim_offset.is_null() || lim_count.is_null() {
        return Ok(None);
    }
    if pg_op(9, lim_count as usize as u64, 0, 0)? != 2 {
        return Ok(None);
    }
    let cpack = pg_op(11, lim_count as usize as u64, 0, 0)?;
    let ctype = (cpack & 0xffff_ffff) as u32;
    let cnull = (cpack >> 32) != 0;
    let cv = crate::agg::plan::node::ca_call(22, 5, 0, lim_count, ptr::null_mut())?;
    if cnull || ctype != INT8OID || cv.u[0] != 1 {
        return Ok(None);
    }
    let scan_ps = ia.p[2];
    let sa = crate::agg::plan::node::ca_call(23, 0, 0, scan_ps, ptr::null_mut())?;
    let sb = crate::agg::plan::node::ca_call(23, 1, 0, scan_ps, ptr::null_mut())?;
    if sa.b[1] || sb.b[3] || sb.w[1] != 10 {
        // w[1] == 10 denotes IndexScanState or IndexOnlyScanState; sb.b[3] = parallel_aware
        return Ok(None);
    }
    let mut params_bms = ptr::null_mut();
    let np = pg_list_len(nlp.p[3])?;
    for i in 0..np {
        let p = pg_list_nth(nlp.p[3], i)?;
        let (paramno, var) = crate::agg::plan::node::nlp_param(p)?;
        let vpacked = pg_op(10, var as usize as u64, 0, 0)?;
        let varno = (vpacked & 0xffff) as i32;
        let varattno = ((vpacked >> 16) & 0xffff) as i16;
        if (varno != 65534 && varno != 65001) || varattno <= 0 {
            pg_bms_free(params_bms)?;
            return Ok(None);
        }
        params_bms = pg_bms_add(params_bms, paramno)?;
    }
    let ip0 = crate::agg::plan::node::ca_call(24, 0, 0, ia.p[4], ptr::null_mut())?;
    let subset = pg_bms_subset(ip0.p[7], params_bms)?;
    pg_bms_free(params_bms)?;
    if !subset {
        return Ok(None);
    }
    let heap = sb.p[2];
    let btree = sb.p[1];
    let ha = heap_btree_meta(heap, btree)?;
    if !ha.b[0] || dimcache_unstable(ha.p[2])? {
        return Ok(None);
    }
    Ok(Some((heap, btree)))
}

fn keyed_open_inner(ps: *mut c_void, k: &mut RsKeyedDim) -> Result<bool, SiftError> {
    let psa = crate::agg::plan::node::ca_call(23, 0, 0, ps, ptr::null_mut())?;
    let snap = psa.p[1];
    let Some((heap, btree)) = keyed_shape(ps, k)? else {
        return Ok(false);
    };
    if !dimcache_journal_try(&mut k.t, heap, snap)? {
        return Ok(false);
    }
    let params = nestloop_params(k.loop_ps)?;
    let ia = crate::agg::plan::node::ca_call(23, 0, 0, k.inner, ptr::null_mut())?;
    let scan_ps = ia.p[2];
    let mut id_a = CoreAArgs::default();
    id_a.w[0] = 1;
    id_a.p[0] = scan_ps;
    id_a.p[6] = params;
    ca_op(23, &mut id_a)?;
    if id_a.p[5].is_null() {
        return Ok(false);
    }
    // SAFETY: `sift_dimcache_keyed_identity` returns a valid C string.
    let sig = unsafe { CStr::from_ptr(id_a.p[5].cast::<c_char>()) }
        .to_string_lossy()
        .into_owned();
    let mut loc_h = CRelFileLocator::default();
    let mut loc_b = CRelFileLocator::default();
    let mut ha = CoreAArgs::default();
    ha.w[0] = 2;
    ha.p[0] = heap;
    ha.p[1] = btree;
    ha.p[4] = (&raw mut loc_h).cast();
    ha.p[5] = (&raw mut loc_b).cast();
    ca_op(23, &mut ha)?;
    if shm_attach(true)? {
        k.t.type_sensitive = keyed_is_type_sensitive(k.inner, heap, btree)?;
        let natts = ha.s[0].max(0) as usize;
        let desc = ha.p[3];
        let mut attrs = Vec::with_capacity(natts);
        for i in 0..natts {
            let aa = crate::agg::plan::node::ca_call(23, 3, i as i32, desc, ptr::null_mut())?;
            attrs.push(ScopeAttrDesc {
                atttypid: aa.w[1],
                atttypmod: aa.s[1],
                attcollation: aa.w[2],
                attnotnull: aa.b[0],
                attisdropped: aa.b[1],
                atthasdef: aa.b[2],
                atthasmissing: aa.b[3],
                attgenerated: aa.w[3] as u8,
                attidentity: aa.w[4] as u8,
            });
        }
        let h1 = unsafe { sift_host_hash_bytes_ext(sig.as_ptr(), sig.len(), 0) };
        let h2 = unsafe { sift_host_hash_bytes_ext(sig.as_ptr(), sig.len(), SIFT_FIB64) };
        let (skey, set) = build_scope_key(
            h1,
            h2,
            ha.s[0],
            ha.w[1],
            ha.s[1],
            ha.w[2],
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
        let (se, st) = shm_epochs()?;
        k.shm_expr_epoch = se;
        k.shm_type_epoch = st;
        let c_skey: CShmKeyedScopeKey = skey.into();
        let limit = unsafe { sift_cache_limit_bytes() };
        let mut generation = 0u64;
        let mut stamp = CSiftConnStamp::default();
        let mut lcache = ptr::null_mut();
        let ok = keyed_shm_open_run(
            (k as *mut RsKeyedDim).cast(),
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
        if !keyed_fallback_open_run((k as *mut RsKeyedDim).cast())? {
            return Ok(false);
        }
    }
    k.scratch = pg_mcxt_create(5, k.t.mcx, c"sift keyed dimension tuple")?;
    let np = pg_list_len(params)?;
    let sa = crate::agg::plan::node::ca_call(30, 0, np as i32, ptr::null_mut(), k.inner)?;
    let desc = sa.p[2];
    k.hit_slot = sa.p[3];
    for i in 0..np {
        let nlp = pg_list_nth(params, i)?;
        let mut pa = CoreAArgs::default();
        pa.w[0] = 5;
        pa.b[1] = true;
        pa.p[3] = nlp;
        ca_op(24, &mut pa)?;
        let var = pa.p[2];
        let vtype = pg_op(6, var as usize as u64, 0, 0)? as u32;
        let vmod = pg_op(6, var as usize as u64, 0, 1)? as i32;
        let mut ta = CoreAArgs::default();
        ta.w[0] = 1;
        ta.p[0] = desc;
        ta.s[0] = (i + 1) as i32;
        ta.w[1] = vtype;
        ta.s[1] = vmod;
        ca_op(30, &mut ta)?;
    }
    let fa = crate::agg::plan::node::ca_call_b(30, 1, 0, desc, ptr::null_mut(), true, false)?;
    k.key_slot = fa.p[1];
    Ok(true)
}

/// Opens a keyed dimension probe cache (`sift_dimcache_keyed_open`).
///
/// # Safety
/// `ps` and `parent` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dimcache_keyed_open(
    ps: *mut c_void,
    parent: *mut c_void,
) -> *mut RsKeyedDim {
    rs_out(|| {
        let gucs = pg_gucs()?;
        if !gucs.b[1] || unsafe { sift_cache_limit_bytes() } == 0 {
            return Ok(ptr::null_mut());
        }
        let b = crate::agg::plan::node::ca_call(23, 1, 0, ps, ptr::null_mut())?;
        if (b.w[1] != 3 && b.w[1] != 8) || b.b[2] {
            return Ok(ptr::null_mut());
        }
        let cx = pg_mcxt_create(5, parent, c"sift keyed dimension read")?;
        let old = unsafe { sift_r3_mcxt_switch(cx.cast::<HostMemCtx>()) };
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
                unsafe { sift_cache_delete_context(cx.cast::<HostMemCtx>()) };
                Ok(ptr::null_mut())
            }
            Err(e) => {
                unsafe { sift_cache_delete_context(cx.cast::<HostMemCtx>()) };
                Err(e)
            }
        }
    })
}

/// Returns next tuple from keyed dimension cache (`sift_dimcache_keyed_next`).
///
/// # Safety
/// `k` must be a valid `SiftKeyedDim` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dimcache_keyed_next(k_ptr: *mut RsKeyedDim) -> *mut c_void {
    rs_out(|| {
        // SAFETY: caller guarantees `k_ptr` is valid.
        let k = unsafe { &*k_ptr };
        keyed_next_run(k_ptr.cast(), k.shm_active, k.shm_gen, k.local_cache)
    })
}

/// Closes keyed dimension cache (`sift_dimcache_keyed_close`).
///
/// # Safety
/// `k` must be a valid `SiftKeyedDim` pointer not yet closed.
#[unsafe(no_mangle)]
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
        drop_slot(hit)?;
        drop_slot(key)?;
        keyed_close_run(k_ptr.cast(), shm_active, shm_gen, se, st, le, lt, ts, lc)?;
        // SAFETY: `mcx` owns `RsKeyedDim` via `owned` callback, so deleting `mcx` drops `RsKeyedDim`.
        unsafe { sift_cache_delete_context(mcx.cast::<HostMemCtx>()) };
        Ok(())
    });
}
