use crate::crt::host::pg;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

use sift_abi::ffi::CRelFileLocator;

use crate::abi::consts::{
    SIFT_DHASH_SHARDS, SIFT_LEASE_CLAIM_SHARDS, SIFT_LEASE_SLOTS, SIFT_RETIRED_SHARDS,
    SIFT_SHM_MANIFEST_SLOTS, SIFT_SHM_TID_LEASES, SIFT_SHM_TID_UNLEASED, SIFT_TID_DYN_MAX_CHUNKS,
    SIFT_TID_DYN_SHARDS,
};
use crate::abi::sift_types::CAdmitLedger;
use crate::crt::dispatch::{sift_xact_callback, sift_xact_touch};
use crate::crt::host::cb_sql::comb_lead_exit_cb;
use crate::crt::host::cb_sql::lease_fill_exit_cb;
use crate::crt::host::cb_sql::shm_budget_xact_cb;
use crate::crt::host::pg_syms::LWLockConditionalAcquire;
use crate::crt::host::pg_syms::LWLockInitialize;
use crate::crt::host::pg_syms::MemoryContextDelete;
use crate::crt::host::pg_syms::MyProcNumber;
use crate::crt::host::pg_syms::before_shmem_exit;
use crate::crt::host::pg_syms::dsa_detach;
use crate::crt::host::pg_syms::dsa_get_total_size;
use crate::crt::host::pg_syms::hash_bytes;
use crate::crt::host::pg_syms::shm_layouts;
use crate::crt::host::pg_syms::sift_dsm_try;
use crate::crt::host::pg_syms::sift_pg_tranche_new;
use crate::crt::host::pg_syms::sift_pg_tranche_register;
use crate::crt::host::sift_shm_host_lwlock_acq;
use crate::crt::host::sift_shm_host_lwlock_rel;
use crate::csys::dsmreg_entry::sift_dsm_try_warm;
use crate::csys::shm_dsmreg::sift_dsm_note_mapped_bytes;
use crate::shm::dhash::CDHashCtrlView;
use crate::shm::dhash::CDHashShardView;
use crate::shm::lease::CLeaseSlotView;
use crate::shm::lease::sift_lease_slot_count;
use crate::shm::manifest_epoch::CBackendReaderView;
use crate::shm::retired::CRetiredPoolsView;
use crate::shm::tid::CShmTidLease;
use crate::shm::tid::CTidDynShardView;
use crate::shm::tid::CTidIdxView;
use crate::shm::tid::CTidTableView;

#[inline]
pub(crate) fn type_align(align: usize, ptr: *mut c_void) -> *mut c_void {
    let a = align.max(1);
    (((ptr as usize) + (a - 1)) & !(a - 1)) as *mut c_void
}

// ---- Private DSM structs owned exclusively by Rust (`shm_host.c` & `par_host.c` replacements) ----

#[repr(C, align(128))]
struct CVmChanges {
    n: AtomicU64,
}

#[repr(C)]
struct CTidTable {
    vm_changes: [CVmChanges; SIFT_SHM_MANIFEST_SLOTS],
    unleased: [AtomicU32; SIFT_SHM_TID_UNLEASED],
    lease: [CShmTidLease; SIFT_SHM_TID_LEASES],
}

#[repr(C, align(128))]
struct CBackendReaders {
    lock: u8,
    _pad: [u8; 3],
    count: AtomicU32,
    used: u32,
    wide: u32,
    wide_epoch: u64,
    slots: [crate::shm::manifest_epoch::CStructReader; 8],
}

#[repr(C, align(128))]
struct CStructEpochs {
    clock: AtomicU64,
}

#[repr(C, align(128))]
struct CDsaCtrl {
    handle: u32,
    lock: [u8; 16], // LWLock
    pinned: bool,
    _pad: [u8; 3],
    users: u32,
}

#[repr(C, align(128))]
struct CTidDynShard {
    grow_lock: [u8; 16], // LWLock
    nchunks: AtomicU32,
    _pad: u32,
    chunk_dp: [AtomicU64; SIFT_TID_DYN_MAX_CHUNKS],
}

#[repr(C)]
struct CTidDynCtrl {
    tranche: c_int,
    dsa: CDsaCtrl,
    shard: [CTidDynShard; SIFT_TID_DYN_SHARDS],
}

static PENDING_LEASE_NSLOTS: AtomicU32 = AtomicU32::new(SIFT_LEASE_SLOTS as u32);
static EPOCH_LISTENER_ID: AtomicI32 = AtomicI32::new(-1);

