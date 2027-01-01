use crate::common::{sift_f2_pg_tranche, sift_tbl_f2_pg_log};
use sift_pg_base::pg::externs::{
    sift_r3_host_read_next_fxid, sift_shm_host_backoff_no_cfi, sift_shm_host_dsa_alloc_nooom,
};
use sift_pg_base::zero::FromZeros;
mod rows;
mod shared;
mod tier1;
use crate::cd::epq::sift_epq_ack_scope_id;
use crate::common::{
    CSiftHoldOutside, CSiftMxMembers, CSiftXidAsk, SIFT_ASK_MAX, SIFT_PD_TID_MASK, SIFT_ROWLOCK_BUCKETS,
    SIFT_ROWLOCK_PARTITIONS, SIFT_SPEC_ACTIVE, TM_BEING_MODIFIED, TM_OK, TUPLE_LOCK_FLAG_LOCK_UPDATE_IN_PROGRESS,
};
use crate::f2::slot_fetch::sift_rs_tbl_f2_tuple_fetch_row_version;
use crate::host::{
    dsm_find, dsm_try, sift_cache_charge, sift_dsm_why, sift_r3_stage_flush, sift_subxact_callback, sift_xact_callback,
};
use crate::host::{sift_r3_host_horizon_removable, sift_shm_host_mcxt_delete};
pub use crate::leaf::lock::rows::*;
pub use crate::leaf::lock::shared::*;
pub use crate::leaf::lock::tier1::*;
use crate::leaf::slot_fetch::sift_f2_slot_note_epq_ack;
use crate::leaf::{
    CSiftF2PgIo, lock_2pc_acquire, lock_2pc_present_host, lock_2pc_probe_host, lock_mx_grow, lock_mx_read,
    sift_f2_pg_point, sift_f2_pg_snap_info, sift_f2_pg_snap_set_dirty, sift_f2_pg_top_xact_cx, sift_f2_pg_xid_flags,
    slot_inspect, slot_set_tid, slot_store_virtual_tuple, slot_virtual_clear, snapshot_any,
};
use crate::lock::api::sift_tbl_rowlock_probe_staged;
use crate::lock::esc::sift_esc_prepared_locks_possible;
use crate::lock::held::{ExclusiveEntry, SharedEntry};
use crate::lock::mxid::{sift_rs_lock_2pc_mode, sift_rs_mx_status_of};
use crate::lock::row::CItemPointer;
use crate::lock::tier1_xact::{sift_tbl_rowlock_subxact_cb, sift_tbl_rowlock_xact_callback};
use crate::row::orch::{
    row_delta_ack_inner, row_locked_result_inner, row_part_count_inner, row_state_at_inner, sift_row_state_result,
};
use crate::types::{CEscModes, CSiftPartitionEntry};
use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_ESC_PART_ALL;
use sift_pg_base::c::{sift_host_alloc, sift_host_free};
use sift_shm::RelFileLocator;
use sift_table_f2::lock::tier1::{RowLockEntry, RowLockKey};
use sift_table_f2::lock::{SIFT_ESC_STRIPES, SIFT_FAST_SHARDS};
#[repr(C)]
#[derive(Debug, Default)]
pub struct CTmFailureData {
    pub(crate) ctid: CItemPointer,
    _pad0: u16,
    pub(crate) xmax: u32,
    pub(crate) cmax: u32,
    pub(crate) traversed: bool,
    _pad1: [u8; 3],
}
/// What the lock of a stripe protects, beside its entries.
#[repr(C)]
#[derive(Debug)]
pub struct StripeState {
    table_n: u16,
    overflow: u64,
    tags: [u8; SIFT_ROWLOCK_BUCKETS],
}
#[repr(C, align(128))]
#[derive(Debug)]
struct StripeHdr {
    state: ShmLock<StripeState>,
    total_n: AtomicU32,
}
/// The shared table of the row locks. The entries of a stripe belong to who holds its lock.
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CSiftRowLockTable {
    entries: [UnsafeCell<[RowLockEntry; SIFT_ROWLOCK_BUCKETS]>; SIFT_ROWLOCK_PARTITIONS],
    hdr: [StripeHdr; SIFT_ROWLOCK_PARTITIONS],
    area_lock: CacheLine<ShmLock<()>>,
    area_handle: CacheLine<AtomicU32>,
    grow_lock: [ShmLock<()>; SIFT_ROWLOCK_PARTITIONS],
    kept: [AtomicU64; SIFT_ROWLOCK_PARTITIONS],
    chunks_out: AtomicU32,
}
/// A stripe of the directory: the lock protects how many entries it has, and the entries.
#[repr(C, align(128))]
#[derive(Debug)]
struct DirectoryHdr {
    n: ShmLock<u32>,
    /// The transactions that take or hold a lock on the whole of a table or partition of this stripe.
    coarse_active: AtomicU32,
}
/// The row locks in shared memory. The intents and the directory, whose sizes are known at the start of the server,
/// follow it.
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CSiftRowLockShmLayout {
    rows: CSiftRowLockTable,
    directory: [DirectoryHdr; SIFT_ESC_STRIPES],
    fast: [FastCounts; SIFT_FAST_SHARDS],
    prepared_epoch: AtomicU32,
    buckets: u32,
    dir_overflows: AtomicU64,
}
const _: () = {
    assert!(size_of::<CTmFailureData>() == 20);
    assert!(offset_of!(CTmFailureData, xmax) == 8);
    assert!(offset_of!(CTmFailureData, cmax) == 12);
    assert!(offset_of!(CTmFailureData, traversed) == 16);
    assert!(size_of::<StripeHdr>() == 128);
    assert!(size_of::<DirectoryHdr>() == 128);
};
unsafe extern "C" {
    fn sift_esc_init();
    fn sift_mx_lowered_try(
        s: *const CSiftMxMembers,
        xid: u32,
        keep_mode: c_int,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
use sift_pg_base::pg::externs::sift_shm_first;
use sift_pg_base::pg::shmem::{CacheLine, ShmGuard, ShmLock, ShmReadGuard};
use sift_table_f2::lock::fast_intent::FastCounts;
sift_pg_base::pg_backend_local! {
    static ESC_TXN_CX: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
}
pub unsafe fn sift_tbl_f2_locks_init() {
    unsafe {
        sift_esc_init();
        sift_xact_callback(Some(sift_tbl_rowlock_xact_callback), ptr::null_mut());
        sift_subxact_callback(Some(sift_tbl_rowlock_subxact_cb), ptr::null_mut());
    }
}
pub unsafe fn sift_rowlock_txn_cx() -> *mut sift_abi::HostMemCtx {
    let mut cx = ESC_TXN_CX.get();
    if cx.is_null() {
        let top = unsafe { &*sift_f2_pg_top_xact_cx().cast() };
        if let Ok(new_cx) = crate::leaf::alloc_mcxt(top, c"sift f2 row locks of the transaction") {
            cx = new_cx.cast();
        }
        if !cx.is_null() {
            unsafe { sift_cache_charge(cx.cast()) };
            ESC_TXN_CX.set(cx);
        }
    }
    cx.cast()
}
#[inline]
const fn citem_to_tid(c: CItemPointer) -> u64 {
    let blk = ((c.blkid_hi as u32) << 16) | (c.blkid_lo as u32);
    ((blk as u64) << 16) | (c.posid as u64)
}
#[inline]
pub const fn xid_fxid_at(next: u64, xid: u32) -> u64 {
    if xid < 3 {
        return 2;
    }
    let nx = next as u32;
    let mut epoch = next >> 32;
    if sift_abi::xid::xid_precedes_or_equals(xid, nx) {
        if xid > nx {
            epoch = epoch.wrapping_sub(1);
        }
    } else if xid < nx {
        epoch = epoch.wrapping_add(1);
    }
    (epoch << 32) | (xid as u64)
}
#[inline]
fn lock_modes_conflict(a: c_int, b: c_int) -> bool {
    if a == 0 || b == 0 {
        return false;
    }
    const CONFLICTS: [u16; 9] = [
        0,
        1 << 8,
        (1 << 7) | (1 << 8),
        (1 << 5) | (1 << 6) | (1 << 7) | (1 << 8),
        (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 8),
        (1 << 3) | (1 << 4) | (1 << 6) | (1 << 7) | (1 << 8),
        (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 8),
        (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 8),
        (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 8),
    ];
    (a as usize) < CONFLICTS.len() && (b as usize) < CONFLICTS.len() && (CONFLICTS[a as usize] & (1u16 << b)) != 0
}
/* ---- Stage / dirty-snap / 2PC / MultiXact / Ask / Hold ---- */
pub unsafe fn lock_dirty_snap_apply(
    snap: &sift_abi::HostSnap,
    tok: u32,
    updater: u32,
    entry: *const CSiftPartitionEntry,
    part_id_out: &mut u64,
    apply: bool,
) {
    let (mut xmin, mut xmax, mut cur_tok) = (0u32, 0u32, 0u32);
    unsafe {
        sift_f2_pg_snap_info(
            snap.as_ptr().cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut xmin,
            &mut xmax,
            &mut cur_tok,
        );
    }
    if !apply {
        unsafe {
            sift_f2_pg_snap_set_dirty(snap.as_ptr().cast(), xmin, xmax, tok);
            *part_id_out =
                if !entry.is_null() { (*entry.cast::<CSiftPartitionEntry>()).part_id } else { SIFT_ESC_PART_ALL };
        }
    } else {
        let fl = unsafe { sift_f2_pg_xid_flags(updater) };
        if (fl & 1) == 0 && (fl & 2) != 0 && xmax == 0 {
            unsafe { sift_f2_pg_snap_set_dirty(snap.as_ptr().cast(), xmin, updater, cur_tok) };
        }
    }
}
pub fn lock_2pc_acquire_try(dbid: u32, relid: u32, tid: u64, lockmode: c_int, first: bool) -> Result<(), SiftError> {
    lock_2pc_acquire(dbid, relid, tid, lockmode, first)
}
pub fn lock_2pc_present(dbid: u32, relid: u32) -> bool {
    lock_2pc_present_host(dbid, relid)
}
pub fn lock_2pc_probe(
    dbid: u32,
    relid: u32,
    tid: u64,
    mode: c_int,
    tmfd: &mut CTmFailureData,
) -> Result<c_int, SiftError> {
    let lm = sift_rs_lock_2pc_mode(mode);
    Ok(if lock_2pc_probe_host(dbid, relid, tid, lm, ptr::from_mut(tmfd).cast())? { TM_BEING_MODIFIED } else { TM_OK })
}
pub unsafe fn wait_staged(rel: &HostRel, tid: u64, snap: &sift_abi::HostSnap) -> bool {
    let mut xmin = 0u32;
    let mut token = 0u32;
    unsafe { sift_f2_pg_point(c"sift-staged-unwritten".as_ptr()) };
    if unsafe { sift_tbl_rowlock_probe_staged(rel.as_ptr(), tid, &mut xmin, &mut token) } != SIFT_SPEC_ACTIVE {
        return false;
    }
    unsafe { sift_f2_pg_snap_set_dirty(snap.as_ptr().cast(), xmin, 0, token) };
    true
}
pub unsafe fn staged_stub(slot: &sift_abi::HostSlot, tid: u64) {
    let info = slot_inspect(slot);
    let _ = slot_virtual_clear(slot);
    let natts = info.natts as usize;
    if natts > 0 && !info.isnull.is_null() {
        unsafe { sift_pg_base::guard::opt_slice_mut(info.isnull.cast::<u8>(), natts).fill(1) };
    }
    slot_set_tid(slot, tid, info.table_oid);
    let _ = slot_store_virtual_tuple(slot);
}
pub unsafe fn mx_free(m: &mut CSiftMxMembers) {
    if !m.members.is_null() {
        unsafe { sift_host_free(m.members) };
    }
    if !m.running.is_null() {
        unsafe { sift_host_free(m.running) };
    }
    *m = FromZeros::new_zeroed();
}
pub unsafe fn mx_read_try(m_p: *mut CSiftMxMembers, mx: u32) -> Result<(), SiftError> {
    unsafe { mx_free(&mut *m_p) };
    let m = unsafe { &mut *m_p };
    m.mx = mx;
    m.n = lock_mx_read(mx, ptr::from_mut(&mut m.members).cast())?;
    if m.n > 0 {
        let mut eb = SiftErrBuf::default();
        let raw = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), m.n as usize, 1, false, &mut eb) };
        if raw.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        m.running = raw.cast();
        for i in 0..m.n as usize {
            let xid = unsafe { m.members.cast::<u32>().add(i * 2).read_unaligned() };
            unsafe { *m.running.add(i) = (sift_f2_pg_xid_flags(xid) & 2) != 0 };
        }
    }
    Ok(())
}
pub unsafe fn ask_answer_try(a: *mut CSiftXidAsk) -> Result<(), SiftError> {
    crate::leaf::check_interrupts()?;
    let ask = unsafe { &mut *a };
    if ask.n + ask.nq > SIFT_ASK_MAX as i32 {
        ask.n = 0;
    }
    for i in 0..ask.nq.max(0) as usize {
        let x = ask.q[i];
        let fl = unsafe { sift_f2_pg_xid_flags(x) };
        let st = if (fl & 2) != 0 {
            1u8
        } else if (fl & 4) != 0 {
            2u8
        } else {
            3u8
        };
        let idx = ask.n as usize;
        ask.xid[idx] = x;
        ask.state[idx] = st;
        ask.n += 1;
    }
    if ask.gone_q != 0 {
        let mut rem = false;
        unsafe { sift_r3_host_horizon_removable(ask.rel, ask.gone_q, &mut rem) }?;
        ask.gone = rem;
        ask.gone_fxid = ask.gone_q;
    }
    ask.nq = 0;
    ask.gone_q = 0;
    ask.rounds += 1;
    Ok(())
}
pub fn hold_do_try(
    o: &mut CSiftHoldOutside,
    mode: c_int,
    grow: &'static ShmLock<()>,
    growing: &mut Option<ShmGuard<'static, ()>>,
) -> Result<(), SiftError> {
    crate::leaf::check_interrupts()?;
    if o.answer {
        unsafe { ask_answer_try(&mut o.ask) }?;
    }
    if o.read != 0 {
        unsafe { mx_read_try(&mut o.seen, o.read) }?;
    }
    if o.grow && growing.is_none() {
        *growing = Some(grow.lock());
    } else if o.grow {
        let st = sift_rs_mx_status_of(mode);
        let fst = sift_rs_mx_status_of(o.first_mode);
        o.grown = lock_mx_grow(o.base, o.first, fst, st)?;
        o.grown_from = o.base;
        o.grown_first = o.first;
    }
    o.read = 0;
    o.grow = false;
    o.answer = false;
    Ok(())
}
