//! Live C-ABI cutover for keyed dimension probe caching (replaces `src/host_pg/agg_exec_dim_keyed.c`).

use core::ffi::c_void;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_agg_vexpr::dim_cache_keyed::{
    KEYED_SCOPE_WAYS, ScopeKey, ScopeSlot, apply_scope_install, find_scope, plan_scope_upsert,
};
use sift_host::SiftError;

use crate::agg::plan::dim::keyed_driver::{
    CDkArgs, CShmKeyedProbeVal, CShmKeyedScope, keyed_local_drop,
};
use crate::agg::plan::dim::registry::{expr_epoch, type_epoch};
use crate::c_host::{sift_host_check_interrupts, sift_host_hash_bytes_ext};
use crate::f2b_scope_ffi::scope_caches::{
    sift_cache_commit, sift_cache_cx_bytes, sift_cache_limit_bytes, sift_cache_room,
};
use crate::guard::host_try;
use crate::r3_aex_ffi::sift_r3_mcxt_reset;
use crate::r3_core_ffi::host_cb::pg_op;
use crate::r3_core_ffi::memtrack::sift_shm_mem_pressure;
use crate::r3_csys_ffi::shm_dsmreg::sift_dsm_note_mapped_bytes;
use crate::r3_f2_gp_ffi::gbuf_ffi::sift_cache_resync_context;
use crate::r3_tbl2_ffi::col_am_conn::CSiftConnStamp;
use crate::tbc_rest_ffi::shm_dhash::{sift_shm_dhash_insert_capped, sift_shm_dhash_lookup_copy};

use crate::agg::plan::dim::cache::{
    DimEnt, DimPin, SiftDimTry, dimcache_ent_pin, dimcache_expr_changed, dimcache_journal_stamp,
    dimcache_pin_release_cb, dimcache_readable, dimcache_same_storage,
};
use crate::agg::plan::dim::plan::{
    dimcache_ent_find, dimcache_ent_new, dimcache_ent_publish, dimcache_read_cx_res,
};
use crate::agg::plan::node::{
    CoreAArgs, OwnedSlot, SIFT_FIB64, ca_op, pg_list_len, pg_list_nth, pg_mcxt_register,
};

const KEYED_PROBE_SHARD_CAP: u32 = 512;
const SIFT_ADMIT_DENY: u32 = 2;

pub struct RsKeyedDim {
    pub(crate) t: SiftDimTry,
    pub(crate) loop_ps: *mut c_void,
    pub(crate) wrappers: Vec<*mut c_void>,
    pub(crate) inner: *mut c_void,
    pub(crate) ent: *mut DimEnt,
    pub(crate) pin: *mut DimPin,
    pub(crate) local_cache: *mut c_void,
    pub(crate) scratch: *mut c_void,
    pub(crate) key_slot: *mut c_void,
    pub(crate) hit_slot: *mut c_void,
    pub(crate) shm_gen: u64,
    pub(crate) shm_expr_epoch: u64,
    pub(crate) shm_type_epoch: u64,
    pub(crate) shm_stamp: CSiftConnStamp,
    pub(crate) shm_active: bool,
    pub(crate) dirty: bool,
    pub(crate) _owned: *mut OwnedSlot,
}

impl core::fmt::Debug for RsKeyedDim {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RsKeyedDim")
            .field("shm_active", &self.shm_active)
            .finish()
    }
}

pub(crate) unsafe extern "C" fn drop_rs_keyed_dim(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was allocated by `Box::into_raw` in `sift_dimcache_keyed_open`.
        drop(unsafe { Box::from_raw(p.cast::<RsKeyedDim>()) });
    }
}

unsafe extern "C" fn probe_abort_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: `arg` points to a live `RsKeyedDim`.
    let k = unsafe { &*arg.cast::<RsKeyedDim>() };
    if k.dirty && !k.pin.is_null() && !k.ent.is_null() {
        // SAFETY: `k.ent` is pinned and valid.
        unsafe { (*k.ent).dead = true };
    }
}