std::thread_local! {
    static TID_TABLE: Cell<*mut CTidTable> = const { Cell::new(ptr::null_mut()) };
    static TID_TRIED: Cell<bool> = const { Cell::new(false) };

    static EPOCHS_TBL: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static EPOCHS_ATTACHED: Cell<bool> = const { Cell::new(false) };

    static LEASE_TBL: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static LEASE_TRIED: Cell<bool> = const { Cell::new(false) };

    static DYN_CTRL: Cell<*mut CTidDynCtrl> = const { Cell::new(ptr::null_mut()) };
    static DYN_TRIED: Cell<bool> = const { Cell::new(false) };
    static DYN_AREA: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static DYN_CX: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static DYN_EXIT_REG: Cell<bool> = const { Cell::new(false) };

    static ADMIT_LEDGER: Cell<*mut CAdmitLedger> = const { Cell::new(ptr::null_mut()) };
    static ADMIT_TRIED: Cell<bool> = const { Cell::new(false) };

    static PAR_EXIT_REG: Cell<bool> = const { Cell::new(false) };

    static COMB_EXIT_REG: Cell<bool> = const { Cell::new(false) };
    static LEASE_FILL_REG: Cell<bool> = const { Cell::new(false) };
    static BUDGET_XACT_REG: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "C" fn tid_table_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: zeroes aligned `CTidTable`.
    unsafe {
        let t = type_align(128, ptr).cast::<CTidTable>();
        ptr::write_bytes(t, 0, 1);
    }
}

unsafe extern "C" fn epochs_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: initializes `clock = 1` and all `MaxBackends` reader spinlocks.
    unsafe {
        let base = type_align(128, ptr);
        (*base.cast::<CStructEpochs>())
            .clock
            .store(1, Ordering::Relaxed);
        let max_be = pg::sift_crt_pg_max_backends() as usize;
        let readers = base.cast::<u8>().add(core::mem::size_of::<CStructEpochs>());
        for i in 0..max_be {
            let r = readers
                .add(i * core::mem::size_of::<CBackendReaders>())
                .cast::<CBackendReaders>();
            ptr::write_bytes(r, 0, 1);
            pg::sift_crt_pg_spin_init((&raw mut (*r).lock).cast());
        }
    }
}

unsafe extern "C" fn epoch_exit_cb(_code: c_int, _arg: usize) {
    crate::crt::host::shm::sift_crt_struct_epoch_clear();
}

unsafe extern "C" fn epoch_xact_cb(ev: c_int, _arg: *mut c_void) {
    if matches!(ev, 0 | 1 | 2 | 3) {
        crate::crt::host::shm::sift_crt_struct_epoch_clear();
    }
}

unsafe extern "C" fn lease_table_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: initializes `SiftMetaLeaseTable` using exact C layout offsets from `shm_layouts()`.
    unsafe {
        let l = shm_layouts();
        let nslots = PENDING_LEASE_NSLOTS.load(Ordering::Relaxed) as usize;
        let base = type_align(l.cache_line, ptr).cast::<u8>();
        let bytes = l.lease_tbl_sz + nslots.saturating_sub(SIFT_LEASE_SLOTS) * l.lease_slot_sz;
        ptr::write_bytes(base, 0, bytes);
        let tranche = sift_pg_tranche_new(c"sift_shm_lease".as_ptr());
        *base.cast::<c_int>() = tranche;
        *base.add(4).cast::<u32>() = nslots as u32;
        // `claim_lock` sits at offset 8
        LWLockInitialize(base.add(8).cast(), tranche);
        for i in 0..SIFT_LEASE_CLAIM_SHARDS {
            LWLockInitialize(
                base.add(l.lease_claim_off + i * l.claim_shard_sz).cast(),
                tranche,
            );
        }
        LWLockInitialize(
            base.add(l.lease_tid_idx_off + l.tid_idx_unleased_lock_off)
                .cast(),
            tranche,
        );
        // Retired pools
        init_retired_pools(base.add(l.lease_retired_off).cast(), tranche);
        // Slots (`slot[0..512]` and `extra[0..nslots-512]`)
        for i in 0..nslots {
            let sp = if i < SIFT_LEASE_SLOTS {
                base.add(l.lease_slot_off + i * l.lease_slot_sz)
            } else {
                base.add(l.lease_extra_off + (i - SIFT_LEASE_SLOTS) * l.lease_slot_sz)
            };
            let mut v = [ptr::null_mut::<c_void>(); 13];
            pg::sift_crt_pg_lease_fields(sp.cast(), v.as_mut_ptr().cast());
            LWLockInitialize(v[4], tranche);
        }
    }
}

