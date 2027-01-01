use crate::hooks::{
    caches_sift_cache_commit as sift_cache_commit, caches_sift_cache_limit_bytes as sift_cache_limit_bytes,
    caches_sift_cache_room as sift_cache_room, note_mapped_bytes, sift_cache_cx_bytes, sift_cache_resync_context,
    sift_shm_dhash_insert_capped, sift_shm_dhash_visit, sift_shm_mem_pressure,
};
use crate::pg::NodeOpt;
use crate::plan::dim::cache::{
    DimEnt, DimPin, SiftDimTry, cache_ptr, dimcache_ent_pin, dimcache_expr_changed, dimcache_journal_stamp,
    dimcache_pin_release_cb, dimcache_readable, dimcache_same_storage,
};
use crate::plan::dim::keyed_driver::{CShmKeyedProbeKey, CShmKeyedProbeVal, CShmKeyedScope, CShmKeyedScopeKey};
use crate::plan::dim::plan::{dimcache_ent_find, dimcache_ent_new, dimcache_ent_publish, dimcache_read_cx_res};
use crate::plan::dim::registry::{expr_epoch, type_epoch};
use crate::plan::host::client::slot_has_row;
use crate::plan::node::{SIFT_FIB64, pg_mcxt_register};
use core::ffi::c_void;
use core::ptr::{self, NonNull};
use sift_abi::ffi::CSiftConnStamp;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::dim_cache_keyed::{
    ConnStamp, KEYED_SCOPE_WAYS, KeyedLocalCache, ScopeKey, ScopeSlot, ScopeUpsertPlan, apply_scope_install,
    find_scope, plan_scope_upsert,
};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::hash::hash_bytes_seeded;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg::PlanState;
const KEYED_PROBE_SHARD_CAP: u32 = 512;
use crate::plan::consts::SIFT_ADMIT_DENY_ID as SIFT_ADMIT_DENY;

pub(super) struct KeyedExec<'a> {
    pub loop_ps: PgRef<'a, PlanState>,
    pub wrappers: Vec<PgRef<'a, PlanState>>,
    pub inner: PgRef<'a, PlanState>,
    pub scratch: PgRef<'a, sift_abi::HostMemCtx>,
    pub key_slot: PgRef<'a, sift_abi::HostSlot>,
    pub hit_slot: PgRef<'a, sift_abi::HostSlot>,
}
pub struct RsKeyedDim<'a> {
    pub t: SiftDimTry,
    pub(super) exec: Option<KeyedExec<'a>>,
    pub ent: Option<NonNull<DimEnt>>,
    pub pin: Option<NonNull<DimPin>>,
    pub local_cache: Option<Box<KeyedLocalCache>>,
    pub shm_gen: u64,
    pub shm_expr_epoch: u64,
    pub shm_type_epoch: u64,
    pub shm_stamp: CSiftConnStamp,
    pub shm_active: bool,
    pub dirty: core::cell::Cell<bool>,
}
impl RsKeyedDim<'_> {
    pub(super) fn executor(&self) -> Result<&KeyedExec<'_>, SiftError> {
        self.exec.as_ref().ok_or_else(|| SiftError::invariant("keyed dimension is not open"))
    }
}
impl core::fmt::Debug for RsKeyedDim<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RsKeyedDim").field("shm_active", &self.shm_active).finish()
    }
}

#[derive(Copy, Clone, Debug)]
pub enum ShmUpsertResult {
    Raced(u64, CSiftConnStamp),
    Installed(u64, CSiftConnStamp),
}

#[derive(Copy, Clone, Debug)]
pub struct PublishGuards {
    pub shm_expr: u64,
    pub shm_type: u64,
    pub local_expr: u64,
    pub local_type: u64,
    pub readable: bool,
    pub admit_denied: bool,
}

struct ScopeLockGuard<'a> {
    ways: &'a mut [CShmKeyedScope],
}

