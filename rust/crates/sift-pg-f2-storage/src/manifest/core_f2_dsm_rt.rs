use crate::host::pg_hash::PgHash;
use crate::manifest::core_f2::Cf2Combine;
#[cfg(feature = "testing")]
use crate::manifest::core_f2::sift_cf2_rt_proc_info;
use crate::manifest::core_f2::{
    RecoveryInProgress, sift_cf2_rt_spin_acquire, sift_cf2_rt_spin_init, sift_cf2_rt_spin_release,
    sift_cf2_rt_swept_cache_register,
};
use crate::manifest::mf::io::{CSiftManifestEntryDelta, SIFT_MC_MAX_BATCH, SiftMcPublishFn};
use crate::manifest::pg_io::pg_call_res;
use core::cell::{Cell, UnsafeCell};
use core::ffi::{CStr, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU64, Ordering};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_fsm::sweep::OrphanHints;
use sift_host::SiftError;
use sift_pg_base::backend_cell::PgBackendRaw;
use sift_pg_base::pg::externs::{sift_pg_tranche_new, sift_pg_tranche_register};
use sift_pg_base::pg::shmem::SiftDsmInitFn;
use sift_pg_base::pg::{RelFields as _, guard};
use sift_pg_base::pg_leaf;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::GetCurrentTimestamp;
#[cfg(feature = "testing")]
use sift_pg_sys::pg::IsInParallelMode;
use sift_pg_table::types::CDHashLocal;
const PG_CACHE_LINE: usize = 128;
const MC_NAME: &core::ffi::CStr = c"sift_shm_mc_2";
const MC_TABLE_SIZE: usize = 1_126_784;
const MC_DYN_POOL_OFF: usize = 128;
const MC_QDIR_OFF: usize = 2_176;
const MC_DYN_SLOTS_OFF: usize = 10_624;
const MC_MC_OFF: usize = 534_912;
const SIFT_MC_SLOT_SIZE: usize = 512;
pub(crate) const SIFT_COMB_QUEUE_SIZE: usize = 128;
fn check_shm_region(region: &[UnsafeCell<u8>], need: usize, align: usize) -> Result<(), SiftError> {
    if region.len() < need {
        return Err(SiftError::invariant(format!(
            "shared memory segment too small: got {} bytes, need {need}",
            region.len()
        )));
    }
    let addr = region.as_ptr() as usize;
    if align > 1 && (addr % align) != 0 {
        return Err(SiftError::invariant(format!(
            "shared memory segment misaligned: address {addr:#x} is not aligned to {align}"
        )));
    }
    Ok(())
}

/// Checks size and alignment once when attaching a typed shared-memory view.
pub fn attach_shm_typed<T>(region: &[UnsafeCell<u8>]) -> Result<&T, SiftError> {
    check_shm_region(region, core::mem::size_of::<T>(), core::mem::align_of::<T>())?;
    // SAFETY: size and alignment are verified above; interior mutability is via `UnsafeCell`/atomics.
    Ok(unsafe { &*region.as_ptr().cast::<T>() })
}

/// Checks size and alignment once when attaching a shared-memory slice of `count` elements.
pub fn attach_shm_slice<T>(region: &[UnsafeCell<u8>], count: usize) -> Result<&[T], SiftError> {
    let need = count
        .checked_mul(core::mem::size_of::<T>())
        .ok_or_else(|| SiftError::invariant("shared memory slice size overflow"))?;
    check_shm_region(region, need, core::mem::align_of::<T>())?;
    let base: *const T = region.as_ptr().cast();
    // SAFETY: size and alignment are verified above.
    Ok(unsafe { sift_pg_base::guard::opt_slice(base, count) })
}

/// Checks cache-line alignment and size once when attaching the manifest commit combiner table.
pub fn attach_mc_table(raw: &[UnsafeCell<u8>]) -> Result<&[UnsafeCell<u8>], SiftError> {
    let offset = raw.as_ptr().align_offset(PG_CACHE_LINE);
    if offset == usize::MAX || raw.len() < offset.saturating_add(MC_TABLE_SIZE) {
        return Err(SiftError::invariant(format!(
            "manifest combiner segment too small: got {} bytes, need {} after {offset}-byte alignment",
            raw.len(),
            MC_TABLE_SIZE
        )));
    }
    Ok(&raw[offset..offset + MC_TABLE_SIZE])
}