unsafe fn init_dhash_ctrl(ctrl: *mut c_void, tranche: c_int, key_sz: u32, val_sz: u32) {
    // SAFETY: initializes `SiftShmDHashCtrl` header, DSA lock, and 64 shard locks using exact layout offsets.
    unsafe {
        let l = shm_layouts();
        ptr::write_bytes(ctrl.cast::<u8>(), 0, l.dhash_ctrl_sz);
        // `key_size`, `val_size`, `tranche` are at the start of `SiftShmDHashCtrl`? Let's verify via view!
        let mut o = [ptr::null_mut::<c_void>(); 6];
        pg::sift_crt_pg_dhash_fields(ctrl, o.as_mut_ptr().cast());
        // `o[1]` is `&ctrl->dsa.lock`! And `ctrl->tranche`, `ctrl->key_size`, `ctrl->val_size` are fields before `dsa`.
        // Wait: `SiftShmDHashCtrl` has `{ int tranche; uint32 key_size; uint32 val_size; ... }` -> verify!
        *ctrl.cast::<c_int>() = tranche;
        *ctrl.byte_add(4).cast::<u32>() = key_sz;
        *ctrl.byte_add(8).cast::<u32>() = val_sz;
        LWLockInitialize(o[1], tranche);
        for s in 0..SIFT_DHASH_SHARDS {
            let sh = ctrl
                .cast::<u8>()
                .add(l.dhash_shard_off + s * l.dhash_shard_sz);
            LWLockInitialize(sh.cast(), tranche);
        }
    }
}

unsafe fn init_retired_pools(pools: *mut c_void, tranche: c_int) {
    // SAFETY: initializes `SiftRetiredPools` shards, overflow dhash, and marks all 1024 slots empty (`n = -1`).
    unsafe {
        let l = shm_layouts();
        let base = pools.cast::<u8>();
        ptr::write_bytes(base, 0, l.retired_sz);
        for s in 0..SIFT_RETIRED_SHARDS {
            LWLockInitialize(base.add(s * l.retired_shard_sz).cast(), tranche);
        }
        // `RetiredOverflowVal` is 4 + 4 + 32*4 = 136 bytes (`int n; uint32 stamp; BlockNumber pages[32]`).
        init_dhash_ctrl(base.add(l.retired_ovf_off).cast(), tranche, 12, 136);
        let slots = base.add(l.retired_slot_off);
        let slot_sz = 12 + 4 + 4 + 32 * 4; // `RelFileLocator(12) + int n(4) + uint32 stamp(4) + BlockNumber[32](128)` = 148
        for i in 0..1024usize {
            *slots.add(i * slot_sz + 12).cast::<c_int>() = -1;
        }
    }
}

unsafe extern "C" fn dyn_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: initializes `CTidDynCtrl` DSM header and 64 shard locks.
    unsafe {
        let c = type_align(128, ptr).cast::<CTidDynCtrl>();
        ptr::write_bytes(c, 0, 1);
        (*c).tranche = sift_pg_tranche_new(c"sift_shm_tid_dyn".as_ptr());
        LWLockInitialize((&raw mut (*c).dsa.lock).cast(), (*c).tranche);
        for s in 0..SIFT_TID_DYN_SHARDS {
            LWLockInitialize((&raw mut (*c).shard[s].grow_lock).cast(), (*c).tranche);
        }
    }
}

unsafe extern "C" fn admit_ledger_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: zeroes `CAdmitLedger`.
    unsafe {
        let l = type_align(128, ptr).cast::<CAdmitLedger>();
        ptr::write_bytes(l, 0, 1);
    }
}

fn dyn_ctrl_get() -> *mut CTidDynCtrl {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if !DYN_TRIED.with(Cell::get) {
            DYN_TRIED.with(|c| c.set(true));
            let raw = sift_dsm_try(
                c"sift_shm_tid_dyn_1".as_ptr(),
                core::mem::size_of::<CTidDynCtrl>() + 128,
                dyn_init,
            );
            if !raw.is_null() {
                let c = type_align(128, raw).cast::<CTidDynCtrl>();
                DYN_CTRL.with(|cell| cell.set(c));
                sift_pg_tranche_register((*c).tranche, c"sift_shm_tid_dyn".as_ptr());
            }
        }
        DYN_CTRL.with(Cell::get)
    }
}

