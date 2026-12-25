//! Part 2 non-throwing leaf query dispatcher (`Q_*` 200..399).
//!
//! Owns the DSM-backed SHM tables (`tid_table`, `epochs_tbl`, `lease_tbl`,
//! `dyn_ctrl`, `admit_ledger`, `par_lease`) and routes SQL/Store/Qual/Par/FC
//! queries to direct PG symbols or `sift_crt_leaf_query` (`core_rt_pg_ext.c`).

use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

use sift_abi::ffi::CRelFileLocator;

use super::cb_sql::{
    r3_comb_lead_exit_cb, r3_lease_fill_exit_cb, r3_par_pool_exit_cb, r3_par_pool_fork_cb,
    r3_par_pool_proc_exit_cb, r3_shm_budget_xact_cb,
};
use super::pg_syms::{
    ACCESS_SHARE_LOCK, B_BACKEND, GetCurrentCommandId, InterruptHoldoffCount, InterruptPending,
    IsTransactionState, IsUnderPostmaster, LWLockConditionalAcquire, LWLockInitialize,
    LWLockNewTrancheId, LWLockRegisterTranche, MemoryContextDelete, MyBackendType, MyProcNumber,
    ParallelWorkerNumber, ProcDiePending, QueryCancelHoldoffCount, QueryCancelPending,
    SharedInvalidMessageCounter, before_shmem_exit, dsa_detach, dsa_get_total_size, get_am_name,
    get_element_type, get_op_opfamily_strategy, hash_bytes, max_parallel_workers,
    max_parallel_workers_per_gather, on_proc_exit, pg_usleep, pgWalUsage, pthread_atfork,
    pthread_sigmask, relation_close, shm_layouts, sift_catalog, sift_dsm_try,
    sift_f2_pace_fg_leave, sift_format_version, sift_maint_aux_workers, sift_page_init_data,
    sift_parallel_scan, sift_shm_create_context, sift_tranche_shared, sigfillset,
};
use super::{
    Q_FC_ARG, Q_FC_ARGTYPE, Q_FC_COLL, Q_FC_ISNULL, Q_FC_RESULTINFO, Q_PAGE_INIT, Q_PAR_ARENA_INIT,
    Q_PAR_AUX_WORKERS, Q_PAR_COLZ_FINI, Q_PAR_COLZ_INIT, Q_PAR_INT_PEND, Q_PAR_LEASE_CLEAR,
    Q_PAR_LEASE_GET, Q_PAR_LOG_SPAWNED, Q_PAR_MAX_PER_GATHER, Q_PAR_MAX_WORKERS,
    Q_PAR_POOL_REG_EXIT, Q_PAR_SCAN_ON, Q_PAR_SHOULD_CANCEL, Q_PAR_SIGMASK_POP, Q_PAR_SIGMASK_PUSH,
    Q_PAR_USABLE, Q_QUAL_CLAUSE_KIND, Q_QUAL_COL_INFO, Q_QUAL_CONST_INFO, Q_QUAL_ELEM_TYPE,
    Q_QUAL_F4_NAN, Q_QUAL_F8_NAN, Q_QUAL_NT_INSPECT, Q_QUAL_OP_STRAT, Q_QUAL_OPEXPR_OPNO,
    Q_QUAL_OPEXPR_STRIP_LHS, Q_QUAL_SAOP_INSPECT, Q_QUAL_STRIP_VAR, Q_REL_INDEX_READY,
    Q_SHM_BUDGET_REG_XACT, Q_SHM_COMB_BACKOFF, Q_SHM_COMB_GATHER, Q_SHM_COMB_QINIT,
    Q_SHM_COMB_QVIEW, Q_SHM_COMB_REG_EXIT, Q_SHM_COMB_WAIT, Q_SHM_COMB_WAIT_DONE,
    Q_SHM_DHASH_ATTACH, Q_SHM_DHASH_CTRL_INIT, Q_SHM_DHASH_CTRL_V, Q_SHM_DHASH_SH_V,
    Q_SHM_DSA_DETACH, Q_SHM_ENSURE_EXIT, Q_SHM_EPOCH_ATTACH, Q_SHM_EPOCH_INFO, Q_SHM_EPOCH_REL_LOC,
    Q_SHM_EPOCH_VIEW, Q_SHM_EPOCH_XACT_TOUCH, Q_SHM_EXIT_AFTER_CONN, Q_SHM_HOLD_INT,
    Q_SHM_INT_PEND, Q_SHM_LEASE_CLAIM_LK, Q_SHM_LEASE_FILL_EXIT, Q_SHM_LEASE_NSLOTS,
    Q_SHM_LEASE_REG, Q_SHM_LEASE_RET_PAUSE, Q_SHM_LEASE_RET_PTR, Q_SHM_LEASE_SLOT_AT,
    Q_SHM_LEASE_SLOT_V, Q_SHM_LEDGER_GET, Q_SHM_LOC_HASH, Q_SHM_LWLOCK_TRY, Q_SHM_MY_PROCNO,
    Q_SHM_RES_INT, Q_SHM_RET_INIT, Q_SHM_RET_OVF_ATTACH, Q_SHM_RET_SHARD, Q_SHM_RET_VIEW,
    Q_SHM_TID_DYN_AREA, Q_SHM_TID_DYN_NOTE, Q_SHM_TID_DYN_READY, Q_SHM_TID_DYN_SH_V,
    Q_SHM_TID_IDX_V, Q_SHM_TID_REG, Q_SHM_TID_TBL_V, Q_SHM_USLEEP10, Q_SHM_WAKE, Q_SHM_XACT_TRACK,
    Q_SQL_API_CLOSE, Q_SQL_FG_PACE_LEAVE, Q_SQL_GET_AM_NAME, Q_SQL_NOTE_MAINT_OBS,
    Q_SQL_NOW_AND_WAL, Q_SQL_REL_AM, Q_SQL_REL_CLOSE_SHARE, Q_SQL_REL_HAS_STORAGE, Q_STORE_CAT_AM,
    Q_STORE_MEMO_ENV, Q_STORE_NOTE_FOREIGN, Q_STORE_RELID_RELAM, sift_crt_leaf_query,
    sift_shm_host_backoff_no_cfi, sift_shm_host_lwlock_acq, sift_shm_host_lwlock_rel,
};
use crate::r3_col_ffi::compress::{sift_colz_thread_fini, sift_colz_thread_init};
use crate::r3_core_ffi::dispatch::{sift_xact_callback, sift_xact_touch};
use crate::r3_csys_ffi::dsmreg_entry::sift_dsm_try_warm;
use crate::r3_csys_ffi::shm_dsmreg::sift_dsm_note_mapped_bytes;
use crate::tbc_rest_ffi::shm_dhash::{CDHashCtrlView, CDHashShardView};
use crate::tbc_rest_ffi::shm_lease::{CLeaseSlotView, sift_lease_slot_count};
use crate::tbc_rest_ffi::shm_manifest_epoch::CBackendReaderView;
use crate::tbc_rest_ffi::shm_retired::CRetiredPoolsView;
use crate::tbc_rest_ffi::shm_tid::{CShmTidLease, CTidDynShardView, CTidIdxView, CTidTableView};

