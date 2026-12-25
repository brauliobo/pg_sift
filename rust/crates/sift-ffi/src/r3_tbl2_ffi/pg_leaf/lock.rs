//! Direct Rust replacement for `src/host_pg/table_f2_pg.c` (F2 row locks,
//! spill runs, MultiXact/2PC helpers, overflow stripes, fast-intent & escalation).

#[path = "lock_tier1.rs"]
mod tier1;
pub(crate) use tier1::*;

use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shm::RelFileLocator;
use sift_table_f2::lock::tier1::{RowLockEntry, RowLockKey};

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_hash_bytes};
use crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry;
use crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::ffi_guard;
use crate::flip4_table_f2::cd_epq::sift_epq_ack_scope_id;
use crate::flip4_table_f2::lock_api::sift_tbl_rowlock_probe_staged;
use crate::flip4_table_f2::lock_mxid::{sift_rs_lock_2pc_mode, sift_rs_mx_status_of};
use crate::flip4_table_f2::lock_spill::CSpillHostOps;
use crate::flip4_table_f2::{CSiftHoldOutside, CSiftMxMembers, CSiftTouched, CSiftXidAsk};
use crate::guard::host_try;
use crate::r3_core_ffi::cachebudget_ops::sift_cache_charge;
use crate::r3_core_ffi::dispatch::{sift_subxact_callback, sift_xact_callback};
use crate::r3_csys_ffi::shm_dsmreg::{sift_dsm_why, sift_rs_dsm_find_build, sift_rs_dsm_try};
use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::sift_r3_stage_flush;
use crate::r3_f2_gp_ffi::l0_ffi::stage_exports::tail::sift_r3_stage_rows_among;
use crate::r3_tbl2_ffi::SIFT_PD_TID_MASK;
use crate::r3_tbl2_ffi::lock_esc::{sift_esc_prepared_locks_possible, sift_esc_stripe_of};
use crate::r3_tbl2_ffi::lock_ovf_hash::CStripeView;
use crate::r3_tbl2_ffi::lock_row::CItemPointer;
use crate::r3_tbl2_ffi::lock_tier1::{
    sift_tbl_rowlock_find_locked, sift_tbl_rowlock_map, sift_tbl_rowlock_unlock,
};
use crate::r3_tbl2_ffi::lock_tier1_xact::{
    sift_tbl_rowlock_subxact_cb, sift_tbl_rowlock_xact_callback,
};
use crate::r3_tbl2_ffi::pg_leaf::slot_fetch::sift_f2_slot_note_epq_ack;
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, d_op, d2_op, lock_op, sift_f2_pg_gc_op_try, sift_f2_pg_point, sift_f2_pg_rel_info,
    sift_f2_pg_ser_op_try, sift_f2_pg_snap_info, sift_f2_pg_snap_set_dirty, sift_f2_pg_top_xact_cx,
    sift_f2_pg_vm_op_try, sift_f2_pg_xid_flags,
};
use crate::r3_tbl2_ffi::tbl_row_orch::{
    row_delta_ack_inner, row_locked_result_inner, row_part_count_inner, row_state_at_inner,
    sift_row_state_result,
};
use crate::r3_tbl2_ffi::tbl_slot_fetch::sift_rs_tbl_f2_tuple_fetch_row_version;
use crate::tbc_rest_ffi::tbl_fast_intent::{
    CEscModes, CFastBitmap, CFastLayoutView, CFastProc, CPartEscEntry, sift_esc_buckets,
    sift_esc_entries, sift_fast_intent_bytes, sift_fast_intent_init,
};

const SIFT_ESC_PART_ALL: u64 = 0;
const SIFT_SPEC_ACTIVE: c_int = 1;
const SIFT_ASK_MAX: c_int = 32;
const TM_OK: c_int = 0;
const TM_BEING_MODIFIED: c_int = 5;
const LW_EXCLUSIVE: c_int = 0;
const LW_SHARED: c_int = 1;
const TUPLE_LOCK_FLAG_LOCK_UPDATE_IN_PROGRESS: u8 = 1 << 0;
const SIFT_ROWLOCK_PARTITIONS: usize = 256;
const SIFT_ROWLOCK_BUCKETS: usize = 64;
const SIFT_ROWLOCK_CHUNK_BYTES: usize = 8192;
const SIFT_ESC_STRIPES: usize = 16;
const SIFT_FAST_SHARDS: usize = 16;