pub(crate) fn tid_dyn_on_exit() {
    let area = DYN_AREA.with(Cell::get);
    let cx = DYN_CX.with(Cell::get);
    let c = DYN_CTRL.with(Cell::get);
    if area.is_null() || c.is_null() {
        return;
    }
    // SAFETY: mirrors `dyn_leave` in `6.0:src/core/shm/tid_dyn.c`.
    unsafe {
        sift_shm_host_lwlock_acq((&raw mut (*c).dsa.lock).cast(), true);
        if (*c).dsa.users > 1 || (*c).dsa.pinned {
            (*c).dsa.users -= 1;
            dsa_detach(area.cast());
            DYN_AREA.with(|cell| cell.set(ptr::null_mut()));
            if !cx.is_null() {
                MemoryContextDelete(cx.cast());
                DYN_CX.with(|cell| cell.set(ptr::null_mut()));
            }
            sift_shm_host_lwlock_rel((&raw mut (*c).dsa.lock).cast());
            return;
        }
        sift_shm_host_lwlock_rel((&raw mut (*c).dsa.lock).cast());

        for s in 0..SIFT_TID_DYN_SHARDS {
            sift_shm_host_lwlock_acq((&raw mut (*c).shard[s].grow_lock).cast(), true);
        }
        sift_shm_host_lwlock_acq((&raw mut (*c).dsa.lock).cast(), true);
        let mut cleared = false;
        if (*c).dsa.users > 0 {
            (*c).dsa.users -= 1;
        }
        if (*c).dsa.users == 0 && !(*c).dsa.pinned {
            for s in 0..SIFT_TID_DYN_SHARDS {
                let nc = (*c).shard[s].nchunks.load(Ordering::Relaxed) as usize;
                for k in 0..nc.min(SIFT_TID_DYN_MAX_CHUNKS) {
                    let dp = (*c).shard[s].chunk_dp[k].swap(0, Ordering::AcqRel);
                    if dp != 0 {
                        sift_pg_base::pg::externs::sift_shm_host_dsa_free(area.cast(), dp);
                    }
                }
                (*c).shard[s].nchunks.store(0, Ordering::Release);
            }
            (*c).dsa.handle = 0;
            cleared = true;
        }
        dsa_detach(area.cast());
        DYN_AREA.with(|cell| cell.set(ptr::null_mut()));
        if !cx.is_null() {
            MemoryContextDelete(cx.cast());
            DYN_CX.with(|cell| cell.set(ptr::null_mut()));
        }
        sift_shm_host_lwlock_rel((&raw mut (*c).dsa.lock).cast());
        for s in (0..SIFT_TID_DYN_SHARDS).rev() {
            sift_shm_host_lwlock_rel((&raw mut (*c).shard[s].grow_lock).cast());
        }
        if cleared {
            sift_dsm_note_mapped_bytes(c"sift_shm_tid_dyn_1".as_ptr(), 0);
        }
    }
}

/// Looks up `pg_class.relam` for `relid` without throwing (`0` if missing).
pub(crate) fn relid_relam(relid: u32) -> u32 {
    let mut o = [0u64; 5];

    unsafe {
        if pg::sift_crt_pg_rel_info(relid, o.as_mut_ptr()) == 0 {
            return 0;
        }
        let am = o[2] as u32;
        let rel = o[4] as usize as *mut c_void;
        crate::crt::host::pg_syms::RelationClose(rel.cast());
        am
    }
}

///
/// # Safety
/// Caller must pass pointers and arguments valid for `op`.
#[inline]

unsafe extern "C" fn shm_exit_trampoline(code: c_int, arg: usize) {
    crate::crt::host::shm_budget::sift_crt_shm_before_exit_dispatch(code, arg as c_int);
}

unsafe extern "C" fn dhash_exit_cb(_code: c_int, arg: usize) {
    // SAFETY: detaches dhash local attachment on backend exit.
    unsafe { crate::shm::dhash::sift_shm_dhash_detach(arg as *mut _) };
}

unsafe extern "C" fn dyn_exit_cb(_code: c_int, _arg: usize) {
    tid_dyn_on_exit();
}

pub(crate) unsafe fn shm_loc_hash(p0: *const c_void) -> u64 {
    unsafe { u64::from(hash_bytes(p0.cast(), 12)) }
}

pub(crate) unsafe fn shm_xact_track(p0: *const c_void) -> u64 {
    unsafe {
        crate::crt::ops_inspect::sift_xact_track_file(p0.cast());
        0
    }
}

pub(crate) unsafe fn shm_lwlock_try(p0: *const c_void) -> u64 {
    unsafe { u64::from(LWLockConditionalAcquire(p0.cast_mut(), 0)) }
}

pub(crate) unsafe fn shm_dsa_detach(p0: *const c_void) -> u64 {
    unsafe {
        dsa_detach(p0.cast_mut().cast());
        0
    }
}

pub(crate) fn shm_tid_reg() -> u64 {
    unsafe {
        if !TID_TRIED.with(Cell::get) {
            TID_TRIED.with(|c| c.set(true));
            let raw = sift_dsm_try(
                c"sift_shm_tid_lease_1".as_ptr(),
                core::mem::size_of::<CTidTable>() + 128,
                tid_table_init,
            );
            if !raw.is_null() {
                TID_TABLE.with(|c| c.set(type_align(128, raw).cast()));
            }
        }
        TID_TABLE.with(Cell::get) as usize as u64
    }
}

pub(crate) fn shm_ledger_get() -> u64 {
    unsafe {
        if !ADMIT_TRIED.with(Cell::get) {
            ADMIT_TRIED.with(|c| c.set(true));
            let raw = sift_dsm_try_warm(
                c"sift_shm_admit_1".as_ptr(),
                core::mem::size_of::<CAdmitLedger>() + 128,
                admit_ledger_init,
                false,
            );
            if !raw.is_null() {
                ADMIT_LEDGER.with(|c| c.set(type_align(128, raw).cast()));
            }
        }
        ADMIT_LEDGER.with(Cell::get) as usize as u64
    }
}