unsafe extern "C" fn keyed_probe_store_cb(val: *mut c_void, created: bool, arg: *mut c_void) {
    if !created || val.is_null() || arg.is_null() {
        return;
    }
    // SAFETY: `arg` points to a `CShmKeyedProbeVal`, `val` has capacity `size_of::<CShmKeyedProbeVal>()`.
    let src = unsafe { &*arg.cast::<CShmKeyedProbeVal>() };
    let n = 8usize + usize::from(src.key_len) + usize::from(src.row_len);
    unsafe { ptr::copy_nonoverlapping(arg.cast::<u8>(), val.cast::<u8>(), n) };
}

pub(crate) fn shm_bump_expr() {
    let mut a = CoreAArgs::default();
    a.w[0] = 5;
    a.b[0] = true;
    let _ = ca_op(12, &mut a);
}

pub(crate) fn shm_bump_type() {
    let mut a = CoreAArgs::default();
    a.w[0] = 5;
    a.b[0] = false;
    let _ = ca_op(12, &mut a);
}

pub(crate) fn shm_attach(create: bool) -> Result<bool, SiftError> {
    let a = crate::agg::plan::node::ca_call_b(
        12,
        0,
        0,
        ptr::null_mut(),
        ptr::null_mut(),
        create,
        false,
    )?;
    Ok(a.b[1])
}

fn shm_lock(exclusive: bool) -> Result<(), SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 1;
    a.b[0] = exclusive;
    a.b[1] = false;
    ca_op(12, &mut a)
}

fn shm_unlock() -> Result<(), SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 1;
    a.b[1] = true;
    ca_op(12, &mut a)
}

pub(crate) fn shm_epochs() -> Result<(u64, u64), SiftError> {
    let a = crate::agg::plan::node::ca_call(12, 2, 0, ptr::null_mut(), ptr::null_mut())?;
    Ok((a.u[0], a.u[1]))
}

fn shm_scopes_ptr(set: u32) -> Result<(*mut CShmKeyedScope, *mut c_void, bool), SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 4;
    a.w[1] = set;
    ca_op(12, &mut a)?;
    Ok((a.p[2].cast::<CShmKeyedScope>(), a.p[1], a.b[2]))
}

