use crate::c::sift_host_hash_bytes_ext;
use crate::hooks::{
    caches_sift_cache_commit as sift_cache_commit,
    caches_sift_cache_limit_bytes as sift_cache_limit_bytes,
    caches_sift_cache_room as sift_cache_room, sift_cache_cx_bytes,
};
use crate::hooks::{sift_cache_resync_context, sift_dsm_note_mapped_bytes, sift_shm_mem_pressure};
use crate::hooks::{sift_shm_dhash_insert_capped, sift_shm_dhash_visit};
use crate::plan::dim::cache::{
    DimEnt, DimPin, SiftDimTry, dimcache_ent_pin, dimcache_expr_changed, dimcache_journal_stamp,
    dimcache_pin_release_cb, dimcache_readable, dimcache_same_storage,
};
use crate::plan::dim::keyed_driver::{
    CDkArgs, CShmKeyedProbeVal, CShmKeyedScope, keyed_local_drop,
};
use crate::plan::dim::plan::{
    dimcache_ent_find, dimcache_ent_new, dimcache_ent_publish, dimcache_read_cx_res,
};
use crate::plan::dim::registry::{expr_epoch, type_epoch};
use crate::plan::host::client::slot_has_row;
use crate::plan::node::{OwnedSlot, SIFT_FIB64, pg_mcxt_register};
use core::ffi::c_void;
use core::ptr;
use sift_abi::ffi::CSiftConnStamp;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::dim_cache_keyed::{
    KEYED_SCOPE_WAYS, ScopeKey, ScopeSlot, apply_scope_install, find_scope, plan_scope_upsert,
};
use sift_host::SiftError;
use sift_pg_base::host_result;
const KEYED_PROBE_SHARD_CAP: u32 = 512;
use crate::plan::consts::SIFT_ADMIT_DENY_ID as SIFT_ADMIT_DENY;
pub struct RsKeyedDim {
    pub t: SiftDimTry,
    pub loop_ps: *mut sift_abi::PgNode,
    pub wrappers: Vec<*mut sift_abi::PgNode>,
    pub inner: *mut sift_abi::PgNode,
    pub ent: *mut DimEnt,
    pub pin: *mut DimPin,
    pub local_cache: *mut sift_abi::PgNode,
    pub scratch: *mut sift_abi::HostMemCtx,
    pub key_slot: *mut sift_abi::PgNode,
    pub hit_slot: *mut sift_abi::PgNode,
    pub shm_gen: u64,
    pub shm_expr_epoch: u64,
    pub shm_type_epoch: u64,
    pub shm_stamp: CSiftConnStamp,
    pub shm_active: bool,
    pub dirty: bool,
    pub _owned: *mut OwnedSlot,
}
impl core::fmt::Debug for RsKeyedDim {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RsKeyedDim")
            .field("shm_active", &self.shm_active)
            .finish()
    }
}
pub unsafe extern "C" fn drop_rs_keyed_dim(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<RsKeyedDim>()) });
    }
}
unsafe extern "C" fn probe_abort_cb(arg: *mut c_void) {
    unsafe {
        if arg.is_null() {
            return;
        }
        let k = &*arg.cast::<RsKeyedDim>();
        if k.dirty && !k.pin.is_null() && !k.ent.is_null() {
            (*k.ent).dead = true;
        }
    }
}
unsafe extern "C" fn keyed_probe_store_cb(val: *mut c_void, created: bool, arg: *mut c_void) {
    if !created || val.is_null() || arg.is_null() {
        return;
    }
    unsafe { keyed_probe_read_cb(arg, val) };
}
unsafe extern "C" fn keyed_probe_read_cb(src: *mut c_void, dst: *mut c_void) {
    unsafe {
        let probe = src.cast::<CShmKeyedProbeVal>();
        let n = core::mem::offset_of!(CShmKeyedProbeVal, data)
            + usize::from((*probe).key_len)
            + usize::from((*probe).row_len);
        ptr::copy_nonoverlapping(src.cast::<u8>(), dst.cast::<u8>(), n);
    }
}
unsafe extern "C" {
    pub(super) fn sift_keyed_slots(
        params: *mut c_void,
        inner: *mut c_void,
        key: *mut *mut c_void,
        hit: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_keyed_table(
        ctx: *mut c_void,
        table: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_keyed_find(
        table: *mut c_void,
        bytes: *const u8,
        slot: *mut c_void,
        found: *mut bool,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_keyed_insert(
        table: *mut c_void,
        ctx: *mut c_void,
        bytes: *const u8,
        len: u32,
        row: *const u8,
        size: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_keyed_build(
        loop_ps: *mut c_void,
        outer: *mut c_void,
        key: *mut c_void,
        scratch: *mut sift_abi::HostMemCtx,
        bytes: *mut *const u8,
        len: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_keyed_restore(
        scratch: *mut sift_abi::HostMemCtx,
        bytes: *const u8,
        len: u32,
        slot: *mut sift_abi::HostSlot,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_keyed_rescan(
        loop_ps: *mut c_void,
        inner: *mut c_void,
        key: *mut c_void,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_keyed_flatten(
        slot: *mut c_void,
        scratch: *mut sift_abi::HostMemCtx,
        bytes: *mut *const u8,
        len: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_keyed_attach(create: bool, attached: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_keyed_bump_expr();
    fn sift_keyed_bump_type();
    fn sift_keyed_probes() -> *mut c_void;
    fn sift_keyed_size(bytes: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_keyed_epochs(expr: *mut u64, typ: *mut u64) -> bool;
    fn sift_keyed_generation(generation: *mut u64, tick: *mut u64);
    fn sift_keyed_scope_lock(
        set: u32,
        exclusive: bool,
        ways: *mut *mut CShmKeyedScope,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_keyed_scope_unlock();
    fn sift_keyed_start(
        ps: *mut c_void,
        wrappers: *const *mut c_void,
        count: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_keyed_outer(
        ps: *mut c_void,
        hit: *mut c_void,
        outer: *mut *mut c_void,
        empty: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_keyed_project(
        ps: *mut c_void,
        wrappers: *const *mut c_void,
        count: usize,
        slot: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub fn shm_bump_expr() {
    unsafe { sift_keyed_bump_expr() }
}
pub fn shm_bump_type() {
    unsafe { sift_keyed_bump_type() }
}
pub fn shm_attach(create: bool) -> Result<bool, SiftError> {
    sift_pg_base::guard::host_out(false, |output, eb| unsafe {
        sift_keyed_attach(create, output, eb)
    })
}
fn shm_lock(set: u32, exclusive: bool) -> Result<*mut CShmKeyedScope, SiftError> {
    sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        sift_keyed_scope_lock(set, exclusive, output, eb)
    })
}
pub fn shm_epochs() -> Option<(u64, u64)> {
    let (mut expr, mut typ) = (0, 0);
    unsafe { sift_keyed_epochs(&mut expr, &mut typ) }.then_some((expr, typ))
}
pub fn keyed_shm_find(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let ways_ptr = shm_lock(a.u32_a, false)?;
            let ways_c = core::slice::from_raw_parts(ways_ptr, KEYED_SCOPE_WAYS);
            let ways: [ScopeSlot; KEYED_SCOPE_WAYS] = core::array::from_fn(|i| ways_c[i].into());
            let skey: ScopeKey = a.skey.into();
            let found = find_scope(&ways, &skey, a.u64_a, a.u64_b, a.flag_a);
            sift_keyed_scope_unlock();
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
        Ok(())
    }
}
pub fn keyed_extract_key(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            host_result!(sift_keyed_build(
                k.loop_ps.cast(),
                a.ptr_a,
                k.key_slot.cast(),
                k.scratch,
                &mut a.bytes_a,
                &mut a.u32_a
            ))?;
        }
        Ok(())
    }
}
pub fn keyed_store_hit(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            sift_pg_base::host_result!(sift_keyed_restore(
                k.scratch,
                a.bytes_a,
                a.u32_a,
                k.hit_slot.cast()
            ))?;
            a.ptr_a = k.hit_slot.cast();
        }
        Ok(())
    }
}
pub fn keyed_run_inner(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            sift_pg_base::host_result!(sift_keyed_rescan(
                k.loop_ps.cast(),
                k.inner.cast(),
                k.key_slot.cast(),
                &mut a.ptr_a
            ))?;
            a.flag_b = !k.shm_active && !k.ent.is_null() && (*k.ent).dead;
            if slot_has_row(a.ptr_a.cast()) && !a.flag_b {
                sift_pg_base::host_result!(sift_keyed_flatten(
                    a.ptr_a,
                    k.scratch,
                    &mut a.bytes_a,
                    &mut a.u32_a
                ))?;
            }
        }
        Ok(())
    }
}
pub fn keyed_publish_guards(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            let epochs = shm_epochs();
            a.flag_a = epochs.is_some();
            if let Some((se, st)) = epochs {
                a.u64_a = se;
                a.u64_b = st;
                a.u64_c = expr_epoch();
                a.pkey.generation = type_epoch();
                a.flag_b = dimcache_readable(&k.t, &k.shm_stamp)?;
                a.flag_c = (sift_shm_mem_pressure(0) as u32) == SIFT_ADMIT_DENY;
            }
        }
        Ok(())
    }
}
pub fn keyed_close_fallback(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            if k.dirty && !k.ent.is_null() {
                let ent = &mut *k.ent;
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
        Ok(())
    }
}
pub fn keyed_hash_key(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        {
            a.u64_a = sift_host_hash_bytes_ext(a.bytes_a, a.u32_a as usize, 0);
            a.u64_b = sift_host_hash_bytes_ext(a.bytes_a, a.u32_a as usize, SIFT_FIB64);
        }
        Ok(())
    }
}
pub fn keyed_setup_shm_local(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            pg_mcxt_register(k.t.mcx, keyed_local_drop_cb, a.ptr_a.cast())?;
        }
        Ok(())
    }
}
pub fn keyed_next_start(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            sift_pg_base::host_result!(sift_keyed_start(
                k.loop_ps.cast(),
                k.wrappers.as_ptr().cast(),
                k.wrappers.len()
            ))?;
        }
        Ok(())
    }
}
pub fn keyed_next_outer(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            sift_pg_base::host_result!(sift_keyed_outer(
                k.loop_ps.cast(),
                k.hit_slot.cast(),
                &mut a.ptr_a,
                &mut a.ptr_b
            ))?;
            a.flag_a = slot_has_row(a.ptr_a.cast());
        }
        Ok(())
    }
}
pub fn keyed_next_finish(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            host_result!(sift_keyed_project(
                k.loop_ps.cast(),
                k.wrappers.as_ptr().cast(),
                k.wrappers.len(),
                &mut a.ptr_a
            ))?;
        }
        Ok(())
    }
}
pub fn keyed_readable(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            a.flag_b = dimcache_readable(&k.t, &a.stamp)?;
        }
        Ok(())
    }
}
pub fn keyed_fallback_open(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            let mut e = dimcache_ent_find(&k.t);
            if !e.is_null() && (*e).pins != 0 {
                return Ok(());
            }
            if !e.is_null() {
                k.pin = dimcache_ent_pin(e, k.t.mcx)?;
                let ent = &mut *e;
                if dimcache_expr_changed(ent, &k.t)
                    || !dimcache_same_storage(ent, &k.t)?
                    || !dimcache_readable(&k.t, &ent.stamp)?
                {
                    ent.dead = true;
                    dimcache_pin_release_cb(k.pin.cast());
                    k.pin = ptr::null_mut();
                    e = ptr::null_mut();
                }
            }
            if !e.is_null() && !sift_cache_room(0) {
                return Ok(());
            }
            if e.is_null() {
                if !dimcache_journal_stamp(&mut k.t)? || !dimcache_readable(&k.t, &k.t.stamp)? {
                    return Ok(());
                }
                let rcx = dimcache_read_cx_res(&mut k.t)?;
                e = dimcache_ent_new(&k.t)?;
                host_result!(sift_keyed_table(rcx.cast(), (&raw mut (*e).probes).cast()))?;
            }
            k.ent = e;
            pg_mcxt_register(k.t.mcx, probe_abort_cb, core::ptr::from_mut(k).cast())?;
            a.flag_a = true;
        }
        Ok(())
    }
}
pub fn keyed_stamp(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            a.flag_b = dimcache_journal_stamp(&mut k.t)? && dimcache_readable(&k.t, &k.t.stamp)?;
        }
        Ok(())
    }
}
pub fn keyed_shm_upsert(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            let ways_ptr = shm_lock(a.u32_a, true)?;
            let ways_c = core::slice::from_raw_parts_mut(ways_ptr, KEYED_SCOPE_WAYS);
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
                    let (mut new_gen, mut tick) = (0, 0);
                    sift_keyed_generation(&mut new_gen, &mut tick);
                    a.u64_c = new_gen;
                    a.stamp = k.t.stamp;
                    let mut slot: ScopeSlot = ways_c[way].into();
                    apply_scope_install(sift_agg_vexpr::dim_cache_keyed::ApplyScopeInstallArgs {
                        slot: &mut slot,
                        skey,
                        replace_key,
                        new_gen,
                        cur_expr: a.u64_a,
                        cur_type: a.u64_b,
                        stamp: sift_agg_vexpr::dim_cache_keyed::ConnStamp {
                            lineage: k.t.stamp.lineage,
                            xmin: k.t.stamp.xmin,
                            reserved: k.t.stamp.reserved,
                        },
                        tick,
                    });
                    ways_c[way] = slot.into();
                }
            }
            sift_keyed_scope_unlock();
        }
        Ok(())
    }
}
pub fn keyed_shm_lookup(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        {
            a.flag_b = sift_shm_dhash_visit(
                sift_keyed_probes(),
                (&raw const a.pkey).cast(),
                a.u64_a,
                Some(keyed_probe_read_cb),
                (&raw mut a.pval).cast(),
            );
        }
        Ok(())
    }
}
pub fn keyed_shm_insert(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let _ = sift_shm_dhash_insert_capped(
                sift_keyed_probes().cast(),
                (&raw const a.pkey).cast(),
                a.u64_a,
                KEYED_PROBE_SHARD_CAP,
                Some(keyed_probe_store_cb),
                (&raw mut a.pval).cast(),
            );
        }
        Ok(())
    }
}
pub fn keyed_shm_note_bytes() -> Result<(), SiftError> {
    unsafe {
        {
            let bytes = sift_pg_base::guard::host_out(0, |output, eb| sift_keyed_size(output, eb))?;
            sift_dsm_note_mapped_bytes(c"sift_keyed_dim_1".as_ptr(), bytes);
        }
        Ok(())
    }
}
pub fn keyed_local_probe_find(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            let probes = (*k.ent).probes;
            host_result!(sift_keyed_find(
                probes.cast(),
                a.bytes_a,
                k.hit_slot.cast(),
                &mut a.flag_b,
                &mut a.ptr_a
            ))?;
        }
        Ok(())
    }
}
pub fn keyed_local_probe_keep(a: &mut CDkArgs) -> Result<(), SiftError> {
    unsafe {
        let k = &mut *a.k.cast::<RsKeyedDim>();
        {
            let e = &mut *k.ent;
            let before = sift_cache_cx_bytes(e.cx);
            let limit = sift_cache_limit_bytes();
            if (a.u32_a as usize + a.u32_b as usize) <= limit && before <= limit {
                k.dirty = true;
                host_result!(sift_keyed_insert(
                    e.probes.cast(),
                    e.cx.cast(),
                    a.bytes_a,
                    a.u32_a,
                    a.bytes_b,
                    a.u32_b
                ))?;
                let after = sift_cache_cx_bytes(e.cx);
                if before != after {
                    if !k.pin.is_null() {
                        sift_cache_resync_context(e.cx);
                        e.dead = !sift_cache_commit();
                    } else {
                        e.dead = after > limit;
                    }
                }
            }
        }
        Ok(())
    }
}

unsafe extern "C" fn keyed_local_drop_cb(p: *mut c_void) {
    unsafe { keyed_local_drop(p.cast()) };
}
pub fn drop_slot(slot: *mut sift_abi::HostSlot) -> Result<(), SiftError> {
    if slot.is_null() {
        return Ok(());
    }
    unsafe {
        sift_pg_agg_abi::pwt_pg_leaves::c_try(|| {
            sift_pg_agg_exec::abi::pg_sys::ExecDropSingleTupleTableSlot(slot)
        })
    }
}
pub fn nestloop_params(loop_ps: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let a = crate::plan::node::snapshot::plan_state(loop_ps, false)?;
    let p1 = crate::plan::node::snapshot::plan_details(a.plan)?;
    Ok(p1.secondary)
}