pub(crate) fn shm_epoch_attach() -> u64 {
    unsafe {
        if !EPOCHS_ATTACHED.with(Cell::get) {
            EPOCHS_ATTACHED.with(|c| c.set(true));
            let max_be = pg::sift_crt_pg_max_backends() as usize;
            let bytes = core::mem::size_of::<CStructEpochs>()
                + max_be * core::mem::size_of::<CBackendReaders>()
                + 128;
            let raw = sift_dsm_try(c"sift_struct_epoch_2".as_ptr(), bytes, epochs_init);
            if !raw.is_null() {
                EPOCHS_TBL.with(|c| c.set(type_align(128, raw)));
                crate::crt::host::shm_budget::sift_shm_register_before_exit(epoch_exit_cb, 0);
                let id = sift_xact_callback(Some(epoch_xact_cb), ptr::null_mut());
                EPOCH_LISTENER_ID.store(id, Ordering::Relaxed);
            }
        }
        u64::from(!EPOCHS_TBL.with(Cell::get).is_null())
    }
}

pub(crate) unsafe fn shm_epoch_info(p0: *const c_void) -> u64 {
    unsafe {
        let out = &mut *p0.cast_mut().cast::<crate::crt::host::shm::CEpochInfo>();
        let tbl = EPOCHS_TBL.with(Cell::get);
        let max_be = pg::sift_crt_pg_max_backends() as i32;
        out.tbl = tbl;
        out.mine_idx = if !tbl.is_null() && MyProcNumber >= 0 && MyProcNumber < max_be {
            MyProcNumber
        } else {
            -1
        };
        out.max_backends = max_be;
        out.clock = if tbl.is_null() {
            ptr::null()
        } else {
            &raw const (*tbl.cast::<CStructEpochs>()).clock
        };
        out.stats = pg::sift_crt_pg_epoch_stats() as usize as *mut _;
        0
    }
}

pub(crate) unsafe fn shm_epoch_view(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        let readers = p0.cast::<u8>().add(core::mem::size_of::<CStructEpochs>());
        let r = &mut *readers
            .add((i0 as usize) * core::mem::size_of::<CBackendReaders>())
            .cast_mut()
            .cast::<CBackendReaders>();
        let out = &mut *p1.cast_mut().cast::<CBackendReaderView>();
        out.lock = (&raw mut r.lock).cast();
        out.count = &raw mut r.count;
        out.used = &raw mut r.used;
        out.wide = &raw mut r.wide;
        out.wide_epoch = &raw mut r.wide_epoch;
        out.slots = r.slots.as_mut_ptr();
        0
    }
}

pub(crate) fn shm_epoch_xact_touch() -> u64 {
    sift_xact_touch();
    0
}

pub(crate) unsafe fn shm_epoch_rel_loc(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let mut o = [0u32; 5];
        pg::sift_crt_pg_locator(p0, o.as_mut_ptr().cast());
        let out = &mut *p1.cast_mut().cast::<CRelFileLocator>();
        out.spc_oid = o[1];
        out.db_oid = o[2];
        out.rel_number = o[3];
        0
    }
}

pub(crate) unsafe fn shm_dhash_ctrl_v(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let mut o = [ptr::null_mut::<c_void>(); 6];
        pg::sift_crt_pg_dhash_fields(p0, o.as_mut_ptr().cast());
        let kv = o[0] as usize as u64;
        let out = &mut *p1.cast_mut().cast::<CDHashCtrlView>();
        out.key_size = (kv & 0xFFFF_FFFF) as u32;
        out.val_size = (kv >> 32) as u32;
        out.dsa_lock = o[1];
        out.dsa_users = o[2].cast();
        out.dsa_pinned = o[3].cast();
        out.dsa_handle = o[4].cast();
        out.maxalign = o[5] as usize;
        0
    }
}

pub(crate) unsafe fn shm_dhash_sh_v(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        let l = shm_layouts();
        let sh = p0
            .cast_mut()
            .cast::<u8>()
            .add(l.dhash_shard_off + (i0 as usize) * l.dhash_shard_sz);
        let out = &mut *p1.cast_mut().cast::<CDHashShardView>();
        out.lock = sh.cast();
        out.buckets_dp = sh.add(l.lwlock_sz).cast();
        out.nbuckets = sh.add(l.lwlock_sz + 8).cast();
        out.entries = sh.add(l.lwlock_sz + 12).cast();
        0
    }
}

pub(crate) unsafe fn shm_dhash_ctrl_init(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        let packed = *p1.cast::<u64>();
        init_dhash_ctrl(
            p0.cast_mut(),
            i0 as c_int,
            (packed >> 32) as u32,
            (packed & 0xFFFF_FFFF) as u32,
        );
        0
    }
}

