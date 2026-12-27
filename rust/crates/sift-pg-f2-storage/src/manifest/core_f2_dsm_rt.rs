//! Rust-owned DSM runtime tables (`McTable`, `RecycledShm`, `OrphanHints`,
//! `WideIoShm`) and `swept_clean` cache set migrated out of `core_f2_*_pg.c`.

use crate::host::pg_hash::PgHash;
use crate::manifest::core_f2::Cf2Combine;
use core::cell::{Cell, RefCell};
use core::ffi::{c_char, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use sift_pg_base::pg_leaf;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::host::{sift_dsm_find, sift_dsm_try_warm};
use crate::manifest::core_f2::GetCurrentTimestamp;
#[cfg(feature = "testing")]
use crate::manifest::core_f2::IsInParallelMode;
use crate::manifest::core_f2::RecoveryInProgress;
use crate::manifest::core_f2::cf2_rel_flags;
use crate::manifest::core_f2::sift_cache_commit;
use crate::manifest::core_f2::sift_cache_room;
#[cfg(feature = "testing")]
use crate::manifest::core_f2::sift_cf2_rt_proc_info;
use crate::manifest::core_f2::sift_cf2_rt_spin_acquire;
use crate::manifest::core_f2::sift_cf2_rt_spin_init;
use crate::manifest::core_f2::sift_cf2_rt_spin_release;
use crate::manifest::core_f2::sift_cf2_rt_swept_cache_register;
use crate::manifest::core_f2::sift_cf2_rt_tranche_new;
use crate::manifest::core_f2::sift_cf2_rt_tranche_register;
use crate::manifest::core_f2::sift_comb_queue_init;
use crate::manifest::core_f2::sift_mc_init;
use crate::manifest::core_f2::sift_shm_dhash_attach;
use crate::manifest::core_f2::sift_shm_dhash_ctrl_init;
use crate::manifest::core_f2::sift_shm_is_exiting;
use crate::manifest::mf::io::CSiftManifestEntryDelta;
use crate::manifest::mf::io::SIFT_MC_MAX_BATCH;
use crate::manifest::mf::io::SiftMcPublishFn;
use sift_abi::ffi::CRelFileLocator;

const PG_CACHE_LINE: usize = 128;
const MC_NAME: &core::ffi::CStr = c"sift_shm_mc_2";
const MC_TABLE_SIZE: usize = 1_126_784;
const MC_DYN_POOL_OFF: usize = 128;
const MC_QDIR_OFF: usize = 2_176;
const MC_DYN_SLOTS_OFF: usize = 10_624;
const MC_MC_OFF: usize = 534_912;
const SIFT_MC_SLOT_SIZE: usize = 512;
const SIFT_COMB_QUEUE_SIZE: usize = 128;

#[inline]
fn align_cl(p: *mut u8) -> *mut u8 {
    let addr = p as usize;
    let aligned = (addr + (PG_CACHE_LINE - 1)) & !(PG_CACHE_LINE - 1);
    p.wrapping_add(aligned - addr)
}

#[inline]
fn dsm_try(
    name: *const c_char,
    size: usize,
    init: unsafe extern "C" fn(*mut c_void, *mut c_void),
) -> *mut c_void {
    unsafe { sift_dsm_try_warm(name, size, init, false) }
}

/* ---- Commit Combiner DSM (`McTable`) ---- */

static MC_TABLE: AtomicPtr<u8> = AtomicPtr::new(ptr::null_mut());
static MC_TRIED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static MC_QDIR_LOC: RefCell<[u64; 4]> = const { RefCell::new([0u64; 4]) };
}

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

unsafe extern "C" fn mc_queue_init_cb(val: *mut c_void, arg: *mut c_void) {
    unsafe {
        let q = align_cl(val.cast::<u8>()).cast::<c_void>();
        sift_comb_queue_init(q, *arg.cast::<core::ffi::c_int>());
    }
}

unsafe extern "C" fn mc_match_db(
    key: *const c_void,
    _val: *const c_void,
    arg: *mut c_void,
) -> bool {
    unsafe { (*key.cast::<CRelFileLocator>()).db_oid == *arg.cast::<u32>() }
}