fn dsm_try(name: &CStr, size: usize, init: SiftDsmInitFn) -> Result<Option<&'static [UnsafeCell<u8>]>, SiftError> {
    unsafe {
        let raw = guard(|| (crate::host::bindings().csys.sift_dsm_try_warm)(name.as_ptr(), size, init, false))?;
        Ok(ptr::slice_from_raw_parts(raw.cast(), size).as_ref())
    }
}
/* ---- Commit Combiner DSM (`McTable`) ---- */
static MC_TABLE: AtomicPtr<u8> = AtomicPtr::new(ptr::null_mut());
static MC_TRIED: AtomicBool = AtomicBool::new(false);
sift_pg_base::pg_backend_local! {}
#[inline]
fn mc_rel_hash64(loc: &CRelFileLocator) -> u64 {
    let a = (u64::from(loc.db_oid) << 32) | u64::from(loc.spc_oid);
    let b = u64::from(loc.rel_number);
    let mut x = a ^ b.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}
static MC_QDIR_LOC: PgBackendRaw<CDHashLocal> = PgBackendRaw::new(CDHashLocal {
    ctrl: ptr::null_mut(),
    area: ptr::null_mut(),
    area_cx: ptr::null_mut(),
    exit_registered: false,
});
fn locator_key(loc: &CRelFileLocator) -> &[u8] {
    unsafe { sift_pg_base::guard::opt_slice(ptr::from_ref(loc).cast(), size_of::<CRelFileLocator>()) }
}
unsafe extern "C" fn mc_init_cb(raw: *mut c_void, _area: *mut c_void) {
    unsafe {
        let base = raw.cast::<u8>().add(raw.cast::<u8>().align_offset(PG_CACHE_LINE));
        sift_pg_base::guard::opt_slice_mut(base, MC_TABLE_SIZE).fill(sift_pg_base::zero::FromZeros::new_zeroed());
        let tranche = sift_pg_tranche_new(MC_NAME.as_ptr());
        (*base.cast::<AtomicI32>()).store(tranche, Ordering::Release);
        (crate::host::bindings().shm.sift_comb_pool_init)(base.add(MC_DYN_POOL_OFF).cast());
        (crate::host::bindings().crt.sift_shm_dhash_ctrl_init)(
            base.add(MC_QDIR_OFF).cast(),
            tranche,
            core::mem::size_of::<CRelFileLocator>() as u32,
            (SIFT_COMB_QUEUE_SIZE + PG_CACHE_LINE) as u32,
        );
        (crate::host::bindings().crt.sift_mc_init)(base.add(MC_MC_OFF).cast(), tranche);
    }
}
fn mc_open(raw: &'static [UnsafeCell<u8>]) -> Result<&'static [UnsafeCell<u8>], SiftError> {
    let table = attach_mc_table(raw)?;
    let base = table.as_ptr().cast_mut().cast::<u8>();
    let tranche = attach_shm_typed::<AtomicI32>(table)?.load(Ordering::Acquire);
    unsafe { sift_pg_tranche_register(tranche, MC_NAME.as_ptr()) };
    MC_TABLE.store(base, Ordering::Release);
    Ok(table)
}
fn mc_table() -> Option<&'static [UnsafeCell<u8>]> {
    unsafe { ptr::slice_from_raw_parts(MC_TABLE.load(Ordering::Acquire).cast(), MC_TABLE_SIZE).as_ref() }
}
fn mc_find() -> Option<&'static [UnsafeCell<u8>]> {
    mc_table().or_else(|| unsafe {
        let raw = (crate::host::bindings().csys.sift_dsm_find)(MC_NAME.as_ptr(), ptr::null_mut());
        ptr::slice_from_raw_parts(raw.cast(), MC_TABLE_SIZE + PG_CACHE_LINE)
            .as_ref()
            .map(|r| crate::storage::common::or_raise(mc_open(r)))
    })
}
fn mc_get() -> Result<Option<&'static [UnsafeCell<u8>]>, SiftError> {
    let table = mc_table();
    if table.is_some() || MC_TRIED.swap(true, Ordering::Relaxed) {
        return Ok(table);
    }
    /* MEM[MEM-SHM-11]: DSM manifest commit combiner sift_shm_mc_2 */
    dsm_try(MC_NAME, MC_TABLE_SIZE + PG_CACHE_LINE, mc_init_cb)?.map(mc_open).transpose()
}
fn with_mc_queues(f: impl FnOnce(&CDHashLocal)) {
    let Some(table) = mc_find() else { return };
    unsafe {
        let q = MC_QDIR_LOC.as_ptr();
        let name = c"sift cache mc queues".as_ptr();
        if (crate::host::bindings().crt.sift_shm_dhash_attach)(q.cast(), table[MC_QDIR_OFF].get().cast(), false, name) {
            f(&*q);
        }
    }
}
unsafe extern "C" fn mc_inval_rel(loc: *const sift_shm::RelFileLocator) {
    with_mc_queues(|q| unsafe {
        let loc = &*loc.cast::<CRelFileLocator>();
        let _ = (crate::host::bindings().shm.sift_shm_dhash_delete)(q, locator_key(loc), mc_rel_hash64(loc));
    });
}
extern "C" fn mc_inval_db(db: u32) {
    with_mc_queues(|q| unsafe {
        // SAFETY: every key of this table is a locator.
        let of_db = &mut |key: &[u8]| key.as_ptr().cast::<CRelFileLocator>().read_unaligned().db_oid == db;
        let _ = (crate::host::bindings().shm.sift_shm_dhash_delete_if)(q, of_db);
    });
}
pub fn sift_mf_combine_init() {
    (crate::host::bindings().shm.sift_shm_manifest_register_invalidator)(Some(mc_inval_rel), Some(mc_inval_db));
}
#[repr(C)]
struct CombArenaC {
    pool: *mut c_void,
    slots: *mut u8,
    stride: usize,
}
#[repr(C)]
struct CombOpsC {
    same_group: unsafe extern "C" fn(*const c_void, *const c_void) -> bool,
    apply: unsafe extern "C" fn(*mut c_void, *const *mut c_void, u32),
    max_batch: u32,
    gather_spins: u32,
    apply_unlocked: bool,
}
#[repr(C)]
struct McDynCtx {
    publish: SiftMcPublishFn,
    ctx: *mut c_void,
}
#[repr(C, align(128))]
struct McSlotC {
    hdr_state: u32,
    hdr_next: u32,
    hdr_procno: i32,
    hdr_result: u32,
    hdr_out: u64,
    locator: CRelFileLocator,
    _pad: u32,
    delta: CSiftManifestEntryDelta,
    _tail: [u8; SIFT_MC_SLOT_SIZE - 40 - core::mem::size_of::<CSiftManifestEntryDelta>()],
}
sift_pg_base::from_zeros!(McSlotC);
const _: () = {
    assert!(core::mem::size_of::<McSlotC>() == SIFT_MC_SLOT_SIZE);
    assert!(core::mem::offset_of!(McSlotC, hdr_out) == 16);
    assert!(core::mem::offset_of!(McSlotC, locator) == 24);
    assert!(core::mem::offset_of!(McSlotC, delta) == 40);
};
unsafe extern "C" fn mc_dyn_same_rel(lead: *const c_void, other: *const c_void) -> bool {
    unsafe {
        let a = &(*lead.cast::<McSlotC>()).locator;
        let b = &(*other.cast::<McSlotC>()).locator;
        a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
    }
}
unsafe extern "C" fn mc_dyn_apply(arg: *mut c_void, batch: *const *mut c_void, n: u32) {
    unsafe {
        let c = &*arg.cast::<McDynCtx>();
        let mut deltas: [*const CSiftManifestEntryDelta; SIFT_MC_MAX_BATCH] = [ptr::null(); SIFT_MC_MAX_BATCH];
        let cnt = (n as usize).min(SIFT_MC_MAX_BATCH);
        for i in 0..cnt {
            let slot = (*batch.add(i)).cast::<McSlotC>();
            deltas[i] = &raw const (*slot).delta;
        }
        let ver = (c.publish)(c.ctx, deltas.as_ptr(), cnt as u32);
        for i in 0..cnt {
            let slot = (*batch.add(i)).cast::<McSlotC>();
            (*slot).hdr_out = ver;
        }
    }
}
pub(crate) fn combine_available() -> Result<bool, SiftError> {
    Ok(mc_get()?.is_some())
}
pub(crate) fn combine_submit_try<T>(
    rel: &HostRel,
    d: &CSiftManifestEntryDelta,
    publish: SiftMcPublishFn,
    ctx: &mut T,
    out_ver: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_ver = 0;
        let ctx = ptr::from_mut(ctx).cast::<c_void>();
        let table = match mc_get() {
            Ok(Some(table)) => table,
            Ok(None) => {
                return sift_pg_base::guard::write_error(
                    err,
                    &SiftError::invariant("manifest combiner is unavailable"),
                );
            }
            Err(e) => return sift_pg_base::guard::write_error(err, &e),
        };
        let loc = rel.locator();
        let mut qpin = None;
        {
            let q = MC_QDIR_LOC.as_ptr();
            let tranche = (*table.as_ptr().cast::<AtomicI32>()).load(Ordering::Acquire);
            if (crate::host::bindings().crt.sift_shm_dhash_attach)(
                q.cast(),
                table[MC_QDIR_OFF].get().cast(),
                true,
                c"sift cache mc queues".as_ptr(),
            ) {
                let init = &mut |value: &[core::cell::Cell<u8>]| {
                    let offset = value.as_ptr().align_offset(PG_CACHE_LINE);
                    (crate::host::bindings().crt.sift_comb_queue_init)(value[offset].as_ptr().cast(), tranche)
                };
                let (dir, hash) = (&*q.cast(), mc_rel_hash64(&loc));
                qpin = (crate::host::bindings().shm.sift_shm_dhash_pin_or_insert)(dir, locator_key(&loc), hash, init);
            }
        }
        if let Some(pin) = qpin {
            let arena = CombArenaC {
                pool: table[MC_DYN_POOL_OFF].get().cast(),
                slots: table[MC_DYN_SLOTS_OFF].get(),
                stride: SIFT_MC_SLOT_SIZE,
            };
            let ops = CombOpsC {
                same_group: mc_dyn_same_rel,
                apply: mc_dyn_apply,
                max_batch: SIFT_MC_MAX_BATCH as u32,
                gather_spins: 0,
                apply_unlocked: false,
            };
            let mut cctx = McDynCtx { publish, ctx };
            let mut req: McSlotC = FromZeros::new_zeroed();
            req.locator = loc;
            req.delta = *d;
            let q_val = pin.val.cast::<u8>();
            let q_ptr = q_val.add(q_val.align_offset(PG_CACHE_LINE)).cast();
            let mut a = Cf2Combine {
                b0: true,
                p4: (&raw mut req).cast(),
                p3: (&raw mut cctx).cast(),
                p2: (&raw const ops).cast_mut().cast(),
                p1: q_ptr,
                p0: (&raw const arena).cast_mut().cast(),
                u0: SIFT_MC_SLOT_SIZE as u64,
            };
            let st = a.call(err);
            (crate::host::bindings().shm.sift_shm_dhash_unpin)(&*MC_QDIR_LOC.as_ptr().cast(), &pin);
            if st == SiftStatus::Ok {
                *out_ver = req.hdr_out;
            }
            return st;
        }
        let mut a = pg_leaf!(Cf2Combine; b0: false, p4: ctx, p3: (publish as usize) as *mut u8, p2: ptr::from_ref(d).cast_mut(), p1: (&raw const loc).cast_mut(), p0: table[MC_MC_OFF].get());
        let st = a.call(err);
        if st == SiftStatus::Ok {
            *out_ver = a.u0;
        }
        st
    }
}
/* ---- Standby recycled DSM ring ---- */
const RECYCLED_SEEN: usize = 1024;
#[repr(C)]
#[derive(Copy, Clone)]
struct RecycledSeen {
    file: CRelFileLocator,
    blk: u32,
    stamp: u64,
}
#[repr(C)]
struct RecycledShm {
    lock: u8,
    _pad: [u8; 7],
    next: AtomicU64,
    seen: [RecycledSeen; RECYCLED_SEEN],
}
static RECYCLED_SHM: AtomicPtr<RecycledShm> = AtomicPtr::new(ptr::null_mut());
static RECYCLED_TRIED: AtomicBool = AtomicBool::new(false);
unsafe extern "C" fn recycled_init_cb(raw: *mut c_void, _area: *mut c_void) {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(raw.cast::<u8>(), core::mem::size_of::<RecycledShm>()).fill(0);
        sift_cf2_rt_spin_init(raw.cast());
    }
}
pub extern "C" fn sift_standby_recycled_attach() {
    if RECYCLED_TRIED.load(Ordering::Relaxed) || !unsafe { RecoveryInProgress() } {
        return;
    }
    RECYCLED_TRIED.store(true, Ordering::Relaxed);
    if let Some(typed) = pg_call_res(None, || {
        dsm_try(c"sift_standby_recycled", size_of::<RecycledShm>(), recycled_init_cb)?
            .map(attach_shm_typed::<RecycledShm>)
            .transpose()
    }) {
        RECYCLED_SHM.store(ptr::from_ref(typed).cast_mut(), Ordering::Release);
    }
}
pub(crate) fn recycled_failed_before(rel: &HostRel, blk: u32, stamp: u64) -> bool {
    let r = RECYCLED_SHM.load(Ordering::Relaxed);
    if r.is_null() {
        return false;
    }
    unsafe {
        let loc = (*rel).locator();
        sift_cf2_rt_spin_acquire(r.cast());
        let rr = &mut *r;
        let mut seen = false;
        for entry in &rr.seen {
            if entry.file.spc_oid == loc.spc_oid
                && entry.file.db_oid == loc.db_oid
                && entry.file.rel_number == loc.rel_number
                && entry.blk == blk
                && entry.stamp == stamp
            {
                seen = true;
                break;
            }
        }
        if !seen {
            let slot = (rr.next.fetch_add(1, Ordering::Relaxed) as usize) & (RECYCLED_SEEN - 1);
            rr.seen[slot] = RecycledSeen { file: loc, blk, stamp };
        }
        sift_cf2_rt_spin_release(r.cast());
        seen
    }
}
/* ---- OrphanHints DSM (1 kB fixed) ---- */
const _: () = assert!(core::mem::size_of::<OrphanHints>() == 1024);
static HINTS_PTR: AtomicPtr<OrphanHints> = AtomicPtr::new(ptr::null_mut());
static HINTS_TRIED: AtomicBool = AtomicBool::new(false);
unsafe extern "C" fn orphan_hints_init_cb(raw: *mut c_void, _area: *mut c_void) {
    // SAFETY: the segment is new, and has the size that `orphan_hints` asked for.
    unsafe { raw.cast::<OrphanHints>().write(OrphanHints::new((GetCurrentTimestamp() / 1000) as u32)) };
}
/// The relations that may have lost blocks. `None` without shared memory for them.
pub(crate) fn orphan_hints() -> Result<Option<&'static OrphanHints>, SiftError> {
    let mut hints = HINTS_PTR.load(Ordering::Relaxed);
    if hints.is_null() && !HINTS_TRIED.load(Ordering::Relaxed) && !(crate::host::bindings().crt.sift_shm_is_exiting)() {
        HINTS_TRIED.store(true, Ordering::Relaxed);
        /* MEM[MEM-SHM-19]: DSM orphan hints sift_orphan_hint_3 (1 kB fixed) */
        let Some(region) = dsm_try(c"sift_orphan_hint_3", size_of::<OrphanHints>(), orphan_hints_init_cb)? else {
            return Ok(None);
        };
        let typed = attach_shm_typed::<OrphanHints>(region)?;
        hints = ptr::from_ref(typed).cast_mut();
        HINTS_PTR.store(hints, Ordering::Release);
    }
    // SAFETY: the segment stays attached until the backend exits, and its changing fields are atomics.
    Ok(unsafe { hints.as_ref() })
}
/// Names the time since the server started or the hints last overflowed. 0 without them.
pub(crate) fn orphan_hints_life() -> Result<u32, SiftError> {
    Ok(orphan_hints()?.map_or(0, OrphanHints::shm_life))
}
pub extern "C" fn sift_rs_orphan_hints_failed() -> bool {
    HINTS_PTR.load(Ordering::Relaxed).is_null() && HINTS_TRIED.load(Ordering::Relaxed)
}
sift_pg_base::pg_backend_local! {
    static SWEPT_CLEAN: Cell<(PgHash<CRelFileLocator,SweptClean>, *mut sift_abi::HostMemCtx)> =
        const { Cell::new((PgHash::null(), core::ptr::null_mut())) };
    static SWEPT_TICK: Cell<u64> = const { Cell::new(0) };
}
pub extern "C" fn sift_rs_swept_clean_oldest() -> u64 {
    if SWEPT_CLEAN.get().0.initialized() { SWEPT_TICK.get() } else { u64::MAX }
}
pub extern "C" fn sift_rs_swept_clean_evict() -> bool {
    let (table, cx) = SWEPT_CLEAN.replace((PgHash::null(), core::ptr::null_mut()));
    if !table.initialized() {
        return false;
    }
    unsafe { (crate::host::bindings().crt.sift_cache_delete_context)(cx) };
    true
}
pub(crate) fn swept_clean_forget(key: &CRelFileLocator) {
    let table = SWEPT_CLEAN.get().0;
    if table.initialized() {
        // SAFETY: the table maps locators and lives in the context beside it.
        table.remove(key);
    }
}
/// A relation that this backend swept, and the life of the hints when the sweep began.
#[repr(C)]
struct SweptClean {
    file: CRelFileLocator,
    life: u32,
}
/// Whether this backend swept the relation in this life of the hints, and left nothing lost.
pub(crate) fn swept_clean_known(key: &CRelFileLocator, life: u32) -> bool {
    let table = SWEPT_CLEAN.get().0;
    // SAFETY: as in `swept_clean_forget`.
    let swept = table.initialized().then(|| table.find(key)).flatten();
    let found = swept.is_some_and(|swept| swept.life == life);
    if found {
        SWEPT_TICK.set((crate::host::bindings().crt.sift_cache_tick)());
    }
    found
}
/// Remembers a clean relation. Returns false without room in the caches.
pub(crate) fn swept_clean_remember(key: &CRelFileLocator, life: u32) -> bool {
    // SAFETY: the caller holds no pointer into this cache, which the calls may evict.
    unsafe {
        if !(crate::host::bindings().crt.sift_cache_room)(8192) {
            return false;
        }
        let mut table = SWEPT_CLEAN.get().0;
        if !table.initialized() {
            sift_cf2_rt_swept_cache_register();
            let cx =
                (crate::host::bindings().crt.sift_cache_create_context)(c"sift cache clean orphan sweeps".as_ptr());
            table = PgHash::create(&*cx, c"sift clean orphan sweeps");
            SWEPT_CLEAN.set((table, cx));
        }
        table.insert(key, SweptClean { file: *key, life });
        SWEPT_TICK.set((crate::host::bindings().crt.sift_cache_tick)());
        if !(crate::host::bindings().crt.sift_cache_commit)() {
            sift_rs_swept_clean_evict();
            return false;
        }
    }
    true
}
/* ---- WideIoShm DSM counters (SIFT_TESTING) ---- */
#[cfg(feature = "testing")]
#[repr(C)]
pub(crate) struct WideIoShmSlot {
    pub v: [AtomicU64; 6],
}
#[cfg(feature = "testing")]
static WIDE_SHM: AtomicPtr<WideIoShmSlot> = AtomicPtr::new(ptr::null_mut());
#[cfg(feature = "testing")]
static WIDE_SHM_TRIED: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
unsafe extern "C" fn wide_shm_init_cb(raw: *mut c_void, _area: *mut c_void) {
    sift_pg_base::ffi_catch_keep!((), {
        unsafe {
            let (mut max_slots, mut my_slot) = (0, 0);
            sift_cf2_rt_proc_info(&mut max_slots, &mut my_slot);
            let arr = raw.cast::<WideIoShmSlot>();
            for i in 0..max_slots.max(0) as usize {
                for j in 0..6 {
                    (*arr.add(i)).v[j].store(0, Ordering::Relaxed);
                }
            }
        }
    })
}
#[cfg(feature = "testing")]
pub(crate) fn wide_shm_slot() -> Option<&'static WideIoShmSlot> {
    unsafe {
        let (mut max_slots, mut my_slot) = (0, 0);
        sift_cf2_rt_proc_info(&mut max_slots, &mut my_slot);
        let mut base = WIDE_SHM.load(Ordering::Relaxed);
        if base.is_null() && IsInParallelMode() {
            base = (crate::host::bindings().csys.sift_dsm_find)(c"sift_wide_io_stats_2".as_ptr(), ptr::null_mut())
                .cast::<WideIoShmSlot>();
            if !base.is_null() {
                WIDE_SHM.store(base, Ordering::Relaxed);
            }
        } else if base.is_null() && !WIDE_SHM_TRIED.load(Ordering::Relaxed) {
            /* MEM[MEM-SHM-27]: DSM wide stream I/O test counters */
            let bytes = (max_slots.max(1) as usize) * core::mem::size_of::<WideIoShmSlot>();
            let slots = pg_call_res(None, || {
                dsm_try(c"sift_wide_io_stats_2", bytes, wide_shm_init_cb)?
                    .map(|region| attach_shm_slice::<WideIoShmSlot>(region, max_slots.max(1) as usize))
                    .transpose()
            });
            WIDE_SHM_TRIED.store(true, Ordering::Relaxed);
            if let Some(slots) = slots {
                base = slots.as_ptr().cast_mut();
                WIDE_SHM.store(base, Ordering::Release);
            }
        }
        if base.is_null() || my_slot < 0 { None } else { Some(&*base.add(my_slot as usize)) }
    }
}