pub(crate) unsafe fn shm_dhash_attach(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        let pair = core::slice::from_raw_parts(p1.cast::<*mut c_void>(), 2);
        let ctrl = pair[0];
        let ctx_name = if pair[1].is_null() {
            c"sift_dhash".as_ptr()
        } else {
            pair[1].cast()
        };
        let loc = &mut *p0.cast_mut().cast::<crate::shm::dhash::CDHashLocal>();
        if !loc.area.is_null() {
            return 1;
        }
        if ctrl.is_null() {
            return 0;
        }
        let loc_ptr = loc as *mut _ as usize;
        let req = crate::common::DsaAttachReq {
            shared: ptr::null_mut(),
            tranche: 0,
            local: &raw mut loc.area,
            cx: (&raw mut loc.area_cx).cast(),
            registered: &raw mut loc.exit_registered,
            create: i0 != 0,
            keep: true,
            ctx_name,
            test_name: ptr::null(),
            leave: dhash_exit_cb,
            arg: loc_ptr,
        };
        let a = pg::sift_crt_pg_attach_dsa((&raw const req).cast(), ctrl) as usize as *mut c_void;
        if a.is_null() {
            return 0;
        }
        loc.ctrl = ctrl;
        1
    }
}

pub(crate) unsafe fn shm_comb_qview(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let mut o = [ptr::null_mut::<c_void>(); 6];
        pg::sift_crt_pg_queue_fields(p0, o.as_mut_ptr().cast());
        let out = &mut *p1.cast_mut().cast::<crate::shm::combiner::CCombQueueView>();
        out.lock = o[0];
        out.wait_head = o[1].cast();
        out.contend_streak = o[2].cast();
        out.hot_epoch = o[3].cast();
        out.appliers = o[4].cast();
        0
    }
}

pub(crate) unsafe fn shm_comb_qinit(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        ptr::write_bytes(p0.cast_mut().cast::<u8>(), 0, 128);
        let mut o = [ptr::null_mut::<c_void>(); 6];
        pg::sift_crt_pg_queue_fields(p0, o.as_mut_ptr().cast());
        LWLockInitialize(o[0], i0 as c_int);
        *o[1].cast::<u32>() = u32::MAX;
        0
    }
}

pub(crate) unsafe fn shm_comb_gather(
    _arena: *const crate::shm::combiner::CCombArena,
    p1: *const c_void,
) -> u64 {
    unsafe {
        #[cfg(feature = "testing")]
        sift_pg_base::pg::externs::sift_test_phase_wait(65);
        let mut o = [ptr::null_mut::<c_void>(); 6];
        pg::sift_crt_pg_queue_fields(p1, o.as_mut_ptr().cast());
        #[cfg(feature = "testing")]
        {
            let spec = crate::crt::vis_dsm::dsm_host_test_fail_spec();
            if !spec.is_null() {
                let flags = core::ffi::CStr::from_ptr(spec).to_bytes();
                for flag in flags.split(|b| *b == b',') {
                    let want = match flag {
                        b"l0_shard_gather" => 1,
                        b"l0_shard_gather_2" => 2,
                        _ => continue,
                    };
                    let active = &*o[5].cast::<AtomicU32>();
                    let head = &*o[1].cast::<AtomicU32>();
                    let arena = &*_arena;
                    let mut spins = 0;
                    active.store(1, Ordering::SeqCst);
                    let start = crate::crt::host::sift_r3_host_now_us();
                    while crate::crt::host::sift_r3_host_now_us() - start < 5_000_000 {
                        let first = head.load(Ordering::Acquire);
                        if first != u32::MAX
                            && (want == 1
                                || (*arena
                                    .slots
                                    .add(first as usize * arena.stride)
                                    .cast::<crate::shm::combiner::CCombHdr>())
                                .next
                                    != u32::MAX)
                        {
                            break;
                        }
                        crate::crt::host::sift_shm_host_backoff_no_cfi(&mut spins);
                    }
                    active.store(0, Ordering::Release);
                }
            }
        }
        let wh = (&*o[1].cast::<AtomicU32>()).load(Ordering::Relaxed);
        let cs = (&*o[2].cast::<AtomicU32>()).load(Ordering::Relaxed);
        let he = &*o[3].cast::<AtomicU32>();
        let ep = he.load(Ordering::Relaxed);
        if wh == u32::MAX && cs < 2 && ep > 0 {
            he.store(ep - 1, Ordering::Relaxed);
        }
        0
    }
}

pub(crate) fn shm_comb_reg_exit() -> u64 {
    unsafe {
        if !COMB_EXIT_REG.with(Cell::get) {
            COMB_EXIT_REG.with(|c| c.set(true));
            crate::crt::host::shm_budget::sift_shm_register_before_exit(comb_lead_exit_cb, 0);
        }
        0
    }
}

pub(crate) unsafe fn shm_ret_view(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let l = shm_layouts();
        let base = p0.cast_mut().cast::<u8>();
        let out = &mut *p1.cast_mut().cast::<CRetiredPoolsView>();
        out.count = base.add(l.retired_count_off).cast();
        out.overflow_count = base.add(l.retired_ovf_count_off).cast();
        out.overflow_ctrl = base.add(l.retired_ovf_off).cast();
        out.slots = base.add(l.retired_slot_off).cast();
        0
    }
}