use crate::r3_core_ffi::CLockRelId;
use crate::r3_core_ffi::core_vis_dsm_ops::dsm_host_code_id as sift_dsm_host_code_id;
use crate::r3_core_ffi::crt::runtime::{
    sift_r3_host_horizon_removable, sift_r3_host_rel_lock_id,
};
use crate::r3_core_ffi::crt::shm_host::{sift_shm_host_lwlock_try, sift_shm_host_mcxt_delete};

#[repr(C)]
struct CTmFailureData {
    ctid: CItemPointer,
    _pad0: u16,
    xmax: u32,
    cmax: u32,
    traversed: bool,
    _pad1: [u8; 3],
}

#[repr(C, align(128))]
struct CSiftRowLockStripeHdr {
    lock: [u8; 16],
    total_n: AtomicU32,
    table_n: u16,
    _pad0: u16,
    overflow: u64,
    tags: [u8; SIFT_ROWLOCK_BUCKETS],
    _pad1: [u8; 32],
}

#[repr(C, align(128))]
struct CSiftRowLockTable {
    stripes: [[RowLockEntry; SIFT_ROWLOCK_BUCKETS]; SIFT_ROWLOCK_PARTITIONS],
    hdr: [CSiftRowLockStripeHdr; SIFT_ROWLOCK_PARTITIONS],
    area_lock: [u8; 16],
    _pad_al: [u8; 112],
    area_handle: AtomicU32,
    grow_lock: [[u8; 16]; SIFT_ROWLOCK_PARTITIONS],
    _pad_gl: [u8; 4],
    kept: [AtomicU64; SIFT_ROWLOCK_PARTITIONS],
    chunks_out: AtomicU32,
    _pad_end: [u8; 116],
}

#[repr(C, align(128))]
struct CSiftEscStripeHdr {
    lock: [u8; 16],
    coarse_active: AtomicU32,
    n: u32,
    _pad: [u8; 104],
}

#[repr(C, align(128))]
struct CSiftFastCounts {
    active: [AtomicU32; SIFT_ESC_STRIPES],
    _pad: [u8; 64],
}

#[repr(C, align(128))]
struct CSiftRowLockShmLayout {
    rows: CSiftRowLockTable,
    esc: [CSiftEscStripeHdr; SIFT_ESC_STRIPES],
    fast: [CSiftFastCounts; SIFT_FAST_SHARDS],
    prepared_epoch: AtomicU32,
    esc_buckets: u32,
    dir_overflows: AtomicU64,
    _pad: [u8; 112],
}

const _: () = {
    assert!(size_of::<CTmFailureData>() == 20);
    assert!(offset_of!(CTmFailureData, xmax) == 8);
    assert!(offset_of!(CTmFailureData, cmax) == 12);
    assert!(offset_of!(CTmFailureData, traversed) == 16);
    assert!(size_of::<CSiftRowLockStripeHdr>() == 128);
    assert!(offset_of!(CSiftRowLockStripeHdr, total_n) == 16);
    assert!(offset_of!(CSiftRowLockStripeHdr, table_n) == 20);
    assert!(offset_of!(CSiftRowLockStripeHdr, overflow) == 24);
    assert!(offset_of!(CSiftRowLockStripeHdr, tags) == 32);
    assert!(size_of::<CSiftRowLockTable>() == 2_136_320);
    assert!(offset_of!(CSiftRowLockTable, hdr) == 2_097_152);
    assert!(offset_of!(CSiftRowLockTable, area_lock) == 2_129_920);
    assert!(offset_of!(CSiftRowLockTable, area_handle) == 2_130_048);
    assert!(offset_of!(CSiftRowLockTable, grow_lock) == 2_130_052);
    assert!(offset_of!(CSiftRowLockTable, kept) == 2_134_152);
    assert!(offset_of!(CSiftRowLockTable, chunks_out) == 2_136_200);
    assert!(size_of::<CSiftEscStripeHdr>() == 128);
    assert!(size_of::<CSiftFastCounts>() == 128);
    assert!(size_of::<CSiftRowLockShmLayout>() == 2_140_544);
    assert!(offset_of!(CSiftRowLockShmLayout, esc) == 2_136_320);
    assert!(offset_of!(CSiftRowLockShmLayout, fast) == 2_138_368);
    assert!(offset_of!(CSiftRowLockShmLayout, prepared_epoch) == 2_140_416);
    assert!(offset_of!(CSiftRowLockShmLayout, esc_buckets) == 2_140_420);
    assert!(offset_of!(CSiftRowLockShmLayout, dir_overflows) == 2_140_424);
};