/// Direct Rust host dispatcher for `dim::keyed_driver::run` (replaces the C host switch).
pub(crate) fn dk_host(op: u32, a: &mut CDkArgs) -> Result<(), SiftError> {
    // SAFETY: `a.k` is a live `RsKeyedDim` pointer.
    let k = unsafe { &mut *a.k.cast::<RsKeyedDim>() };
    match op {
        1 => {
            let (ways_ptr, _, _) = shm_scopes_ptr(a.u32_a)?;
            shm_lock(false)?;
            // SAFETY: `ways_ptr` points to `KEYED_SCOPE_WAYS` `CShmKeyedScope` slots under lock.
            let ways_c = unsafe { core::slice::from_raw_parts(ways_ptr, KEYED_SCOPE_WAYS) };
            let ways: [ScopeSlot; KEYED_SCOPE_WAYS] = core::array::from_fn(|i| ways_c[i].into());
            let skey: ScopeKey = a.skey.into();
            let found = find_scope(&ways, &skey, a.u64_a, a.u64_b, a.flag_a);
            shm_unlock()?;
            if let Some((generation, stamp)) = found {
                a.u64_c = generation;
                a.stamp = CSiftConnStamp {
                    lineage: stamp.lineage,
                    xmin: stamp.xmin,
                    reserved: stamp.reserved,
                };
                a.flag_b = true;
            } else {
                a.flag_b = false;
            }
        }
        2 => {
            a.flag_b = dimcache_readable(&k.t, &a.stamp)?;
        }
        3 => {
            a.flag_b = dimcache_journal_stamp(&mut k.t)? && dimcache_readable(&k.t, &k.t.stamp)?;
        }
        4 => {
            let (ways_ptr, _, _) = shm_scopes_ptr(a.u32_a)?;
            shm_lock(true)?;
            // SAFETY: `ways_ptr` points to `KEYED_SCOPE_WAYS` mutable slots under exclusive lock.
            let ways_c = unsafe { core::slice::from_raw_parts_mut(ways_ptr, KEYED_SCOPE_WAYS) };
            let ways: [ScopeSlot; KEYED_SCOPE_WAYS] = core::array::from_fn(|i| ways_c[i].into());
            let skey: ScopeKey = a.skey.into();
            let plan = plan_scope_upsert(&ways, &skey, a.u64_a, a.u64_b, a.flag_a, a.u64_c);
            match plan {
                sift_agg_vexpr::dim_cache_keyed::ScopeUpsertPlan::CheckRaced {
                    raced_gen,
                    raced_stamp,
                } => {
                    a.flag_b = true;
                    a.u64_c = raced_gen;
                    a.stamp = CSiftConnStamp {
                        lineage: raced_stamp.lineage,
                        xmin: raced_stamp.xmin,
                        reserved: raced_stamp.reserved,
                    };
                }
                sift_agg_vexpr::dim_cache_keyed::ScopeUpsertPlan::Install { way, replace_key } => {
                    a.flag_b = false;
                    let aa = crate::agg::plan::node::ca_call(
                        12,
                        3,
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )?;
                    let new_gen = aa.u[0];
                    let tick = aa.u[1];
                    a.u64_c = new_gen;
                    a.stamp = k.t.stamp;
                    let mut slot: ScopeSlot = ways_c[way].into();
                    apply_scope_install(
                        &mut slot,
                        skey,
                        replace_key,
                        new_gen,
                        a.u64_a,
                        a.u64_b,
                        sift_agg_vexpr::dim_cache_keyed::ConnStamp {
                            lineage: k.t.stamp.lineage,
                            xmin: k.t.stamp.xmin,
                            reserved: k.t.stamp.reserved,
                        },
                        tick,
                    );
                    ways_c[way] = slot.into();
                }
            }
            shm_unlock()?;
        }
        5 => {
            let (_, loc, _) = shm_scopes_ptr(0)?;
            // SAFETY: `loc` is valid `SiftShmDHashLocal`, `pkey` and `pval` are valid.
            a.flag_b = unsafe {
                sift_shm_dhash_lookup_copy(
                    loc.cast(),
                    (&raw const a.pkey).cast(),
                    a.u64_a,
                    (&raw mut a.pval).cast(),
                )
            };
        }
        6 => {
            let (_, loc, _) = shm_scopes_ptr(0)?;
            // SAFETY: `loc` is valid `SiftShmDHashLocal`.
            let _ = unsafe {
                sift_shm_dhash_insert_capped(
                    loc.cast(),
                    (&raw const a.pkey).cast(),
                    a.u64_a,
                    KEYED_PROBE_SHARD_CAP,
                    Some(keyed_probe_store_cb),
                    (&raw mut a.pval).cast(),
                )
            };
        }
        7 => {
            let sa = crate::agg::plan::node::ca_call(12, 4, 0, ptr::null_mut(), ptr::null_mut())?;
            // SAFETY: static C string name.
            unsafe { sift_dsm_note_mapped_bytes(c"sift_keyed_dim_1".as_ptr(), sa.u[2]) };
        }
        8 => {
            // SAFETY: `k.ent` is valid.
            let probes = unsafe { (*k.ent).probes };
            let mut ca = CoreAArgs::default();
            ca.w[0] = 3;
            ca.p[0] = probes;
            ca.p[1] = a.bytes_a.cast_mut().cast();
            ca.p[2] = k.hit_slot;
            ca.b[1] = false;
            ca_op(30, &mut ca)?;
            a.flag_b = ca.b[0];
            a.ptr_a = ca.p[3];
        }
        9 => {
            // SAFETY: `k.ent` is valid.
            let e = unsafe { &mut *k.ent };
            let before = unsafe { sift_cache_cx_bytes(e.cx.cast::<HostMemCtx>()) };
            let limit = unsafe { sift_cache_limit_bytes() };
            if (a.u32_a as usize + a.u32_b as usize) <= limit && before <= limit {
                k.dirty = true;
                let mut ca = CoreAArgs::default();
                ca.w[0] = 3;
                ca.p[0] = e.probes;
                ca.p[1] = a.bytes_a.cast_mut().cast();
                ca.p[2] = a.bytes_b.cast_mut().cast();
                ca.p[3] = e.cx;
                ca.w[1] = a.u32_a;
                ca.w[2] = a.u32_b;
                ca.b[1] = true;
                ca_op(30, &mut ca)?;
                let after = unsafe { sift_cache_cx_bytes(e.cx.cast::<HostMemCtx>()) };
                if before != after {
                    if !k.pin.is_null() {
                        unsafe { sift_cache_resync_context(e.cx) };
                        e.dead = !unsafe { sift_cache_commit() };
                    } else {
                        e.dead = after > limit;
                    }
                }
            }
        }
        10 => {
            let params = nestloop_params(k.loop_ps)?;
            unsafe { sift_r3_mcxt_reset(k.scratch.cast::<HostMemCtx>()) };
            let np = pg_list_len(params)?;
            for i in 0..np {
                let nlp = pg_list_nth(params, i)?;
                let (_, var) = crate::agg::plan::node::nlp_param(nlp)?;
                let vpacked = pg_op(10, var as usize as u64, 0, 0)?;
                let varattno = ((vpacked >> 16) & 0xffff) as i16;
                let _ = crate::agg::plan::node::ca_call3_b(
                    30,
                    4,
                    i as i32,
                    i32::from(varattno),
                    true,
                    a.ptr_a,
                    k.key_slot,
                    ptr::null_mut(),
                )?;
            }
            let mut fa = CoreAArgs::default();
            fa.w[0] = 4;
            fa.p[1] = k.key_slot;
            fa.p[2] = k.scratch;
            ca_op(30, &mut fa)?;
            a.bytes_a = fa.p[3].cast::<u8>();
            a.u32_a = fa.w[1];
        }
        11 => {
            let mut ca = CoreAArgs::default();
            ca.w[0] = 4;
            ca.b[3] = true;
            ca.p[0] = k.scratch;
            ca.p[1] = a.bytes_a.cast_mut().cast();
            ca.p[2] = k.hit_slot;
            ca.w[1] = a.u32_a;
            ca_op(30, &mut ca)?;
            a.ptr_a = k.hit_slot;
        }
        12 => {
            let params = nestloop_params(k.loop_ps)?;
            let np = pg_list_len(params)?;
            for i in 0..np {
                let nlp = pg_list_nth(params, i)?;
                let mut pa = CoreAArgs::default();
                pa.w[0] = 5;
                pa.b[1] = true;
                pa.p[3] = nlp;
                ca_op(24, &mut pa)?;
                let mut ca = CoreAArgs::default();
                ca.w[0] = 4;
                ca.b[1] = true;
                ca.p[0] = k.inner;
                ca.p[1] = k.key_slot;
                ca.s[0] = i as i32;
                ca.s[1] = pa.s[0];
                ca_op(30, &mut ca)?;
            }
            let ra = crate::agg::plan::node::ca_call(30, 5, 0, k.inner, ptr::null_mut())?;
            let slot = ra.p[1];
            a.ptr_a = slot;
            a.flag_b = !k.shm_active && !k.ent.is_null() && unsafe { (*k.ent).dead };
            let mut chk = CoreAArgs::default();
            chk.w[0] = 5;
            chk.s[0] = 3;
            chk.p[0] = k.inner;
            chk.p[3] = slot;
            ca_op(30, &mut chk)?;
            if chk.b[0] && !a.flag_b {
                let mut fa = CoreAArgs::default();
                fa.w[0] = 4;
                fa.b[2] = true;
                fa.p[1] = slot;
                fa.p[2] = k.scratch;
                ca_op(30, &mut fa)?;
                a.bytes_a = fa.p[3].cast::<u8>();
                a.u32_a = fa.w[1];
            }
        }
        13 => {
            let (_, _, ready) = shm_scopes_ptr(0)?;
            a.flag_a = ready;
            if ready {
                let (se, st) = shm_epochs()?;
                a.u64_a = se;
                a.u64_b = st;
                a.u64_c = expr_epoch();
                a.pkey.generation = type_epoch();
                a.flag_b = dimcache_readable(&k.t, &k.shm_stamp)?;
                a.flag_c = (unsafe { sift_shm_mem_pressure(0) } as u32) == SIFT_ADMIT_DENY;
            }
        }
        14 => {
            if k.dirty && !k.ent.is_null() {
                // SAFETY: `k.ent` is live.
                let ent = unsafe { &mut *k.ent };
                if !ent.dead {
                    if dimcache_expr_changed(ent, &k.t) || !dimcache_readable(&k.t, &ent.stamp)? {
                        ent.dead = true;
                    } else if k.pin.is_null() {
                        let _ = dimcache_ent_publish(&k.t, k.ent)?;
                    }
                }
            }
            k.dirty = false;
        }
        15 => {
            // SAFETY: `a.bytes_a` covers `a.u32_a` bytes.
            a.u64_a = unsafe { sift_host_hash_bytes_ext(a.bytes_a, a.u32_a as usize, 0) };
            a.u64_b = unsafe { sift_host_hash_bytes_ext(a.bytes_a, a.u32_a as usize, SIFT_FIB64) };
        }
        16 => {
            pg_mcxt_register(k.t.mcx, keyed_local_drop_cb, a.ptr_a)?;
        }
        17 => {
            for &w in &k.wrappers {
                let inst = ps_inst(w)?;
                if !inst.is_null() {
                    instr_start(inst)?;
                }
            }
            let inst = ps_inst(k.loop_ps)?;
            if !inst.is_null() {
                instr_start(inst)?;
            }
        }
        18 => {
            host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
            let ec = ps_ec(k.loop_ps)?;
            reset_ec(ec)?;
            clear_slot(k.hit_slot)?;
            let oa = crate::agg::plan::node::ca_call(30, 5, 1, k.loop_ps, ptr::null_mut())?;
            let mut chk = CoreAArgs::default();
            chk.w[0] = 5;
            chk.s[0] = 3;
            chk.p[0] = k.loop_ps;
            chk.p[3] = oa.p[1];
            ca_op(30, &mut chk)?;
            a.flag_a = chk.b[0];
            a.ptr_a = oa.p[1];
            a.ptr_b = oa.p[2];
        }
        19 => {
            let mut slot = a.ptr_a;
            if slot_non_null(k.loop_ps, slot)? {
                let pa = crate::agg::plan::node::ca_call_b(30, 5, 2, k.loop_ps, slot, true, false)?;
                slot = pa.p[2];
            }
            let linst = ps_inst(k.loop_ps)?;
            if !linst.is_null() {
                let cnt = if slot_non_null(k.loop_ps, slot)? {
                    1.0
                } else {
                    0.0
                };
                instr_stop(linst, cnt)?;
            }
            for &w in &k.wrappers {
                let wec = ps_ec(w)?;
                reset_ec(wec)?;
                if slot_non_null(w, slot)? {
                    let pa = crate::agg::plan::node::ca_call_b(30, 5, 2, w, slot, false, false)?;
                    slot = pa.p[2];
                }
                let winst = ps_inst(w)?;
                if !winst.is_null() {
                    let cnt = if slot_non_null(w, slot)? { 1.0 } else { 0.0 };
                    instr_stop(winst, cnt)?;
                }
            }
            a.ptr_a = slot;
        }
        20 => {
            let mut e = dimcache_ent_find(&k.t);
            if !e.is_null() && unsafe { (*e).pins != 0 } {
                return Ok(());
            }
            if !e.is_null() {
                k.pin = dimcache_ent_pin(e, k.t.mcx)?;
                // SAFETY: `e` is live and pinned.
                let ent = unsafe { &mut *e };
                if dimcache_expr_changed(ent, &k.t)
                    || !dimcache_same_storage(ent, &k.t)?
                    || !dimcache_readable(&k.t, &ent.stamp)?
                {
                    ent.dead = true;
                    unsafe { dimcache_pin_release_cb(k.pin.cast()) };
                    k.pin = ptr::null_mut();
                    e = ptr::null_mut();
                }
            }
            if !e.is_null() && !unsafe { sift_cache_room(0) } {
                return Ok(());
            }
            if e.is_null() {
                if !dimcache_journal_stamp(&mut k.t)? || !dimcache_readable(&k.t, &k.t.stamp)? {
                    return Ok(());
                }
                let rcx = dimcache_read_cx_res(&mut k.t)?;
                e = dimcache_ent_new(&k.t)?;
                let ha = crate::agg::plan::node::ca_call(30, 2, 0, rcx, ptr::null_mut())?;
                unsafe { (*e).probes = ha.p[1] };
            }
            k.ent = e;
            pg_mcxt_register(k.t.mcx, probe_abort_cb, (k as *mut RsKeyedDim).cast())?;
            a.flag_a = true;
        }
        _ => {}
    }
    Ok(())
}