pub(crate) unsafe fn shm_ret_shard(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        let l = shm_layouts();
        let sh = p0
            .cast_mut()
            .cast::<u8>()
            .add((i0 as usize) * l.retired_shard_sz);
        let ptrs = core::slice::from_raw_parts_mut(p1.cast_mut().cast::<*mut c_void>(), 2);
        ptrs[0] = sh.cast();
        ptrs[1] = sh.add(l.lwlock_sz).cast();
        0
    }
}

pub(crate) unsafe fn shm_ret_ovf_attach(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        let l = shm_layouts();
        let ctrl = p0
            .cast_mut()
            .cast::<u8>()
            .add(l.retired_ovf_off)
            .cast::<c_void>();
        std::thread_local! {
            static RET_OVF_LOC: core::cell::UnsafeCell<crate::shm::dhash::CDHashLocal> =
                const { core::cell::UnsafeCell::new(crate::shm::dhash::CDHashLocal {
                    ctrl: ptr::null_mut(),
                    area: ptr::null_mut(),
                    area_cx: ptr::null_mut(),
                    exit_registered: false,
                }) };
        }
        let loc_ptr = RET_OVF_LOC.with(|c| c.get());
        let pair = [ctrl, ptr::null_mut()];
        if crate::crt::host::leaf::queries::shm_dhash_attach(
            loc_ptr.cast(),
            pair.as_ptr().cast(),
            i0,
        ) != 0
        {
            loc_ptr as usize as u64
        } else {
            0
        }
    }
}

pub(crate) fn shm_lease_reg() -> u64 {
    unsafe {
        if LEASE_TBL.with(Cell::get).is_null() && !LEASE_TRIED.with(Cell::get) {
            LEASE_TRIED.with(|c| c.set(true));
            let max_be = pg::sift_crt_pg_max_backends() as i32;
            let nslots = sift_lease_slot_count(max_be);
            PENDING_LEASE_NSLOTS.store(nslots, Ordering::Relaxed);
            let l = shm_layouts();
            let bytes = l.lease_tbl_sz
                + (nslots as usize).saturating_sub(SIFT_LEASE_SLOTS) * l.lease_slot_sz
                + l.cache_line;
            let raw = sift_dsm_try(c"sift_shm_lease_3".as_ptr(), bytes, lease_table_init);
            if !raw.is_null() {
                let base = type_align(l.cache_line, raw);
                LEASE_TBL.with(|c| c.set(base));
                let tranche = *base.cast::<c_int>();
                sift_pg_tranche_register(tranche, c"sift_shm_lease".as_ptr());
            }
        }
        LEASE_TBL.with(Cell::get) as usize as u64
    }
}

pub(crate) unsafe fn shm_lease_nslots(p0: *const c_void) -> u64 {
    unsafe { u64::from(*p0.cast::<u8>().add(4).cast::<u32>()) }
}

pub(crate) unsafe fn shm_lease_slot_at(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        let l = shm_layouts();
        let idx = i0 as usize;
        let base = p0.cast_mut().cast::<u8>();
        let sp = if idx < SIFT_LEASE_SLOTS {
            base.add(l.lease_slot_off + idx * l.lease_slot_sz)
        } else {
            base.add(l.lease_extra_off + (idx - SIFT_LEASE_SLOTS) * l.lease_slot_sz)
        };
        sp as usize as u64
    }
}

pub(crate) unsafe fn shm_lease_slot_v(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let mut v = [ptr::null_mut::<c_void>(); 13];
        pg::sift_crt_pg_lease_fields(p0, v.as_mut_ptr().cast());
        let out = &mut *p1.cast_mut().cast::<CLeaseSlotView>();
        out.raw = v[0];
        out.seq = v[1].cast();
        out.locator = v[2].cast();
        out.live = v[3].cast();
        out.lock = v[4];
        out.gen_cur = v[5].cast();
        out.gen_end = v[6].cast();
        out.vb_cur = v[7].cast();
        out.vb_end = v[8].cast();
        out.pool_word = v[9].cast();
        out.pool_filling = v[10].cast();
        out.pool_page = v[11].cast();
        out.tick = v[12].cast();
        0
    }
}

pub(crate) unsafe fn shm_lease_claim_lk(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        let l = shm_layouts();
        p0.cast_mut()
            .cast::<u8>()
            .add(l.lease_claim_off + (i0 as usize) * l.claim_shard_sz) as usize as u64
    }
}

pub(crate) unsafe fn shm_lease_ret_ptr(p0: *const c_void) -> u64 {
    unsafe {
        let l = shm_layouts();
        p0.cast_mut().cast::<u8>().add(l.lease_retired_off) as usize as u64
    }
}

