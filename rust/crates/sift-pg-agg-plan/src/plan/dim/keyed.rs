use crate::hooks::{
    cachebudget_evict_sift_cache_limit_bytes as sift_cache_limit_bytes, caches_sift_cache_commit as sift_cache_commit,
    caches_sift_cache_room as sift_cache_room, note_mapped_bytes, sift_cache_cx_bytes, sift_cache_resync_context,
    sift_shm_dhash_insert_capped, sift_shm_dhash_visit, sift_shm_mem_pressure,
};
use crate::pg::NodeOpt;
use crate::plan::common::StoredHandle;
use crate::plan::dim::cache::{
    DimEnt, DimPin, SiftDimTry, dimcache_ent_pin, dimcache_expr_changed, dimcache_journal_stamp,
    dimcache_pin_release_cb, dimcache_readable, dimcache_same_storage,
};
use crate::plan::dim::keyed_driver::{CShmKeyedProbeKey, CShmKeyedProbeVal, CShmKeyedScope, CShmKeyedScopeKey};
use crate::plan::dim::plan::{dimcache_ent_find, dimcache_ent_new, dimcache_ent_publish, dimcache_read_cx_res};
use crate::plan::dim::registry::{expr_epoch, type_epoch};
use crate::plan::host::client::slot_has_row;
use crate::plan::node::SIFT_FIB64;
use core::ffi::c_void;
use core::ptr::{self, NonNull};
use sift_abi::ffi::CSiftConnStamp;
use sift_agg_vexpr::dim_cache_keyed::{
    ConnStamp, KEYED_SCOPE_WAYS, KeyedLocalCache, ScopeKey, ScopeSlot, ScopeUpsertPlan, apply_scope_install,
    find_scope, plan_scope_upsert,
};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::hash::hash_bytes_seeded;
use sift_pg_base::pg::McxtOps as _;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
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
        let ways_ptr = crate::hooks::keyed_shm_scope_lock(set, exclusive)?.cast::<CShmKeyedScope>();
        // SAFETY: `ways_ptr` is either null or points to `KEYED_SCOPE_WAYS` entries held under the scope lock.
        let ways = unsafe { opt_slice_mut(ways_ptr, KEYED_SCOPE_WAYS) };
        Ok(Self { ways })
    }
}

impl Drop for ScopeLockGuard<'_> {
    fn drop(&mut self) {
        crate::hooks::keyed_shm_scope_unlock();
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
fn probe_bytes(probe: &CShmKeyedProbeVal) -> usize {
    core::mem::offset_of!(CShmKeyedProbeVal, data) + usize::from(probe.key_len) + usize::from(probe.row_len)
}
#[repr(C)]
struct KeyedProbeEntry {
    key: sift_pg_sys::pg::MinimalTuple,
    row: sift_pg_sys::pg::MinimalTuple,
}

const PG_HASH_FUNCTION: core::ffi::c_int = 0x0040;
const PG_HASH_COMPARE: core::ffi::c_int = 0x0080;

unsafe extern "C-unwind" fn keyed_probe_hash(k: *const c_void, _sz: usize) -> u32 {
    // SAFETY: `k` points to a `MinimalTuple` pointer whose `t_len` bytes are readable.
    unsafe {
        let tup = *k.cast::<sift_pg_sys::pg::MinimalTuple>();
        sift_pg_sys::pg::hash_bytes(tup.cast(), (*tup).t_len as core::ffi::c_int)
    }
}

unsafe extern "C-unwind" fn keyed_probe_cmp(a: *const c_void, b: *const c_void, _sz: usize) -> core::ffi::c_int {
    // SAFETY: `a` and `b` point to `MinimalTuple` pointers whose `t_len` bytes are readable.
    unsafe {
        let l = *a.cast::<sift_pg_sys::pg::MinimalTuple>();
        let r = *b.cast::<sift_pg_sys::pg::MinimalTuple>();
        let llen = (*l).t_len as usize;
        if llen != (*r).t_len as usize {
            return 1;
        }
        core::ffi::c_int::from(opt_slice(l.cast::<u8>(), llen) != opt_slice(r.cast::<u8>(), llen))
    }
}

pub(super) fn create_keyed_slots(
    params: *mut sift_pg_sys::pg::List,
    inner: *mut PlanState,
) -> Result<(*mut sift_pg_sys::pg::TupleTableSlot, *mut sift_pg_sys::pg::TupleTableSlot), SiftError> {
    use sift_pg_sys::pg;
    // SAFETY: `params` is a `List` of `NestLoopParam` and `inner` is a live `PlanState`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let mut fixed = false;
            let ops = pg::ExecGetResultSlotOps(inner, &raw mut fixed);
            let hit = pg::MakeSingleTupleTableSlot(
                pg::CreateTupleDescCopy(pg::ExecGetResultType(inner)),
                if ops.is_null() { &raw const pg::TTSOpsVirtual } else { ops },
            );
            let list = sift_pg_base::pg::borrow::PgListRef::<pg::NestLoopParam>::from_raw(params.cast());
            let n = list.len() as core::ffi::c_int;
            let desc = pg::tuple_desc(n, |td| {
                for (idx, param) in list.iter().flatten().enumerate() {
                    let v = &*(*param.as_ptr()).paramval;
                    pg::TupleDescInitEntry(td, (idx + 1) as i16, ptr::null(), v.vartype, v.vartypmod, 0);
                }
            });
            let key = pg::MakeSingleTupleTableSlot(desc, &raw const pg::TTSOpsVirtual);
            (key, hit)
        })
    }
}