unsafe extern "C" fn keyed_local_drop_cb(p: *mut c_void) {
    // SAFETY: `p` was allocated by `KeyedLocalCache` in `dim::keyed_driver::run`.
    unsafe { keyed_local_drop(p) };
}

fn ps_inst(ps: *mut c_void) -> Result<*mut c_void, SiftError> {
    let a = crate::agg::plan::node::ca_call(30, 5, 3, ps, ptr::null_mut())?;
    Ok(a.p[1])
}

fn ps_ec(ps: *mut c_void) -> Result<*mut c_void, SiftError> {
    let a = crate::agg::plan::node::ca_call(30, 5, 3, ps, ptr::null_mut())?;
    Ok(a.p[2])
}

fn slot_non_null(ps: *mut c_void, slot: *mut c_void) -> Result<bool, SiftError> {
    if slot.is_null() {
        return Ok(false);
    }
    let mut a = CoreAArgs::default();
    a.w[0] = 5;
    a.s[0] = 3;
    a.p[0] = ps;
    a.p[3] = slot;
    ca_op(30, &mut a)?;
    Ok(a.b[0])
}

fn clear_slot(slot: *mut c_void) -> Result<(), SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 6;
    a.s[0] = 0;
    a.p[0] = slot;
    ca_op(30, &mut a)
}