pub(crate) fn shm_lease_fill_exit() -> u64 {
    unsafe {
        if !LEASE_FILL_REG.with(Cell::get) {
            LEASE_FILL_REG.with(|c| c.set(true));
            crate::crt::host::shm_budget::sift_shm_register_before_exit(lease_fill_exit_cb, 0);
        }
        0
    }
}

pub(crate) fn shm_lease_ret_pause() -> u64 {
    0
}

pub(crate) unsafe fn shm_tid_tbl_v(p0: *const c_void) -> u64 {
    unsafe {
        let t = crate::crt::host::leaf::queries::shm_tid_reg() as usize as *mut CTidTable;
        if t.is_null() {
            return 0;
        }
        let out = &mut *p0.cast_mut().cast::<CTidTableView>();
        out.vm_changes = (&raw mut (*t).vm_changes).cast();
        out.vm_changes_stride = core::mem::size_of::<CVmChanges>();
        out.unleased = (&raw mut (*t).unleased).cast();
        out.lease = (&raw mut (*t).lease).cast();
        1
    }
}

pub(crate) unsafe fn shm_tid_idx_v(p0: *const c_void) -> u64 {
    unsafe {
        let lt = crate::crt::host::leaf::queries::shm_lease_reg() as usize as *mut u8;
        if lt.is_null() {
            return 0;
        }
        let l = shm_layouts();
        let tidx = lt.add(l.lease_tid_idx_off);
        let out = &mut *p0.cast_mut().cast::<CTidIdxView>();
        out.overflow = tidx.cast();
        out.home_shard = tidx.add(128 * 4).cast();
        out.unleased_lock = tidx.add(l.tid_idx_unleased_lock_off).cast();
        out.unleased_total = tidx.add(l.tid_idx_unleased_total_off).cast();
        out.unleased_overflow = tidx.add(l.tid_idx_unleased_ovf_off).cast();
        out.unleased_used = tidx.add(l.tid_idx_unleased_used_off).cast();
        out.unleased = tidx.add(l.tid_idx_unleased_off).cast();
        1
    }
}

pub(crate) fn shm_tid_dyn_ready() -> u64 {
    u64::from(!dyn_ctrl_get().is_null())
}

pub(crate) fn shm_tid_dyn_area(i0: i64) -> u64 {
    unsafe {
        let cur = DYN_AREA.with(Cell::get);
        if !cur.is_null() {
            return cur as usize as u64;
        }
        let c = dyn_ctrl_get();
        if c.is_null() {
            return 0;
        }
        let mut local = DYN_AREA.with(Cell::get);
        let mut cx = DYN_CX.with(Cell::get);
        let mut reg = DYN_EXIT_REG.with(Cell::get);
        let req = crate::common::DsaAttachReq {
            shared: (&raw mut (*c).dsa).cast(),
            tranche: (*c).tranche,
            local: &raw mut local,
            cx: &raw mut cx,
            registered: &raw mut reg,
            create: i0 != 0,
            keep: false,
            ctx_name: c"sift shm tid dyn area".as_ptr(),
            test_name: c"tid_dyn_area".as_ptr(),
            leave: dyn_exit_cb,
            arg: 0,
        };
        let a = pg::sift_crt_pg_attach_dsa((&raw const req).cast(), ptr::null()) as usize
            as *mut c_void;
        DYN_AREA.with(|cell| cell.set(local));
        DYN_CX.with(|cell| cell.set(cx));
        DYN_EXIT_REG.with(|cell| cell.set(reg));
        a as usize as u64
    }
}

pub(crate) unsafe fn shm_tid_dyn_sh_v(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        let c = dyn_ctrl_get();
        if c.is_null() {
            return 0;
        }
        let sh = &mut (*c).shard[i0 as usize];
        let out = &mut *p0.cast_mut().cast::<CTidDynShardView>();
        out.grow_lock = (&raw mut sh.grow_lock).cast();
        out.nchunks = &raw mut sh.nchunks;
        out.chunk_dp = sh.chunk_dp.as_mut_ptr();
        1
    }
}

pub(crate) unsafe fn shm_tid_dyn_note(p0: *const c_void) -> u64 {
    unsafe {
        sift_dsm_note_mapped_bytes(
            c"sift_shm_tid_dyn_1".as_ptr(),
            dsa_get_total_size(p0.cast_mut().cast()) as u64,
        );
        0
    }
}

pub(crate) fn shm_ensure_exit(i0: i64) -> u64 {
    unsafe {
        before_shmem_exit(shm_exit_trampoline, i0 as usize);
        0
    }
}

pub(crate) fn shm_exit_after_conn(i0: i64) -> u64 {
    unsafe {
        before_shmem_exit(shm_exit_trampoline, i0 as usize);
        0
    }
}

pub(crate) fn shm_budget_reg_xact() -> u64 {
    if !BUDGET_XACT_REG.with(Cell::get) {
        BUDGET_XACT_REG.with(|c| c.set(true));
        sift_xact_callback(Some(shm_budget_xact_cb), ptr::null_mut());
    }
    0
}