/// # Safety
/// `slot` must be a live populated `TupleTableSlot` and `CurrentMemoryContext` must be the target scratch context.
unsafe fn keyed_tuple(slot: *mut sift_pg_sys::pg::TupleTableSlot) -> sift_pg_sys::pg::MinimalTuple {
    use sift_pg_sys::pg;
    // SAFETY: `slot` is a live `TupleTableSlot` with `natts` valid attribute slots.
    unsafe {
        let d = (*slot).tts_tupleDescriptor;
        let natts = (*d).natts as usize;
        let vals = pg::palloc(natts * size_of::<pg::Datum>()).cast::<pg::Datum>();
        let src_vals = (*slot).tts_values;
        let isnull = (*slot).tts_isnull;
        for i in 0..natts {
            let v = *src_vals.add(i);
            let is_n = *isnull.add(i);
            let attlen = (*pg::TupleDescAttr(d, i)).attlen;
            *vals.add(i) =
                if !is_n && attlen == -1 { pg::pg_detoast_datum(v as *mut pg::varlena) as pg::Datum } else { v };
        }
        pg::form_minimal_tuple(d, vals, isnull)
    }
}

pub fn shm_epochs() -> Option<(u64, u64)> {
    crate::hooks::keyed_shm_epochs()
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
pub fn keyed_extract_key<'a>(k: &'a RsKeyedDim<'_>, outer: PgRef<'_, sift_abi::PgNode>) -> Result<&'a [u8], SiftError> {
    use sift_pg_sys::pg;
    let exec = k.executor()?;
    // SAFETY: `k` holds live PG executor handles and `outer` is a live outer tuple slot.
    unsafe {
        let (ptr, len) = sift_pg_base::pg::pg_try_call(|| {
            let plan = &*(*exec.loop_ps.as_ptr()).plan.cast::<pg::NestLoop>();
            let key = &*exec.key_slot.as_ptr().cast::<pg::TupleTableSlot>();
            let outer_slot = outer.as_ptr().cast::<pg::TupleTableSlot>();
            let scratch = exec.scratch.as_ptr().cast::<pg::MemoryContextData>();
            pg::MemoryContextReset(scratch);
            let params = sift_pg_base::pg::borrow::PgListRef::<pg::NestLoopParam>::from_raw(plan.nestParams.cast());
            for (i, param) in params.iter().flatten().enumerate() {
                let attno = (*(*param.as_ptr()).paramval).varattno;
                *key.tts_values.add(i) = pg::slot_getattr(outer_slot, i32::from(attno), &mut *key.tts_isnull.add(i));
            }
            let old = sift_pg_base::pg::mcxt_switch(scratch.cast());
            let tuple = keyed_tuple(exec.key_slot.as_ptr().cast());
            sift_pg_base::pg::mcxt_switch(old);
            (tuple.cast::<u8>().cast_const(), (*tuple).t_len)
        })?;
        Ok(opt_slice(ptr, len as usize))
    }
}
pub fn keyed_store_hit<'a>(k: &'a RsKeyedDim<'_>, rbytes: &[u8]) -> Result<NodeOpt<'a>, SiftError> {
    let exec = k.executor()?;
    // SAFETY: `exec.scratch` and `exec.hit_slot` are live for `'a`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let dst = sift_pg_sys::pg::MemoryContextAlloc(exec.scratch.as_ptr().cast(), rbytes.len()).cast::<u8>();
            sift_pg_base::guard::copy_opt(rbytes.as_ptr(), dst, rbytes.len());
            sift_pg_sys::pg::ExecForceStoreMinimalTuple(dst.cast(), exec.hit_slot.as_ptr().cast(), false);
        })?;
    }
    Ok(crate::pg::opt_abi(Some(exec.hit_slot)))
}
pub fn keyed_run_inner<'a>(k: &'a RsKeyedDim<'_>) -> Result<(NodeOpt<'a>, Option<&'a [u8]>, bool), SiftError> {
    let exec = k.executor()?;
    // SAFETY: `k` holds live PG executor handles for rescanning and flattening the inner tuple.
    unsafe {
        let slot: *mut sift_pg_sys::pg::TupleTableSlot = sift_pg_base::pg::pg_try_call(|| {
            let plan = &*(*exec.loop_ps.as_ptr()).plan.cast::<sift_pg_sys::pg::NestLoop>();
            let inner = exec.inner.as_ptr();
            let key = &*exec.key_slot.as_ptr().cast::<sift_pg_sys::pg::TupleTableSlot>();
            let params =
                sift_pg_base::pg::borrow::PgListRef::<sift_pg_sys::pg::NestLoopParam>::from_raw(plan.nestParams.cast());
            let exec_vals = (*(*inner).state).es_param_exec_vals;
            let (key_vals, key_nulls) =
                (opt_slice(key.tts_values, params.len()), opt_slice(key.tts_isnull, params.len()));
            for (i, param) in params.iter().flatten().enumerate() {
                let id = (*param.as_ptr()).paramno;
                opt_slice_mut(exec_vals, id as usize + 1)[id as usize] = sift_pg_sys::pg::ParamExecData {
                    execPlan: ptr::null_mut(),
                    value: key_vals[i],
                    isnull: key_nulls[i],
                };
                (*inner).chgParam = sift_pg_sys::pg::bms_add_member((*inner).chgParam, id);
            }
            sift_pg_sys::pg::ExecReScan(inner);
            if let Some(proc_fn) = (*inner).ExecProcNode { proc_fn(inner) } else { ptr::null_mut() }
        })?;
        let skip_keep = !k.shm_active && k.ent.is_some_and(|e| e.as_ref().dead);
        let row = if slot_has_row(slot.cast()) && !skip_keep {
            let (ptr, len) = sift_pg_base::pg::pg_try_call(|| {
                let scratch = exec.scratch.as_ptr();
                let old = sift_pg_base::pg::mcxt_switch(scratch);
                sift_pg_sys::pg::slot_getsomeattrs(slot, (*(*slot).tts_tupleDescriptor).natts);
                let tuple = keyed_tuple(slot);
                sift_pg_base::pg::mcxt_switch(old);
                (tuple.cast::<u8>().cast_const(), (*tuple).t_len)
            })?;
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
    // SAFETY: `exec.wrappers` and `exec.loop_ps` are live `PlanState` nodes.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            for &w in &exec.wrappers {
                let instr = (*w.as_ptr()).instrument;
                if !instr.is_null() {
                    sift_pg_sys::pg::InstrStartNode(instr);
                }
            }
            let instr = (*exec.loop_ps.as_ptr()).instrument;
            if !instr.is_null() {
                sift_pg_sys::pg::InstrStartNode(instr);
            }
        })
    }
}
pub fn keyed_next_outer<'a>(
    k: &'a RsKeyedDim<'_>,
) -> Result<Option<(PgRef<'a, sift_abi::PgNode>, NodeOpt<'a>)>, SiftError> {
    let exec = k.executor()?;
    sift_pg_base::pg::check_interrupts()?;
    // SAFETY: `exec.loop_ps` is a live `NestLoopState` and `exec.hit_slot` is a live slot.
    unsafe {
        let (outer, empty) = sift_pg_base::pg::pg_try_call(|| {
            let ps = exec.loop_ps.as_ptr();
            let ecx = (*ps).ps_ExprContext;
            sift_pg_sys::pg::MemoryContextReset((*ecx).ecxt_per_tuple_memory);
            sift_pg_agg_abi::externs::sift_tgv_clear_slot(exec.hit_slot.as_ptr());
            let left = (*ps).lefttree;
            let outer = if let Some(proc_fn) = (*left).ExecProcNode { proc_fn(left) } else { ptr::null_mut() };
            (*ecx).ecxt_outertuple = outer;
            let empty = (*ps.cast::<sift_pg_sys::pg::NestLoopState>()).nl_NullInnerTupleSlot;
            (outer, empty)
        })?;
        if !slot_has_row(outer.cast()) {
            return Ok(None);
        }
        Ok(PgRef::from_raw(outer.cast()).map(|o| (o, PgRef::from_raw(empty.cast()))))
    }
}
pub fn keyed_next_finish(
    k: &RsKeyedDim<'_>,
    inner_slot: NodeOpt<'_>,
) -> Result<Option<core::ptr::NonNull<sift_abi::HostSlot>>, SiftError> {
    use sift_pg_sys::pg;
    let exec = k.executor()?;
    let mut slot: *mut pg::TupleTableSlot = inner_slot.map_or(ptr::null_mut(), |s| s.as_ptr().cast());
    // SAFETY: `exec.loop_ps` and `exec.wrappers` are live `PlanState` nodes and `slot` is null or a live slot.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            for i in 0..=exec.wrappers.len() {
                let ps = if i == 0 { exec.loop_ps.as_ptr() } else { exec.wrappers[i - 1].as_ptr() };
                if i != 0 {
                    pg::MemoryContextReset((*(*ps).ps_ExprContext).ecxt_per_tuple_memory);
                }
                if slot_has_row(slot.cast()) {
                    let ecx = (*ps).ps_ExprContext;
                    if i == 0 {
                        (*ecx).ecxt_innertuple = slot;
                    } else {
                        (*ecx).ecxt_scantuple = slot;
                    }
                    if !(*ps).ps_ProjInfo.is_null() {
                        slot = pg::ExecProject((*ps).ps_ProjInfo);
                    }
                }
                if !(*ps).instrument.is_null() {
                    pg::InstrStopNode((*ps).instrument, if slot_has_row(slot.cast()) { 1.0 } else { 0.0 });
                }
            }
        })?;
    }
    Ok(NonNull::new(slot.cast()))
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
        let mcx = k.t.mcx.borrow().ok_or_else(|| SiftError::invalid("sift: null keyed dim context"))?;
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
            let probes = sift_pg_base::pg::pg_try_call(|| {
                let mut ctl: sift_pg_sys::pg::HASHCTL = sift_pg_base::zero::FromZeros::new_zeroed();
                ctl.keysize = size_of::<sift_pg_sys::pg::MinimalTuple>();
                ctl.entrysize = size_of::<KeyedProbeEntry>();
                ctl.hash = Some(keyed_probe_hash);
                ctl.match_ = Some(keyed_probe_cmp);
                ctl.hcxt = rcx.as_ptr().cast();
                sift_pg_sys::pg::hash_create(
                    c"sift keyed dimension probes".as_ptr(),
                    32,
                    &raw mut ctl,
                    sift_pg_sys::pg::HASH_ELEM | PG_HASH_FUNCTION | PG_HASH_COMPARE | sift_pg_sys::pg::HASH_CONTEXT,
                )
            })?;
            entry.as_mut().probes = NonNull::new(probes.cast());
            e = Some(entry);
        }
        k.ent = e;
        sift_pg_base::pg::McxtRef::from_raw(k.t.mcx.borrow().as_ptr())
            .on_reset(probe_abort_cb, core::ptr::from_mut(k).cast())?;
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
            let (new_gen, tick) = crate::hooks::keyed_shm_generation();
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
        let read = &mut |value: &[core::cell::Cell<u8>]| {
            let src = value.as_ptr().cast::<CShmKeyedProbeVal>();
            sift_pg_base::guard::copy_opt(src.cast::<u8>(), core::ptr::from_mut(&mut pval).cast(), probe_bytes(&*src));
        };
        let key = sift_pg_base::guard::opt_slice(core::ptr::from_ref(pkey).cast(), size_of_val(pkey));
        sift_shm_dhash_visit(&*crate::hooks::keyed_shm_probes().cast(), key, phash, read)
    };
    found.then_some(pval)
}
pub fn keyed_shm_insert(pkey: &CShmKeyedProbeKey, phash: u64, pval: &CShmKeyedProbeVal) {
    // SAFETY: `keyed_shm_probes()` returns the attached shared dhash; `pkey` and `pval` are valid stack values.
    unsafe {
        let probes = &*crate::hooks::keyed_shm_probes().cast();
        let store = &mut |value: &[core::cell::Cell<u8>], created| {
            if created {
                sift_pg_base::guard::copy_opt(
                    core::ptr::from_ref(pval).cast::<u8>(),
                    value.as_ptr().cast_mut().cast(),
                    probe_bytes(pval),
                );
            }
        };
        let key = sift_pg_base::guard::opt_slice(core::ptr::from_ref(pkey).cast(), size_of_val(pkey));
        let _ = sift_shm_dhash_insert_capped(probes, key, phash, KEYED_PROBE_SHARD_CAP, store);
    }
}
pub fn keyed_shm_note_bytes() -> Result<(), SiftError> {
    let bytes = crate::hooks::keyed_shm_size()?;
    note_mapped_bytes(c"sift_keyed_dim_1", bytes);
    Ok(())
}
pub fn keyed_local_probe_find<'a>(k: &'a RsKeyedDim<'_>, kbytes: &[u8]) -> Result<Option<NodeOpt<'a>>, SiftError> {
    let exec = k.executor()?;
    // SAFETY: `k.ent` is pinned for this fallback keyed read and `kbytes` is the extracted key.
    unsafe {
        let probes =
            k.ent.and_then(|e| e.as_ref().probes).ok_or_else(|| SiftError::invariant("missing keyed probes"))?;
        let (found, result) = sift_pg_base::pg::pg_try_call(|| {
            let key = kbytes.as_ptr().cast_mut().cast::<sift_pg_sys::pg::MinimalTupleData>();
            let probe = sift_pg_sys::pg::hash_search(
                probes.as_ptr().cast(),
                (&raw const key).cast(),
                sift_pg_sys::pg::HASHACTION::HASH_FIND,
                ptr::null_mut(),
            )
            .cast::<KeyedProbeEntry>();
            if probe.is_null() {
                (false, ptr::null_mut())
            } else if !(*probe).row.is_null() {
                let slot = exec.hit_slot.as_ptr().cast::<sift_pg_sys::pg::TupleTableSlot>();
                sift_pg_sys::pg::ExecForceStoreMinimalTuple((*probe).row, slot, false);
                (true, slot)
            } else {
                (true, ptr::null_mut())
            }
        })?;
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
        let before = sift_cache_cx_bytes(e.cx.borrow().as_ptr());
        let limit = sift_cache_limit_bytes();
        if (kbytes.len() + rlen as usize) <= limit && before <= limit {
            k.dirty.set(true);
            let table = e.probes.borrow().as_ptr().cast::<sift_pg_sys::pg::HTAB>();
            let cx = e.cx.borrow().as_ptr().cast::<sift_pg_sys::pg::MemoryContextData>();
            sift_pg_base::pg::pg_try_call(|| {
                let key = kbytes.as_ptr().cast_mut().cast::<sift_pg_sys::pg::MinimalTupleData>();
                let probe = sift_pg_sys::pg::hash_search(
                    table,
                    (&raw const key).cast(),
                    sift_pg_sys::pg::HASHACTION::HASH_ENTER,
                    ptr::null_mut(),
                )
                .cast::<KeyedProbeEntry>();
                let kdst = sift_pg_sys::pg::MemoryContextAlloc(cx, kbytes.len()).cast::<u8>();
                sift_pg_base::guard::copy_opt(kbytes.as_ptr(), kdst, kbytes.len());
                (*probe).key = kdst.cast();
                (*probe).row = if rptr.is_null() {
                    ptr::null_mut()
                } else {
                    let rdst = sift_pg_sys::pg::MemoryContextAlloc(cx, rlen as usize).cast::<u8>();
                    sift_pg_base::guard::copy_opt(rptr, rdst, rlen as usize);
                    rdst.cast()
                };
            })?;
            let after = sift_cache_cx_bytes(e.cx.borrow().as_ptr());
            if before != after {
                if k.pin.is_some() {
                    sift_cache_resync_context(e.cx.borrow().as_ptr());
                    e.dead = !sift_cache_commit()?;
                } else {
                    e.dead = after > limit;
                }
            }
        }
    }
    Ok(())
}

pub fn shm_bump_expr() {
    crate::hooks::keyed_shm_bump_expr();
}
pub fn shm_bump_type() {
    crate::hooks::keyed_shm_bump_type();
}
pub fn shm_attach(create: bool) -> Result<bool, SiftError> {
    crate::hooks::keyed_shm_attach(create)
}