unsafe extern "C" fn mc_init_cb(raw: *mut c_void, _area: *mut c_void) {
    unsafe {
        let base = align_cl(raw.cast::<u8>());
        ptr::write_bytes(base, 0, MC_TABLE_SIZE);
        let tranche = sift_cf2_rt_tranche_new(MC_NAME.as_ptr());
        *base.cast::<core::ffi::c_int>() = tranche;
        crate::host::sift_comb_pool_init(base.add(MC_DYN_POOL_OFF).cast());
        sift_shm_dhash_ctrl_init(
            base.add(MC_QDIR_OFF).cast(),
            tranche,
            core::mem::size_of::<CRelFileLocator>() as u32,
            (SIFT_COMB_QUEUE_SIZE + PG_CACHE_LINE) as u32,
        );
        sift_mc_init(base.add(MC_MC_OFF).cast(), tranche);
    }
}

fn mc_get(create: bool) -> *mut u8 {
    let cur = MC_TABLE.load(Ordering::Relaxed);
    if !cur.is_null() {
        return cur;
    }
    if create && MC_TRIED.load(Ordering::Relaxed) {
        return ptr::null_mut();
    }
    /* MEM[MEM-SHM-11]: DSM manifest commit combiner sift_shm_mc_2 */
    let raw = if create {
        MC_TRIED.store(true, Ordering::Relaxed);
        dsm_try(MC_NAME.as_ptr(), MC_TABLE_SIZE + PG_CACHE_LINE, mc_init_cb)
    } else {
        unsafe { sift_dsm_find(MC_NAME.as_ptr(), ptr::null_mut()) }
    };
    if raw.is_null() {
        return ptr::null_mut();
    }
    let base = align_cl(raw.cast::<u8>());
    unsafe {
        let tranche = *base.cast::<core::ffi::c_int>();
        sift_cf2_rt_tranche_register(tranche, MC_NAME.as_ptr());
    }
    MC_TABLE.store(base, Ordering::Relaxed);
    base
}

fn with_mc_queues(f: impl FnOnce(*mut c_void)) {
    let base = mc_get(false);
    if base.is_null() {
        return;
    }
    MC_QDIR_LOC.with(|cell| {
        let mut queues = cell.borrow_mut();
        let q = queues.as_mut_ptr().cast();
        let name = c"sift cache mc queues".as_ptr();
        if unsafe { sift_shm_dhash_attach(q, base.add(MC_QDIR_OFF).cast(), false, name) } {
            f(q);
        }
    });
}

unsafe extern "C" fn mc_inval_rel(loc: *const sift_shm::RelFileLocator) {
    with_mc_queues(|q| unsafe {
        let _ = crate::host::sift_shm_dhash_delete(
            q.cast(),
            loc.cast(),
            mc_rel_hash64(&*loc.cast::<CRelFileLocator>()),
        );
    });
}

unsafe extern "C" fn mc_inval_db(db: u32) {
    let mut db_val = db;
    with_mc_queues(|q| unsafe {
        let _ =
            crate::host::sift_shm_dhash_delete_if(q.cast(), mc_match_db, (&raw mut db_val).cast());
    });
}