unsafe extern "C" {
    fn sift_esc_init();
    fn sift_mx_lowered(s: *const CSiftMxMembers, xid: u32, keep_mode: c_int) -> u32;
    fn sift_shm_first(name: *const c_char, reason: *const c_char) -> bool;
    fn sift_shm_host_backoff_no_cfi(spins: *mut u32);
    fn sift_shm_host_lwlock_acq(lock: *mut c_void, exclusive: bool);
    fn sift_shm_host_lwlock_rel(lock: *mut c_void);
    fn sift_shm_host_dsa_alloc_nooom(area: *mut c_void, bytes: usize) -> u64;
    fn sift_f2_pg_tranche(tr: c_int, name: *const c_char) -> c_int;
    fn sift_f2_pg_lw_init(lock: *mut c_void, tr: c_int);
    fn sift_tbl_f2_pg_log(elevel: c_int, msg: *const c_char);
    fn sift_r3_host_read_next_fxid() -> u64;
}

thread_local! {
    static ESC_TXN_CX: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_locks_init() {
    unsafe {
        sift_esc_init();
        sift_xact_callback(Some(sift_tbl_rowlock_xact_callback), ptr::null_mut());
        sift_subxact_callback(Some(sift_tbl_rowlock_subxact_cb), ptr::null_mut());
    }
}

pub(crate) unsafe fn sift_rowlock_txn_cx() -> *mut c_void {
    let mut cx = ESC_TXN_CX.get();
    if cx.is_null() {
        let top = unsafe { sift_f2_pg_top_xact_cx() };
        if let Ok(new_cx) =
            crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt(top, c"sift f2 row locks of the transaction")
        {
            cx = new_cx;
        }
        if !cx.is_null() {
            unsafe { sift_cache_charge(cx) };
            ESC_TXN_CX.set(cx);
        }
    }
    cx
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowlock_table_init(t_raw: *mut c_void, tranche: c_int) {
    unsafe { ptr::write_bytes(t_raw.cast::<u8>(), 0, size_of::<CSiftRowLockTable>()) };
    let t = unsafe { &mut *t_raw.cast::<CSiftRowLockTable>() };
    for i in 0..SIFT_ROWLOCK_PARTITIONS {
        unsafe {
            sift_f2_pg_lw_init(t.hdr[i].lock.as_mut_ptr().cast(), tranche);
            sift_f2_pg_lw_init(t.grow_lock[i].as_mut_ptr().cast(), tranche);
        }
    }
    unsafe { sift_f2_pg_lw_init(t.area_lock.as_mut_ptr().cast(), tranche) };
}

fn esc_table_bytes() -> usize {
    size_of::<CSiftRowLockShmLayout>()
        + sift_fast_intent_bytes()
        + SIFT_ESC_STRIPES
            * (unsafe { sift_esc_buckets(ptr::null()) } as usize)
            * size_of::<CPartEscEntry>()
        + 128
}

unsafe extern "C" fn esc_shm_init_cb(raw: *mut c_void, _arg: *mut c_void) {
    let aligned = ((raw as usize) + 127) & !127;
    let s_raw = aligned as *mut c_void;
    let rtr = unsafe { sift_f2_pg_tranche(-1, c"sift_rowlock".as_ptr()) };
    let etr = unsafe { sift_f2_pg_tranche(-1, c"sift_lock_esc".as_ptr()) };
    unsafe { ptr::write_bytes(s_raw.cast::<u8>(), 0, esc_table_bytes() - 128) };
    let s = unsafe { &mut *s_raw.cast::<CSiftRowLockShmLayout>() };
    s.esc_buckets = unsafe { sift_esc_buckets(ptr::null()) };
    unsafe { sift_rowlock_table_init(ptr::from_mut(&mut s.rows).cast(), rtr) };
    for i in 0..SIFT_ESC_STRIPES {
        unsafe { sift_f2_pg_lw_init(s.esc[i].lock.as_mut_ptr().cast(), etr) };
    }
    unsafe { sift_fast_intent_init(s_raw) };
}

#[inline]
const fn tid_to_citem(tid: u64) -> CItemPointer {
    let blk = (tid >> 16) as u32;
    CItemPointer {
        blkid_hi: (blk >> 16) as u16,
        blkid_lo: blk as u16,
        posid: tid as u16,
    }
}

#[inline]
const fn citem_to_tid(c: CItemPointer) -> u64 {
    let blk = ((c.blkid_hi as u32) << 16) | (c.blkid_lo as u32);
    ((blk as u64) << 16) | (c.posid as u64)
}

#[inline]
pub(crate) const fn xid_fxid_at(next: u64, xid: u32) -> u64 {
    if xid < 3 {
        return 2;
    }
    let nx = next as u32;
    let mut epoch = next >> 32;
    if (xid.wrapping_sub(nx) as i32) <= 0 {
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
    (a as usize) < CONFLICTS.len()
        && (b as usize) < CONFLICTS.len()
        && (CONFLICTS[a as usize] & (1u16 << b)) != 0
}

/* ---- Spill host ops ---- */

unsafe extern "C" fn spill_create_and_write(
    data: *const CSiftTouched,
    n: u32,
    file_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut io = CSiftF2PgIo {
            cp0: data.cast(),
            u0: (n as u64) * (size_of::<CSiftTouched>() as u64),
            ..Default::default()
        };
        lock_op(1, &mut io)?;
        unsafe { *file_out = io.p1 };
        Ok(())
    })
}

unsafe extern "C" fn spill_append(
    file_slot: *mut *mut c_void,
    data: *const CSiftTouched,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut io = CSiftF2PgIo {
            p1: file_slot.cast(),
            cp0: data.cast(),
            u0: (n as u64) * (size_of::<CSiftTouched>() as u64),
            ..Default::default()
        };
        lock_op(2, &mut io)
    })
}