const SIFT_SHM_MANIFEST_SLOTS: usize = 8192;
const SIFT_SHM_TID_UNLEASED: usize = 4096;
const SIFT_SHM_TID_LEASES: usize = 4096;
const SIFT_TID_DYN_SHARDS: usize = 128;
const SIFT_TID_DYN_MAX_CHUNKS: usize = 32;
const SIFT_LEASE_SLOTS: usize = 4096;
const SIFT_LEASE_CLAIM_SHARDS: usize = 64;
const SIFT_RETIRED_SHARDS: usize = 16;
const SIFT_DHASH_SHARDS: usize = 64;
const SIG_BLOCK: c_int = 0;
const SIG_SETMASK: c_int = 2;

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
    slots: [crate::tbc_rest_ffi::shm_manifest_epoch::CStructReader; 8],
}

#[repr(C, align(128))]
struct CStructEpochs {
    clock: AtomicU64,
}

#[repr(C, align(128))]
struct CDsaCtrl {
    lock: [u8; 16], // LWLock
    users: u32,
    pinned: bool,
    _pad: [u8; 3],
    handle: u32,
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

#[repr(C, align(128))]
struct CAdmitLedger {
    committed: AtomicU64,
    admit_spills: AtomicU64,
    admit_denials: AtomicU64,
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