impl ScopeLockGuard<'_> {
    fn lock(set: u32, exclusive: bool) -> Result<Self, SiftError> {
        let ways_ptr = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            // SAFETY: `sift_keyed_scope_lock` acquires the shared/exclusive scope lock and returns the ways array.
            unsafe { sift_keyed_scope_lock(set, exclusive, output, eb) }
        })?;
        // SAFETY: `ways_ptr` is either null or points to `KEYED_SCOPE_WAYS` entries held under the scope lock.
        let ways = unsafe { opt_slice_mut(ways_ptr, KEYED_SCOPE_WAYS) };
        Ok(Self { ways })
    }
}

impl Drop for ScopeLockGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: matches the lock acquired in `ScopeLockGuard::lock`.
        unsafe { sift_keyed_scope_unlock() };
    }
}

unsafe extern "C" fn probe_abort_cb(arg: *mut c_void) {
    // SAFETY: registered via `pg_mcxt_register` with live `RsKeyedDim` pointer.
    unsafe {
        if arg.is_null() {
            return;
        }
        let k = &*arg.cast::<RsKeyedDim<'_>>();
        if k.dirty.get()
            && k.pin.is_some()
            && let Some(mut entry) = k.ent
        {
            entry.as_mut().dead = true;
        }
    }
}
unsafe fn keyed_probe_store_cb(val: *mut c_void, created: bool, arg: *mut c_void) {
    if !created || val.is_null() || arg.is_null() {
        return;
    }
    // SAFETY: `arg` and `val` are valid `CShmKeyedProbeVal` slots provided by `sift_shm_dhash_insert_capped`.
    unsafe { keyed_probe_read_cb(arg, val) };
}
unsafe fn keyed_probe_read_cb(src: *mut c_void, dst: *mut c_void) {
    // SAFETY: `src` and `dst` point to valid `CShmKeyedProbeVal` storage with inline payload bytes.
    unsafe {
        let probe = src.cast::<CShmKeyedProbeVal>();
        let n = core::mem::offset_of!(CShmKeyedProbeVal, data)
            + usize::from((*probe).key_len)
            + usize::from((*probe).row_len);
        sift_pg_base::guard::copy_opt(src.cast::<u8>(), dst.cast::<u8>(), n);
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
    fn sift_keyed_table(ctx: *mut c_void, table: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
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
pub fn shm_epochs() -> Option<(u64, u64)> {
    let (mut expr, mut typ) = (0, 0);
    // SAFETY: `sift_keyed_epochs` writes two `u64` out-parameters.
    unsafe { sift_keyed_epochs(&mut expr, &mut typ) }.then_some((expr, typ))
}
pub fn keyed_shm_find(
    set: u32,
    skey_c: &CShmKeyedScopeKey,
    cur_expr: u64,
    cur_type: u64,
    type_sensitive: bool,
) -> Result<Option<(u64, CSiftConnStamp)>, SiftError> {
    let guard = ScopeLockGuard::lock(set, false)?;
    if guard.ways.len() < KEYED_SCOPE_WAYS {
        return Ok(None);
    }
    let ways: [ScopeSlot; KEYED_SCOPE_WAYS] = core::array::from_fn(|i| guard.ways[i].into());
    let skey: ScopeKey = (*skey_c).into();
    Ok(find_scope(&ways, &skey, cur_expr, cur_type, type_sensitive).map(|(generation, stamp)| {
        (generation, CSiftConnStamp { lineage: stamp.lineage, xmin: stamp.xmin, reserved: stamp.reserved })
    }))
}
pub fn keyed_extract_key<'a>(k: &'a RsKeyedDim<'_>, outer: PgRef<'_, PgNode>) -> Result<&'a [u8], SiftError> {
    let exec = k.executor()?;
    let (mut ptr, mut len) = (ptr::null(), 0u32);
    // SAFETY: `k` holds live PG executor handles and `outer` is a live outer tuple slot.
    unsafe {
        host_result!(sift_keyed_build(
            exec.loop_ps.as_ptr().cast(),
            outer.as_ptr().cast(),
            exec.key_slot.as_ptr().cast(),
            exec.scratch.as_ptr(),
            &mut ptr,
            &mut len
        ))?;
        Ok(opt_slice(ptr, len as usize))
    }
}
pub fn keyed_store_hit<'a>(k: &'a RsKeyedDim<'_>, rbytes: &[u8]) -> Result<NodeOpt<'a>, SiftError> {
    let exec = k.executor()?;
    // SAFETY: `exec.scratch` and `exec.hit_slot` are live PG handles and `rbytes` is a valid serialized row.
    unsafe {
        host_result!(sift_keyed_restore(
            exec.scratch.as_ptr(),
            rbytes.as_ptr(),
            rbytes.len() as u32,
            exec.hit_slot.as_ptr().cast()
        ))?;
        Ok(PgRef::from_raw(exec.hit_slot.as_ptr().cast()))
    }
}
pub fn keyed_run_inner<'a>(k: &'a RsKeyedDim<'_>) -> Result<(NodeOpt<'a>, Option<&'a [u8]>, bool), SiftError> {
    let exec = k.executor()?;
    let mut slot: *mut c_void = ptr::null_mut();
    // SAFETY: `k` holds live PG executor handles for rescanning and flattening the inner tuple.
    unsafe {
        host_result!(sift_keyed_rescan(
            exec.loop_ps.as_ptr().cast(),
            exec.inner.as_ptr().cast(),
            exec.key_slot.as_ptr().cast(),
            &mut slot
        ))?;
        let skip_keep = !k.shm_active && k.ent.is_some_and(|e| e.as_ref().dead);
        let row = if slot_has_row(slot.cast()) && !skip_keep {
            let (mut ptr, mut len) = (ptr::null(), 0u32);
            host_result!(sift_keyed_flatten(slot, exec.scratch.as_ptr(), &mut ptr, &mut len))?;
            (!ptr.is_null()).then(|| opt_slice(ptr, len as usize))
        } else {
            None
        };
        Ok((PgRef::from_raw(slot.cast()), row, skip_keep))
    }
}
pub fn keyed_publish_guards(k: &RsKeyedDim<'_>) -> Result<Option<PublishGuards>, SiftError> {
    let Some((shm_expr, shm_type)) = shm_epochs() else {
        return Ok(None);
    };
    let readable = dimcache_readable(&k.t, &k.shm_stamp)?;
    let admit_denied = (sift_shm_mem_pressure(0) as u32) == SIFT_ADMIT_DENY;
    Ok(Some(PublishGuards {
        shm_expr,
        shm_type,
        local_expr: expr_epoch(),
        local_type: type_epoch(),
        readable,
        admit_denied,
    }))
}
pub fn keyed_close_fallback(k: &mut RsKeyedDim<'_>) -> Result<(), SiftError> {
    if k.dirty.get()
        && let Some(mut entry) = k.ent
    {
        // SAFETY: `k.ent` is pinned or newly created for this keyed read.
        let ent = unsafe { entry.as_mut() };
        if !ent.dead {
            if dimcache_expr_changed(ent, &k.t) || !dimcache_readable(&k.t, &ent.stamp)? {
                ent.dead = true;
            } else if k.pin.is_none() {
                let _ = dimcache_ent_publish(&k.t, ent)?;
            }
        }
    }
    k.dirty.set(false);
    Ok(())
}
pub fn keyed_hash_key(bytes: &[u8]) -> (u64, u64) {
    (hash_bytes_seeded(bytes, 0), hash_bytes_seeded(bytes, SIFT_FIB64))
}
pub fn keyed_next_start(k: &RsKeyedDim<'_>) -> Result<(), SiftError> {
    let exec = k.executor()?;
    // SAFETY: `exec.loop_ps` and `exec.wrappers` are live PG PlanState pointers.
    unsafe {
        host_result!(sift_keyed_start(exec.loop_ps.as_ptr().cast(), exec.wrappers.as_ptr().cast(), exec.wrappers.len()))
    }
}
pub fn keyed_next_outer<'a>(k: &'a RsKeyedDim<'_>) -> Result<Option<(PgRef<'a, PgNode>, NodeOpt<'a>)>, SiftError> {
    let exec = k.executor()?;
    let (mut outer, mut empty) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: `exec.loop_ps` and `exec.hit_slot` are live PG executor pointers.
    unsafe {
        host_result!(sift_keyed_outer(
            exec.loop_ps.as_ptr().cast(),
            exec.hit_slot.as_ptr().cast(),
            &mut outer,
            &mut empty
        ))?;
        if !slot_has_row(outer.cast()) {
            return Ok(None);
        }
        Ok(PgRef::from_raw(outer.cast()).map(|o| (o, PgRef::from_raw(empty.cast()))))
    }
}
pub fn keyed_next_finish(k: &RsKeyedDim<'_>, inner_slot: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let exec = k.executor()?;
    let mut slot: *mut c_void = inner_slot.map_or(ptr::null_mut(), |s| s.as_ptr().cast());
    // SAFETY: `exec.loop_ps`, `exec.wrappers`, and `inner_slot` are live PG executor pointers.
    unsafe {
        host_result!(sift_keyed_project(
            exec.loop_ps.as_ptr().cast(),
            exec.wrappers.as_ptr().cast(),
            exec.wrappers.len(),
            &mut slot
        ))
    }?;
    Ok(slot.cast())
}
pub fn keyed_readable(k: &RsKeyedDim<'_>, stamp: &CSiftConnStamp) -> Result<bool, SiftError> {
    dimcache_readable(&k.t, stamp)
}
pub fn keyed_fallback_open(k: &mut RsKeyedDim<'_>) -> Result<bool, SiftError> {
    // SAFETY: `k.t.mcx` and `DimEnt` cache entries are managed in backend-local cache memory contexts.
    unsafe {
        let mut e = dimcache_ent_find(&k.t);
        if e.is_some_and(|entry| entry.as_ref().pins != 0) {
            return Ok(false);
        }
        let mcx =
            PgRef::from_raw(cache_ptr(k.t.mcx)).ok_or_else(|| SiftError::invalid("sift: null keyed dim context"))?;
        if let Some(mut entry) = e {
            let ent = entry.as_mut();
            let pin = dimcache_ent_pin(ent, mcx)?;
            k.pin = Some(pin);
            if dimcache_expr_changed(ent, &k.t)
                || !dimcache_same_storage(ent, &k.t)?
                || !dimcache_readable(&k.t, &ent.stamp)?
            {
                ent.dead = true;
                dimcache_pin_release_cb(pin.as_ptr().cast());
                k.pin = None;
                e = None;
            }
        }
        if e.is_some() && !sift_cache_room(0)? {
            return Ok(false);
        }
        if e.is_none() {
            if !dimcache_journal_stamp(&mut k.t)? || !dimcache_readable(&k.t, &k.t.stamp)? {
                return Ok(false);
            }
            let rcx = dimcache_read_cx_res(&mut k.t)?;
            let mut entry = dimcache_ent_new(&k.t)?;
            let mut probes = ptr::null_mut();
            host_result!(sift_keyed_table(rcx.as_ptr().cast(), &mut probes))?;
            entry.as_mut().probes = NonNull::new(probes.cast());
            e = Some(entry);
        }
        k.ent = e;
        pg_mcxt_register(cache_ptr(k.t.mcx), probe_abort_cb, PgRef::from_raw(core::ptr::from_mut(k).cast()))?;
        Ok(true)
    }
}
pub fn keyed_stamp(k: &mut RsKeyedDim<'_>) -> Result<bool, SiftError> {
    Ok(dimcache_journal_stamp(&mut k.t)? && dimcache_readable(&k.t, &k.t.stamp)?)
}
pub fn keyed_shm_upsert(
    k: &RsKeyedDim<'_>,
    set: u32,
    skey_c: &CShmKeyedScopeKey,
    cur_expr: u64,
    cur_type: u64,
    type_sensitive: bool,
    stale_gen: u64,
) -> Result<Option<ShmUpsertResult>, SiftError> {
    let guard = ScopeLockGuard::lock(set, true)?;
    if guard.ways.len() < KEYED_SCOPE_WAYS {
        return Ok(None);
    }
    let ways: [ScopeSlot; KEYED_SCOPE_WAYS] = core::array::from_fn(|i| guard.ways[i].into());
    let skey: ScopeKey = (*skey_c).into();
    match plan_scope_upsert(&ways, &skey, cur_expr, cur_type, type_sensitive, stale_gen) {
        ScopeUpsertPlan::CheckRaced { raced_gen, raced_stamp } => Ok(Some(ShmUpsertResult::Raced(
            raced_gen,
            CSiftConnStamp { lineage: raced_stamp.lineage, xmin: raced_stamp.xmin, reserved: raced_stamp.reserved },
        ))),
        ScopeUpsertPlan::Install { way, replace_key } => {
            let (mut new_gen, mut tick) = (0, 0);
            // SAFETY: `sift_keyed_generation` writes two `u64` out-parameters.
            unsafe { sift_keyed_generation(&mut new_gen, &mut tick) };
            let mut slot: ScopeSlot = guard.ways[way].into();
            apply_scope_install(sift_agg_vexpr::dim_cache_keyed::ApplyScopeInstallArgs {
                slot: &mut slot,
                skey,
                replace_key,
                new_gen,
                cur_expr,
                cur_type,
                stamp: ConnStamp { lineage: k.t.stamp.lineage, xmin: k.t.stamp.xmin, reserved: k.t.stamp.reserved },
                tick,
            });
            guard.ways[way] = slot.into();
            Ok(Some(ShmUpsertResult::Installed(new_gen, k.t.stamp)))
        }
    }
}
pub fn keyed_shm_lookup(pkey: &CShmKeyedProbeKey, phash: u64) -> Option<CShmKeyedProbeVal> {
    let mut pval = CShmKeyedProbeVal::default();
    // SAFETY: `sift_keyed_probes()` returns the attached shared dhash; `pkey` and `pval` are valid stack values.
    let found = unsafe {
        let out = (&raw mut pval).cast();
        let read = &mut |value: &[core::cell::Cell<u8>]| keyed_probe_read_cb(value.as_ptr().cast_mut().cast(), out);
        let key = sift_pg_base::guard::opt_slice(core::ptr::from_ref(pkey).cast(), size_of_val(pkey));
        sift_shm_dhash_visit(&*sift_keyed_probes().cast(), key, phash, read)
    };
    found.then_some(pval)
}
pub fn keyed_shm_insert(pkey: &CShmKeyedProbeKey, phash: u64, pval: &CShmKeyedProbeVal) {
    // SAFETY: `sift_keyed_probes()` returns the attached shared dhash; `pkey` and `pval` are valid stack values.
    unsafe {
        let (probes, val) = (&*sift_keyed_probes().cast(), core::ptr::from_ref(pval).cast_mut().cast());
        let store = &mut |value: &[core::cell::Cell<u8>], created| {
            keyed_probe_store_cb(value.as_ptr().cast_mut().cast(), created, val)
        };
        let key = sift_pg_base::guard::opt_slice(core::ptr::from_ref(pkey).cast(), size_of_val(pkey));
        let _ = sift_shm_dhash_insert_capped(probes, key, phash, KEYED_PROBE_SHARD_CAP, store);
    }
}
pub fn keyed_shm_note_bytes() -> Result<(), SiftError> {
    // SAFETY: `sift_keyed_size` and `sift_dsm_note_mapped_bytes` read/report shared memory usage.
    unsafe {
        let bytes = sift_pg_base::guard::host_out(0, |output, eb| sift_keyed_size(output, eb))?;
        note_mapped_bytes(c"sift_keyed_dim_1", bytes);
    }
    Ok(())
}
pub fn keyed_local_probe_find<'a>(k: &'a RsKeyedDim<'_>, kbytes: &[u8]) -> Result<Option<NodeOpt<'a>>, SiftError> {
    let exec = k.executor()?;
    let (mut found, mut result) = (false, ptr::null_mut());
    // SAFETY: `k.ent` is pinned for this fallback keyed read and `kbytes` is the extracted key.
    unsafe {
        let probes =
            k.ent.and_then(|e| e.as_ref().probes).ok_or_else(|| SiftError::invariant("missing keyed probes"))?;
        host_result!(sift_keyed_find(
            probes.as_ptr().cast(),
            kbytes.as_ptr(),
            exec.hit_slot.as_ptr().cast(),
            &mut found,
            &mut result
        ))?;
        Ok(found.then(|| PgRef::from_raw(result.cast())))
    }
}
pub fn keyed_local_probe_keep(k: &RsKeyedDim<'_>, kbytes: &[u8], rbytes: Option<&[u8]>) -> Result<(), SiftError> {
    let (rptr, rlen) = match rbytes {
        Some(b) => (b.as_ptr(), b.len() as u32),
        None => (ptr::null(), 0),
    };
    // SAFETY: `k.ent` is pinned for this fallback keyed read and `kbytes`/`rbytes` are valid slices.
    unsafe {
        let mut entry = k.ent.ok_or_else(|| SiftError::invariant("missing keyed entry"))?;
        let e = entry.as_mut();
        let before = sift_cache_cx_bytes(cache_ptr(e.cx));
        let limit = sift_cache_limit_bytes();
        if (kbytes.len() + rlen as usize) <= limit && before <= limit {
            k.dirty.set(true);
            host_result!(sift_keyed_insert(
                cache_ptr(e.probes).cast(),
                cache_ptr(e.cx).cast(),
                kbytes.as_ptr(),
                kbytes.len() as u32,
                rptr,
                rlen
            ))?;
            let after = sift_cache_cx_bytes(cache_ptr(e.cx));
            if before != after {
                if k.pin.is_some() {
                    sift_cache_resync_context(cache_ptr(e.cx));
                    e.dead = !sift_cache_commit()?;
                } else {
                    e.dead = after > limit;
                }
            }
        }
    }
    Ok(())
}

pub fn drop_slot(slot: *mut sift_abi::HostSlot) -> Result<(), SiftError> {
    if !slot.is_null() {
        crate::plan::host::pg::drop_slot(slot.cast())?;
    }
    Ok(())
}
pub fn nestloop_params(loop_ps: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let a = crate::plan::node::snapshot::plan_state(loop_ps, false)?;
    let p1 = crate::plan::node::snapshot::plan_details(a.plan)?;
    Ok(p1.secondary)
}
pub fn shm_bump_expr() {
    // SAFETY: increments backend-visible shared expression epoch.
    unsafe { sift_keyed_bump_expr() }
}
pub fn shm_bump_type() {
    // SAFETY: increments backend-visible shared type epoch.
    unsafe { sift_keyed_bump_type() }
}
pub fn shm_attach(create: bool) -> Result<bool, SiftError> {
    // SAFETY: attaches (or creates) the shared keyed dimension cache segment.
    sift_pg_base::guard::host_out(false, |output, eb| unsafe { sift_keyed_attach(create, output, eb) })
}