unsafe extern "C" fn spill_seek_start(
    file: *mut c_void,
    aborting: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut io = CSiftF2PgIo {
            p1: file,
            b0: aborting,
            b1: true,
            ..Default::default()
        };
        let r = lock_op(3, &mut io);
        unsafe { *ok_out = io.b1 };
        r
    })
}

unsafe extern "C" fn spill_read_recs(
    file: *mut c_void,
    dst: *mut CSiftTouched,
    want: u32,
    aborting: bool,
    got_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut io = CSiftF2PgIo {
            p1: file,
            p2: dst.cast(),
            u0: (want as u64) * (size_of::<CSiftTouched>() as u64),
            b0: aborting,
            ..Default::default()
        };
        let r = lock_op(4, &mut io);
        unsafe { *got_out = (io.u1 / (size_of::<CSiftTouched>() as u64)) as u32 };
        r
    })
}

unsafe extern "C" fn spill_close_file(file: *mut c_void) {
    let _ = lock_op(
        5,
        &mut CSiftF2PgIo {
            p1: file,
            ..Default::default()
        },
    );
}

unsafe extern "C" fn spill_release_env() {
    let _ = lock_op(6, &mut CSiftF2PgIo::default());
}

unsafe extern "C" fn spill_invoke_batch(
    fn_ptr: unsafe extern "C" fn(*const CSiftTouched, u32, *mut c_void),
    recs: *const CSiftTouched,
    n: u32,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { fn_ptr(recs, n, arg) };
        Ok(())
    })
}