fn reset_ec(ec: *mut c_void) -> Result<(), SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 6;
    a.s[0] = 2;
    a.p[0] = ec;
    ca_op(30, &mut a)
}

fn instr_start(inst: *mut c_void) -> Result<(), SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 6;
    a.s[0] = 3;
    a.p[0] = inst;
    ca_op(30, &mut a)
}

fn instr_stop(inst: *mut c_void, n: f64) -> Result<(), SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 6;
    a.s[0] = 4;
    a.p[0] = inst;
    a.f[0] = n;
    ca_op(30, &mut a)
}

pub(crate) fn drop_slot(slot: *mut c_void) -> Result<(), SiftError> {
    if slot.is_null() {
        return Ok(());
    }
    let mut a = CoreAArgs::default();
    a.w[0] = 6;
    a.s[0] = 5;
    a.p[0] = slot;
    ca_op(30, &mut a)
}

pub(crate) fn nestloop_params(loop_ps: *mut c_void) -> Result<*mut c_void, SiftError> {
    let a = crate::agg::plan::node::ca_call(23, 0, 0, loop_ps, ptr::null_mut())?;
    let p1 = crate::agg::plan::node::ca_call(24, 1, 0, a.p[4], ptr::null_mut())?;
    Ok(p1.p[3])
}