pub fn sift_mf_combine_init() {
    crate::host::sift_shm_manifest_register_invalidator(Some(mc_inval_rel), Some(mc_inval_db));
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
        let mut deltas: [*const CSiftManifestEntryDelta; SIFT_MC_MAX_BATCH] =
            [ptr::null(); SIFT_MC_MAX_BATCH];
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

pub(crate) fn combine_available() -> bool {
    !mc_get(true).is_null()
}

pub(crate) unsafe fn combine_submit_try(
    rel: *mut HostRel,
    d: *const CSiftManifestEntryDelta,
    publish: SiftMcPublishFn,
    ctx: *mut c_void,
    out_ver: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_ver = 0;
        let base = mc_get(true);
        let loc = *cf2_rel_flags(rel).p1.cast::<CRelFileLocator>();
        let mut qpin = [0u64; 2];
        let mut pinned = false;
        MC_QDIR_LOC.with(|cell| {
            let mut q = cell.borrow_mut();
            let mut tranche = *base.cast::<core::ffi::c_int>();
            if sift_shm_dhash_attach(
                q.as_mut_ptr().cast(),
                base.add(MC_QDIR_OFF).cast(),
                true,
                c"sift cache mc queues".as_ptr(),
            ) && crate::host::sift_shm_dhash_pin_or_insert(
                q.as_mut_ptr().cast(),
                (&raw const loc).cast(),
                mc_rel_hash64(&loc),
                Some(mc_queue_init_cb),
                (&raw mut tranche).cast(),
                qpin.as_mut_ptr().cast(),
                ptr::null_mut(),
            ) {
                pinned = true;
            }
        });
        if pinned {
            let arena = CombArenaC {
                pool: base.add(MC_DYN_POOL_OFF).cast(),
                slots: base.add(MC_DYN_SLOTS_OFF),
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
            let mut req: McSlotC = core::mem::zeroed();
            req.locator = loc;
            req.delta = *d;
            let q_val = qpin[1] as *mut u8;
            let q_ptr = align_cl(q_val).cast::<c_void>();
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
            MC_QDIR_LOC.with(|cell| {
                let mut q = cell.borrow_mut();
                crate::host::sift_shm_dhash_unpin(q.as_mut_ptr().cast(), qpin.as_mut_ptr().cast());
            });
            if st == SiftStatus::Ok {
                *out_ver = req.hdr_out;
            }
            return st;
        }
        let mut a = pg_leaf!(Cf2Combine; b0: false, p4: ctx, p3: (publish as usize) as *mut c_void, p2: d.cast_mut(), p1: (&raw const loc).cast_mut(), p0: base.add(MC_MC_OFF));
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
        ptr::write_bytes(raw.cast::<u8>(), 0, core::mem::size_of::<RecycledShm>());
        sift_cf2_rt_spin_init(raw);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_standby_recycled_attach() {
    if RECYCLED_TRIED.load(Ordering::Relaxed) || !unsafe { RecoveryInProgress() } {
        return;
    }
    RECYCLED_TRIED.store(true, Ordering::Relaxed);
    let p = dsm_try(
        c"sift_standby_recycled".as_ptr(),
        core::mem::size_of::<RecycledShm>(),
        recycled_init_cb,
    )
    .cast::<RecycledShm>();
    RECYCLED_SHM.store(p, Ordering::Relaxed);
}

pub(crate) unsafe fn recycled_failed_before(rel: *mut HostRel, blk: u32, stamp: u64) -> bool {
    let r = RECYCLED_SHM.load(Ordering::Relaxed);
    if r.is_null() {
        return false;
    }
    unsafe {
        let loc = *cf2_rel_flags(rel).p1.cast::<CRelFileLocator>();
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
            rr.seen[slot] = RecycledSeen {
                file: loc,
                blk,
                stamp,
            };
        }
        sift_cf2_rt_spin_release(r.cast());
        seen
    }
}

/* ---- OrphanHints DSM (1 kB fixed) ---- */

const ORPHAN_HINTS: usize = 126;

#[repr(C)]
struct OrphanHints {
    slot: [AtomicU64; ORPHAN_HINTS],
    overflow: AtomicU64,
    life: u64,
}
const _: () = assert!(core::mem::size_of::<OrphanHints>() == 1024);

static HINTS_PTR: AtomicPtr<OrphanHints> = AtomicPtr::new(ptr::null_mut());
static HINTS_TRIED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn orphan_hints_init_cb(raw: *mut c_void, _area: *mut c_void) {
    unsafe {
        let h = &mut *raw.cast::<OrphanHints>();
        for s in &h.slot {
            s.store(0, Ordering::Relaxed);
        }
        h.overflow.store(0, Ordering::Relaxed);
        h.life = u64::from(((GetCurrentTimestamp() / 1000) as u32) | 1);
    }
}

pub(crate) fn orphan_hints_get() -> *mut c_void {
    let cur = HINTS_PTR.load(Ordering::Relaxed);
    if cur.is_null() && !HINTS_TRIED.load(Ordering::Relaxed) && !sift_shm_is_exiting() {
        HINTS_TRIED.store(true, Ordering::Relaxed);
        /* MEM[MEM-SHM-19]: DSM orphan hints sift_orphan_hint_2 (1 kB fixed) */
        let p = dsm_try(
            c"sift_orphan_hint_2".as_ptr(),
            core::mem::size_of::<OrphanHints>(),
            orphan_hints_init_cb,
        )
        .cast::<OrphanHints>();
        HINTS_PTR.store(p, Ordering::Relaxed);
        return p.cast();
    }
    cur.cast()
}

#[cfg(feature = "testing")]
pub(crate) fn orphan_hints_life() -> u32 {
    let p = orphan_hints_get().cast::<OrphanHints>();
    if p.is_null() {
        0
    } else {
        unsafe { (*p).life as u32 }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_orphan_hints_failed() -> bool {
    HINTS_PTR.load(Ordering::Relaxed).is_null() && HINTS_TRIED.load(Ordering::Relaxed)
}

thread_local! {
    static SWEPT_CLEAN: Cell<(PgHash, *mut sift_abi::HostMemCtx)> =
        const { Cell::new((PgHash::null(), core::ptr::null_mut())) };
    static SWEPT_TICK: Cell<u64> = const { Cell::new(0) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_swept_clean_oldest() -> u64 {
    if SWEPT_CLEAN.get().0.initialized() {
        SWEPT_TICK.get()
    } else {
        u64::MAX
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_swept_clean_evict() -> bool {
    let (table, cx) = SWEPT_CLEAN.take();
    if !table.initialized() {
        return false;
    }
    unsafe { crate::host::sift_cache_delete_context(cx) };
    true
}

pub(crate) unsafe fn swept_clean_op(loc: *const CRelFileLocator, op: core::ffi::c_int) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let key = &*loc;
        if op == 0 {
            let table = SWEPT_CLEAN.get().0;
            if table.initialized() {
                table.remove(key);
            }
            return true;
        }
        if op == 1 {
            let table = SWEPT_CLEAN.get().0;
            let found = table.initialized() && !table.find(key).is_null();
            if found {
                SWEPT_TICK.set(crate::host::sift_cache_tick());
            }
            return found;
        }
        if !sift_cache_room(8192) {
            return false;
        }
        let mut table = SWEPT_CLEAN.get().0;
        if !table.initialized() {
            sift_cf2_rt_swept_cache_register();
            let cx =
                crate::host::sift_cache_create_context(c"sift cache clean orphan sweeps".as_ptr());
            table =
                PgHash::create::<CRelFileLocator, CRelFileLocator>(cx, c"sift clean orphan sweeps");
            SWEPT_CLEAN.set((table, cx));
        }

        table.enter(key);

        SWEPT_TICK.set(crate::host::sift_cache_tick());
        if !sift_cache_commit() {
            sift_rs_swept_clean_evict();
            return false;
        }
        true
    }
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
    let mut max_slots = 0;
    let mut my_slot = 0;
    unsafe { sift_cf2_rt_proc_info(&mut max_slots, &mut my_slot) };
    let arr = raw.cast::<WideIoShmSlot>();
    for i in 0..max_slots.max(0) as usize {
        for j in 0..6 {
            unsafe { (*arr.add(i)).v[j].store(0, Ordering::Relaxed) };
        }
    }
}

#[cfg(feature = "testing")]
pub(crate) fn wide_shm_slot() -> *const WideIoShmSlot {
    let mut max_slots = 0;
    let mut my_slot = 0;
    unsafe { sift_cf2_rt_proc_info(&mut max_slots, &mut my_slot) };
    let mut base = WIDE_SHM.load(Ordering::Relaxed);
    if base.is_null() && unsafe { IsInParallelMode() } {
        base = unsafe { sift_dsm_find(c"sift_wide_io_stats_2".as_ptr(), ptr::null_mut()) }
            .cast::<WideIoShmSlot>();
        if !base.is_null() {
            WIDE_SHM.store(base, Ordering::Relaxed);
        }
    } else if base.is_null() && !WIDE_SHM_TRIED.load(Ordering::Relaxed) {
        /* MEM[MEM-SHM-27]: DSM wide stream I/O test counters */
        let bytes = (max_slots.max(1) as usize) * core::mem::size_of::<WideIoShmSlot>();
        base = dsm_try(c"sift_wide_io_stats_2".as_ptr(), bytes, wide_shm_init_cb)
            .cast::<WideIoShmSlot>();
        WIDE_SHM_TRIED.store(true, Ordering::Relaxed);
        if !base.is_null() {
            WIDE_SHM.store(base, Ordering::Relaxed);
        }
    }
    if base.is_null() || my_slot < 0 {
        ptr::null()
    } else {
        unsafe { base.add(my_slot as usize) }
    }
}