static SPILL_HOST_OPS: CSpillHostOps = CSpillHostOps {
    create_and_write: spill_create_and_write,
    append: spill_append,
    seek_start: spill_seek_start,
    read_recs: spill_read_recs,
    close_file: spill_close_file,
    release_env: spill_release_env,
    invoke_batch: spill_invoke_batch,
};

pub(crate) fn spill_host_ops() -> *const CSpillHostOps {
    &SPILL_HOST_OPS
}

/* ---- Stage / dirty-snap / 2PC / MultiXact / Ask / Hold ---- */

pub(crate) unsafe fn lock_stage_rows_among_try(
    rel: *mut c_void,
    tids: *const u64,
    n: c_int,
    held: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_stage_rows_among(rel, tids, n, held, err) }
}

pub(crate) unsafe fn lock_dirty_snap_apply(
    snap: *mut c_void,
    tok: u32,
    updater: u32,
    entry: *const c_void,
    part_id_out: *mut u64,
    apply: bool,
) {
    let (mut xmin, mut xmax, mut cur_tok) = (0u32, 0u32, 0u32);
    unsafe {
        sift_f2_pg_snap_info(
            snap,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut xmin,
            &mut xmax,
            &mut cur_tok,
        );
    }
    if !apply {
        unsafe {
            sift_f2_pg_snap_set_dirty(snap, xmin, xmax, tok);
            *part_id_out = if !entry.is_null() {
                (*entry.cast::<CSiftPartitionEntry>()).part_id
            } else {
                SIFT_ESC_PART_ALL
            };
        }
    } else {
        let fl = unsafe { sift_f2_pg_xid_flags(updater) };
        if (fl & 1) == 0 && (fl & 2) != 0 && xmax == 0 {
            unsafe { sift_f2_pg_snap_set_dirty(snap, xmin, updater, cur_tok) };
        }
    }
}

pub(crate) unsafe fn lock_2pc_acquire_try(
    dbid: u32,
    relid: u32,
    tid: u64,
    lockmode: c_int,
    first: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        lock_op(
            9,
            &mut CSiftF2PgIo {
                a: 0,
                b: dbid,
                c: relid,
                u0: tid,
                i0: i64::from(lockmode),
                b0: first,
                ..Default::default()
            },
        )
    })
}

pub(crate) unsafe fn lock_2pc_present(dbid: u32, relid: u32) -> bool {
    let mut io = CSiftF2PgIo {
        a: 1,
        b: dbid,
        c: relid,
        ..Default::default()
    };
    let _ = lock_op(9, &mut io);
    io.b0
}

pub(crate) unsafe fn lock_2pc_probe(
    dbid: u32,
    relid: u32,
    tid: u64,
    mode: c_int,
    tmfd: *mut c_void,
) -> Result<c_int, SiftError> {
    let lm = sift_rs_lock_2pc_mode(mode);
    let mut io = CSiftF2PgIo {
        a: 2,
        b: dbid,
        c: relid,
        u0: tid,
        i0: i64::from(lm),
        p1: tmfd,
        ..Default::default()
    };
    lock_op(9, &mut io)?;
    Ok(if io.u1 != 0 { TM_BEING_MODIFIED } else { TM_OK })
}

pub(crate) unsafe fn wait_staged(rel: *mut c_void, tid: u64, snap: *mut c_void) -> bool {
    let mut xmin = 0u32;
    let mut token = 0u32;
    unsafe { sift_f2_pg_point(c"sift-staged-unwritten".as_ptr()) };
    if unsafe { sift_tbl_rowlock_probe_staged(rel, tid, &mut xmin, &mut token) } != SIFT_SPEC_ACTIVE
    {
        return false;
    }
    unsafe { sift_f2_pg_snap_set_dirty(snap, xmin, 0, token) };
    true
}