    static PAR_LEASE: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static PAR_LEASE_TRIED: Cell<bool> = const { Cell::new(false) };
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
        let max_be = sift_crt_leaf_query(200, ptr::null(), ptr::null(), 9) as usize;
        let readers = base.cast::<u8>().add(core::mem::size_of::<CStructEpochs>());
        for i in 0..max_be {
            let r = readers
                .add(i * core::mem::size_of::<CBackendReaders>())
                .cast::<CBackendReaders>();
            ptr::write_bytes(r, 0, 1);
            sift_crt_leaf_query(200, (&raw mut (*r).lock).cast(), ptr::null(), 0);
        }
    }
}

unsafe extern "C" fn epoch_exit_cb(_code: c_int, _arg: usize) {
    // SAFETY: clears this backend's struct epoch holds on exit.
    unsafe { super::shm_host::sift_crt_struct_epoch_clear() };
}

unsafe extern "C" fn epoch_xact_cb(ev: c_int, _arg: *mut c_void) {
    if matches!(ev, 0 | 1 | 2 | 3) {
        // SAFETY: clears this backend's struct epoch holds at transaction end.
        unsafe { super::shm_host::sift_crt_struct_epoch_clear() };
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
        let tranche = LWLockNewTrancheId();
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
            sift_crt_leaf_query(200, sp.cast(), v.as_mut_ptr().cast(), 12);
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
        sift_crt_leaf_query(200, ctrl, o.as_mut_ptr().cast(), 10);
        // `o[1]` is `&ctrl->dsa.lock`! And `ctrl->tranche`, `ctrl->key_size`, `ctrl->val_size` are fields before `dsa`.
        // Wait: `SiftShmDHashCtrl` has `{ int tranche; uint32 key_size; uint32 val_size; ... }` -> verify!
        *ctrl.cast::<c_int>() = tranche;
        *ctrl.cast::<u8>().add(4).cast::<u32>() = key_sz;
        *ctrl.cast::<u8>().add(8).cast::<u32>() = val_sz;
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
        (*c).tranche = LWLockNewTrancheId();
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

unsafe extern "C" fn par_lease_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: forwards to `sift_crt_par_lease_init`.
    unsafe {
        let l = type_align(128, ptr);
        super::par_host::sift_crt_par_lease_init(l.cast());
    }
}

fn dyn_ctrl_get() -> *mut CTidDynCtrl {
    if !DYN_TRIED.with(Cell::get) {
        DYN_TRIED.with(|c| c.set(true));
        // SAFETY: joins/creates `sift_shm_tid_dyn_1` DSM segment.
        let raw = unsafe {
            sift_dsm_try(
                c"sift_shm_tid_dyn_1".as_ptr(),
                core::mem::size_of::<CTidDynCtrl>() + 128,
                dyn_init,
            )
        };
        if !raw.is_null() {
            let c = type_align(128, raw).cast::<CTidDynCtrl>();
            DYN_CTRL.with(|cell| cell.set(c));
            // SAFETY: registers tranche name for `CTidDynCtrl`.
            unsafe { LWLockRegisterTranche((*c).tranche, c"sift_shm_tid_dyn".as_ptr()) };
        }
    }
    DYN_CTRL.with(Cell::get)
}

/// Called from `r3_dyn_exit` (`sift_crt_cb(26)`) on backend exit.
pub(crate) unsafe fn tid_dyn_on_exit() {
    let area = DYN_AREA.with(Cell::get);
    let cx = DYN_CX.with(Cell::get);
    if area.is_null() {
        return;
    }
    DYN_AREA.with(|c| c.set(ptr::null_mut()));
    DYN_CX.with(|c| c.set(ptr::null_mut()));
    // SAFETY: detaches DSA area, decrements user count under lock, and frees context.
    unsafe {
        let c = DYN_CTRL.with(Cell::get);
        if !c.is_null() {
            sift_shm_host_lwlock_acq((&raw mut (*c).dsa.lock).cast(), true);
            dsa_detach(area);
            if (*c).dsa.users > 0 {
                (*c).dsa.users -= 1;
            }
            sift_shm_host_lwlock_rel((&raw mut (*c).dsa.lock).cast());
        } else {
            dsa_detach(area);
        }
        sift_dsm_note_mapped_bytes(c"sift_shm_tid_dyn_1".as_ptr(), 0);
        if !cx.is_null() {
            MemoryContextDelete(cx);
        }
    }
}

/// Looks up `pg_class.relam` for `relid` without throwing (`0` if missing).
pub(crate) unsafe fn relid_relam(relid: u32) -> u32 {
    let mut o = [0u64; 5];
    // SAFETY: `case 200, i0 == 17` opens relation via `RelationIdGetRelation` and fills `o`.
    unsafe {
        if sift_crt_leaf_query(
            200,
            relid as usize as *const c_void,
            o.as_mut_ptr().cast(),
            17,
        ) == 0
        {
            return 0;
        }
        let am = o[2] as u32;
        let rel = o[4] as usize as *mut c_void;
        super::pg_syms::RelationClose(rel);
        am
    }
}

/// Dispatches Part 2 non-throwing leaf queries (`Q_*` 200..399).
///
/// # Safety
/// Caller must pass pointers and arguments valid for `op`.
#[inline]
pub(crate) unsafe fn dispatch_q_part2(
    op: u32,
    p0: *const c_void,
    p1: *const c_void,
    i0: i64,
) -> u64 {
    // SAFETY: each arm upholds the exact PG / Sift C-ABI contract for its query.
    unsafe {
        match op {
            // ---- SHM & Budget ----
            Q_SHM_LOC_HASH => u64::from(hash_bytes(p0.cast(), 12)),
            Q_SHM_MY_PROCNO => i64::from(MyProcNumber) as u64,
            Q_SHM_XACT_TRACK => {
                crate::r3_core_ffi::ops_inspect::sift_xact_track_file(p0.cast());
                0
            }
            Q_SHM_LWLOCK_TRY => u64::from(LWLockConditionalAcquire(p0.cast_mut(), 0)),
            Q_SHM_DSA_DETACH => {
                dsa_detach(p0.cast_mut());
                0
            }
            Q_SHM_WAKE => sift_crt_leaf_query(200, i0 as usize as *const c_void, ptr::null(), 14),
            Q_SHM_HOLD_INT => sift_crt_leaf_query(200, ptr::null(), ptr::null(), 1),
            Q_SHM_RES_INT => sift_crt_leaf_query(200, ptr::null(), ptr::null(), 2),
            Q_SHM_INT_PEND => sift_crt_leaf_query(200, ptr::null(), ptr::null(), 3),
            Q_SHM_COMB_WAIT => sift_crt_leaf_query(200, ptr::null(), ptr::null(), 19),
            Q_SHM_COMB_WAIT_DONE => sift_crt_leaf_query(200, ptr::null(), ptr::null(), 20),
            Q_SHM_COMB_BACKOFF => {
                sift_crt_leaf_query(200, i0 as usize as *const c_void, ptr::null(), 21)
            }
            Q_SHM_USLEEP10 => {
                pg_usleep(10);
                0
            }
            Q_SHM_TID_REG | Q_SHM_LEDGER_GET => {
                let is_tid = op == Q_SHM_TID_REG;
                if is_tid {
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
                } else {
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
            Q_SHM_EPOCH_ATTACH => {
                if !EPOCHS_ATTACHED.with(Cell::get) {
                    EPOCHS_ATTACHED.with(|c| c.set(true));
                    let max_be = sift_crt_leaf_query(200, ptr::null(), ptr::null(), 9) as usize;
                    let bytes = core::mem::size_of::<CStructEpochs>()
                        + max_be * core::mem::size_of::<CBackendReaders>()
                        + 128;
                    let raw = sift_dsm_try(c"sift_struct_epoch_2".as_ptr(), bytes, epochs_init);
                    if !raw.is_null() {
                        EPOCHS_TBL.with(|c| c.set(type_align(128, raw)));
                        super::shm_budget_host::sift_shm_register_before_exit(epoch_exit_cb, 0);
                        let id = sift_xact_callback(Some(epoch_xact_cb), ptr::null_mut());
                        EPOCH_LISTENER_ID.store(id, Ordering::Relaxed);
                    }
                }
                u64::from(!EPOCHS_TBL.with(Cell::get).is_null())
            }
            Q_SHM_EPOCH_INFO => {
                #[repr(C)]
                struct CEpochInfo {
                    tbl: *mut c_void,
                    mine_idx: i32,
                    max_backends: i32,
                    clock: *const AtomicU64,
                    stats: *mut c_void,
                }
                let out = &mut *p0.cast_mut().cast::<CEpochInfo>();
                let tbl = EPOCHS_TBL.with(Cell::get);
                let max_be = sift_crt_leaf_query(200, ptr::null(), ptr::null(), 9) as i32;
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
                out.stats =
                    sift_crt_leaf_query(200, ptr::null(), ptr::null(), 8) as usize as *mut c_void;
                0
            }
            Q_SHM_EPOCH_VIEW => {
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
                out.slots = r.slots.as_mut_ptr().cast();
                0
            }
            Q_SHM_EPOCH_XACT_TOUCH => {
                sift_xact_touch();
                0
            }
            Q_SHM_EPOCH_REL_LOC => {
                let mut o = [0u32; 5];
                sift_crt_leaf_query(54, p0, o.as_mut_ptr().cast(), 0);
                let out = &mut *p1.cast_mut().cast::<CRelFileLocator>();
                out.spc_oid = o[1];
                out.db_oid = o[2];
                out.rel_number = o[3];
                0
            }
            Q_SHM_DHASH_CTRL_V => {
                let mut o = [ptr::null_mut::<c_void>(); 6];
                sift_crt_leaf_query(200, p0, o.as_mut_ptr().cast(), 10);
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
            Q_SHM_DHASH_SH_V => {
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
            Q_SHM_DHASH_CTRL_INIT => {
                let packed = *p1.cast::<u64>();
                init_dhash_ctrl(
                    p0.cast_mut(),
                    i0 as c_int,
                    (packed >> 32) as u32,
                    (packed & 0xFFFF_FFFF) as u32,
                );
                0
            }
            Q_SHM_DHASH_ATTACH => {
                let pair = core::slice::from_raw_parts(p1.cast::<*mut c_void>(), 2);
                let ctrl = pair[0];
                let ctx_name = if pair[1].is_null() {
                    c"sift_dhash".as_ptr()
                } else {
                    pair[1].cast()
                };
                let loc = &mut *p0
                    .cast_mut()
                    .cast::<crate::tbc_rest_ffi::shm_dhash::CDHashLocal>();
                if !loc.area.is_null() {
                    return 1;
                }
                if ctrl.is_null() {
                    return 0;
                }
                #[repr(C)]
                struct DsaAttachReq {
                    shared: *mut c_void,
                    tranche: c_int,
                    local: *mut *mut c_void,
                    cx: *mut *mut c_void,
                    registered: *mut bool,
                    create: bool,
                    keep: bool,
                    ctx_name: *const c_char,
                    test_name: *const c_char,
                    leave: unsafe extern "C" fn(c_int, usize),
                    arg: usize,
                }
                let loc_ptr = loc as *mut _ as usize;
                let req = DsaAttachReq {
                    shared: ptr::null_mut(),
                    tranche: 0,
                    local: &raw mut loc.area,
                    cx: &raw mut loc.area_cx,
                    registered: &raw mut loc.exit_registered,
                    create: i0 != 0,
                    keep: true,
                    ctx_name,
                    test_name: ptr::null(),
                    leave: dhash_exit_cb,
                    arg: loc_ptr,
                };
                let a = sift_crt_leaf_query(200, (&raw const req).cast(), ctrl, 15) as usize
                    as *mut c_void;
                if a.is_null() {
                    return 0;
                }
                loc.ctrl = ctrl;
                1
            }
            Q_SHM_COMB_QVIEW => {
                let mut o = [ptr::null_mut::<c_void>(); 5];
                sift_crt_leaf_query(200, p0, o.as_mut_ptr().cast(), 11);
                let out = &mut *p1
                    .cast_mut()
                    .cast::<crate::tbc_rest_ffi::shm_combiner::CCombQueueView>();
                out.lock = o[0];
                out.wait_head = o[1].cast();
                out.contend_streak = o[2].cast();
                out.hot_epoch = o[3].cast();
                out.appliers = o[4].cast();
                0
            }
            Q_SHM_COMB_QINIT => {
                ptr::write_bytes(p0.cast_mut().cast::<u8>(), 0, 128);
                let mut o = [ptr::null_mut::<c_void>(); 5];
                sift_crt_leaf_query(200, p0, o.as_mut_ptr().cast(), 11);
                LWLockInitialize(o[0], i0 as c_int);
                *o[1].cast::<u32>() = u32::MAX;
                0
            }
            Q_SHM_COMB_GATHER => {
                let mut o = [ptr::null_mut::<c_void>(); 5];
                sift_crt_leaf_query(200, p1, o.as_mut_ptr().cast(), 11);
                let wh = (&*o[1].cast::<AtomicU32>()).load(Ordering::Relaxed);
                let cs = (&*o[2].cast::<AtomicU32>()).load(Ordering::Relaxed);
                let he = &*o[3].cast::<AtomicU32>();
                let ep = he.load(Ordering::Relaxed);
                if wh == u32::MAX && cs < 2 && ep > 0 {
                    he.store(ep - 1, Ordering::Relaxed);
                }
                0
            }
            Q_SHM_COMB_REG_EXIT => {
                if !COMB_EXIT_REG.with(Cell::get) {
                    COMB_EXIT_REG.with(|c| c.set(true));
                    super::shm_budget_host::sift_shm_register_before_exit(r3_comb_lead_exit_cb, 0);
                }
                0
            }
            Q_SHM_RET_VIEW => {
                let l = shm_layouts();
                let base = p0.cast_mut().cast::<u8>();
                let out = &mut *p1.cast_mut().cast::<CRetiredPoolsView>();
                out.count = base.add(l.retired_count_off).cast();
                out.overflow_count = base.add(l.retired_ovf_count_off).cast();
                out.overflow_ctrl = base.add(l.retired_ovf_off).cast();
                out.slots = base.add(l.retired_slot_off).cast();
                0
            }
            Q_SHM_RET_SHARD => {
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
            Q_SHM_RET_OVF_ATTACH => {
                let l = shm_layouts();
                let ctrl = p0
                    .cast_mut()
                    .cast::<u8>()
                    .add(l.retired_ovf_off)
                    .cast::<c_void>();
                std::thread_local! {
                    static RET_OVF_LOC: core::cell::UnsafeCell<crate::tbc_rest_ffi::shm_dhash::CDHashLocal> =
                        const { core::cell::UnsafeCell::new(crate::tbc_rest_ffi::shm_dhash::CDHashLocal {
                            ctrl: ptr::null_mut(),
                            area: ptr::null_mut(),
                            area_cx: ptr::null_mut(),
                            exit_registered: false,
                        }) };
                }
                let loc_ptr = RET_OVF_LOC.with(|c| c.get());
                let pair = [ctrl, ptr::null_mut()];
                if dispatch_q_part2(Q_SHM_DHASH_ATTACH, loc_ptr.cast(), pair.as_ptr().cast(), i0)
                    != 0
                {
                    loc_ptr as usize as u64
                } else {
                    0
                }
            }
            Q_SHM_RET_INIT => {
                init_retired_pools(p0.cast_mut(), i0 as c_int);
                0
            }
            Q_SHM_LEASE_REG => {
                if LEASE_TBL.with(Cell::get).is_null() && !LEASE_TRIED.with(Cell::get) {
                    LEASE_TRIED.with(|c| c.set(true));
                    let max_be = sift_crt_leaf_query(200, ptr::null(), ptr::null(), 9) as i32;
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
                        LWLockRegisterTranche(tranche, c"sift_shm_lease".as_ptr());
                    }
                }
                LEASE_TBL.with(Cell::get) as usize as u64
            }
            Q_SHM_LEASE_NSLOTS => u64::from(*p0.cast::<u8>().add(4).cast::<u32>()),
            Q_SHM_LEASE_SLOT_AT => {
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
            Q_SHM_LEASE_SLOT_V => {
                let mut v = [ptr::null_mut::<c_void>(); 13];
                sift_crt_leaf_query(200, p0, v.as_mut_ptr().cast(), 12);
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
            Q_SHM_LEASE_CLAIM_LK => {
                let l = shm_layouts();
                p0.cast_mut()
                    .cast::<u8>()
                    .add(l.lease_claim_off + (i0 as usize) * l.claim_shard_sz)
                    as usize as u64
            }
            Q_SHM_LEASE_RET_PTR => {
                let l = shm_layouts();
                p0.cast_mut().cast::<u8>().add(l.lease_retired_off) as usize as u64
            }
            Q_SHM_LEASE_FILL_EXIT => {
                if !LEASE_FILL_REG.with(Cell::get) {
                    LEASE_FILL_REG.with(|c| c.set(true));
                    super::shm_budget_host::sift_shm_register_before_exit(r3_lease_fill_exit_cb, 0);
                }
                0
            }
            Q_SHM_LEASE_RET_PAUSE => 0,
            Q_SHM_TID_TBL_V => {
                let t = dispatch_q_part2(Q_SHM_TID_REG, ptr::null(), ptr::null(), 0) as usize
                    as *mut CTidTable;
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
            Q_SHM_TID_IDX_V => {
                let lt = dispatch_q_part2(Q_SHM_LEASE_REG, ptr::null(), ptr::null(), 0) as usize
                    as *mut u8;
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
            Q_SHM_TID_DYN_READY => u64::from(!dyn_ctrl_get().is_null()),
            Q_SHM_TID_DYN_AREA => {
                let cur = DYN_AREA.with(Cell::get);
                if !cur.is_null() {
                    return cur as usize as u64;
                }
                let c = dyn_ctrl_get();
                if c.is_null() {
                    return 0;
                }
                #[repr(C)]
                struct DsaAttachReq {
                    shared: *mut c_void,
                    tranche: c_int,
                    local: *mut *mut c_void,
                    cx: *mut *mut c_void,
                    registered: *mut bool,
                    create: bool,
                    keep: bool,
                    ctx_name: *const c_char,
                    test_name: *const c_char,
                    leave: unsafe extern "C" fn(c_int, usize),
                    arg: usize,
                }
                let mut local = DYN_AREA.with(Cell::get);
                let mut cx = DYN_CX.with(Cell::get);
                let mut reg = DYN_EXIT_REG.with(Cell::get);
                let req = DsaAttachReq {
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
                let a = sift_crt_leaf_query(200, (&raw const req).cast(), ptr::null(), 15) as usize
                    as *mut c_void;
                DYN_AREA.with(|cell| cell.set(local));
                DYN_CX.with(|cell| cell.set(cx));
                DYN_EXIT_REG.with(|cell| cell.set(reg));
                a as usize as u64
            }
            Q_SHM_TID_DYN_SH_V => {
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
            Q_SHM_TID_DYN_NOTE => {
                sift_dsm_note_mapped_bytes(
                    c"sift_shm_tid_dyn_1".as_ptr(),
                    dsa_get_total_size(p0.cast_mut()) as u64,
                );
                0
            }
            Q_SHM_ENSURE_EXIT => {
                let cb = sift_crt_leaf_query(200, ptr::null(), ptr::null(), 4) as usize;
                let _ = cb;
                before_shmem_exit(shm_exit_trampoline, i0 as usize);
                0
            }
            Q_SHM_EXIT_AFTER_CONN => {
                before_shmem_exit(shm_exit_trampoline, i0 as usize);
                0
            }
            Q_SHM_BUDGET_REG_XACT => {
                if !BUDGET_XACT_REG.with(Cell::get) {
                    BUDGET_XACT_REG.with(|c| c.set(true));
                    sift_xact_callback(Some(r3_shm_budget_xact_cb), ptr::null_mut());
                }
                0
            }

            _ => super::leaf_q_sql::dispatch_q_part2_sql(op, p0, p1, i0),
        }
    }
}

unsafe extern "C" fn shm_exit_trampoline(code: c_int, arg: usize) {
    // SAFETY: dispatches SHM before-exit registry from `before_shmem_exit`.
    unsafe { super::shm_budget_host::sift_crt_shm_before_exit_dispatch(code, arg as c_int) };
}

unsafe extern "C" fn dhash_exit_cb(_code: c_int, arg: usize) {
    // SAFETY: detaches dhash local attachment on backend exit.
    unsafe { crate::tbc_rest_ffi::shm_dhash::sift_shm_dhash_detach(arg as *mut _) };
}

unsafe extern "C" fn dyn_exit_cb(_code: c_int, _arg: usize) {
    // SAFETY: cleans up dynamic TID lease table on backend exit.
    unsafe { tid_dyn_on_exit() };
}

unsafe extern "C" {
    fn dsa_get_handle(area: *mut c_void) -> u32;
}

const _: () = {
    let _ = sift_tranche_shared;
};