pub(crate) unsafe fn staged_stub(slot: *mut c_void, tid: u64) {
    let mut info = CSiftF2PgIo {
        p1: slot,
        ..Default::default()
    };
    let _ = d2_op(1, &mut info);
    let _ = d2_op(
        2,
        &mut CSiftF2PgIo {
            p1: slot,
            a: 1,
            ..Default::default()
        },
    );
    let natts = info.a as usize;
    if natts > 0 && !info.cp0.is_null() {
        unsafe { ptr::write_bytes(info.cp0.cast_mut().cast::<bool>(), 1, natts) };
    }
    let _ = d_op(
        2,
        &mut CSiftF2PgIo {
            p1: slot,
            u0: tid,
            a: info.c,
            ..Default::default()
        },
    );
    let _ = d2_op(
        2,
        &mut CSiftF2PgIo {
            p1: slot,
            a: 5,
            ..Default::default()
        },
    );
}

pub(crate) unsafe fn mx_free(s: *mut CSiftMxMembers) {
    let m = unsafe { &mut *s };
    if !m.members.is_null() {
        unsafe { sift_host_free(m.members.cast()) };
    }
    if !m.running.is_null() {
        unsafe { sift_host_free(m.running.cast()) };
    }
    *m = unsafe { core::mem::zeroed() };
}

pub(crate) unsafe fn mx_read_try(
    m_p: *mut CSiftMxMembers,
    mx: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { mx_free(m_p) };
        let m = unsafe { &mut *m_p };
        m.mx = mx;
        let mut io = CSiftF2PgIo {
            a: 0,
            b: mx,
            p1: ptr::from_mut(&mut m.members).cast(),
            ..Default::default()
        };
        lock_op(10, &mut io)?;
        m.n = io.i0 as c_int;
        if m.n > 0 {
            let mut eb = SiftErrBuf::zeroed();
            let raw = unsafe {
                sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    m.n as usize,
                    1,
                    false,
                    &mut eb,
                )
            };
            if raw.is_null() {
                return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            m.running = raw.cast();
            for i in 0..m.n as usize {
                let xid = unsafe { (*m.members.cast::<u32>().add(i * 2)) };
                unsafe { *m.running.add(i) = (sift_f2_pg_xid_flags(xid) & 2) != 0 };
            }
        }
        Ok(())
    })
}

pub(crate) unsafe fn ask_answer_try(a: *mut CSiftXidAsk, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
        let ask = unsafe { &mut *a };
        if ask.n + ask.nq > SIFT_ASK_MAX {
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
            host_try(|eb| unsafe {
                sift_r3_host_horizon_removable(ask.rel, ask.gone_q, &mut rem, eb)
            })?;
            ask.gone = rem;
            ask.gone_fxid = ask.gone_q;
        }
        ask.nq = 0;
        ask.gone_q = 0;
        ask.rounds += 1;
        Ok(())
    })
}

pub(crate) unsafe fn hold_do_try(
    o_p: *mut CSiftHoldOutside,
    mode: c_int,
    grow: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
        let o = unsafe { &mut *o_p };
        if o.answer {
            host_try(|eb| unsafe { ask_answer_try(&mut o.ask, eb) })?;
        }
        if o.read != 0 {
            host_try(|eb| unsafe { mx_read_try(&mut o.seen, o.read, eb) })?;
        }
        if o.grow && o.grow_lock.is_null() {
            unsafe { sift_shm_host_lwlock_acq(grow, true) };
            o.grow_lock = grow;
        } else if o.grow {
            let st = sift_rs_mx_status_of(mode);
            let fst = sift_rs_mx_status_of(o.first_mode);
            let mut io = CSiftF2PgIo {
                a: 2,
                b: o.base,
                c: o.first,
                u0: (u64::from(fst) << 32) | u64::from(st),
                ..Default::default()
            };
            lock_op(10, &mut io)?;
            o.grown = io.u1 as u32;
            o.grown_from = o.base;
            o.grown_first = o.first;
        }
        o.read = 0;
        o.grow = false;
        o.answer = false;
        Ok(())
    })
}

pub(crate) unsafe fn hold_done(o_p: *mut CSiftHoldOutside) {
    let o = unsafe { &mut *o_p };
    if !o.grow_lock.is_null() {
        unsafe { sift_shm_host_lwlock_rel(o.grow_lock) };
        o.grow_lock = ptr::null_mut();
    }
    unsafe { mx_free(&mut o.seen) };
}
