//! PostgreSQL HOT-walk, heap-probe, vacuum, bulkdelete, and manifest helpers ported from `postgres/buf/page/write.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use std::sync::OnceLock;

use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::SiftVmDirtySet;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_abi::{HostMemCtx, HostReadStream, HostRel, PgIndexInfo, SiftErrBuf, SiftStatus};
use sift_f2_part::probe_write::{PendDelRecC, ProbeDeadHitC, ProbeEntryC};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK, SIFT_BUDGET_MAINT_MEM};
use sift_pg_base::abi::engine::CErrCtx;
use sift_pg_base::abi::sift_types::CSiftPartSpec;
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::CSiftPart;
use sift_pg_col::track::host::{CHear, CHearTrig, sift_col_hear_find, sift_col_hear_read, sift_col_track_deaf};
use sift_pg_col::track::swap::sift_col_ric_origin;
use sift_pg_sys::pg;
use sift_pg_table::f2::ops_vtable::SiftTableFormatOps;
use sift_pg_table::types::CStageBy;

use crate::f2::manifest::col_vac_sparse::{
    sift_vac_sparse_collect, sift_vac_sparse_probe_hash, sift_vac_sparse_remaps,
};
use crate::f2::manifest::mf::rt_parts::sift_rs_manifest_read_parts_impl;
use crate::f2::manifest::mf::rt_read::sift_rs_manifest_read_range_impl;
use crate::f2::manifest::mf::rt_write::sift_manifest_commit;
use crate::f2::manifest::prog_vm_rt::{
    CSiftF2Trace, sift_f2_progress_scopes, sift_f2_progress_scopes_done, sift_f2_trace_begin, sift_f2_trace_end,
    sift_f2_trace_phase, sift_f2_trace_step,
};
use crate::f2::storage::abi::base::{CExtent, CPartDesc};
use crate::f2::storage::abi::consts::SIFT_IOS_MAINT_SEQ;
use crate::f2::storage::abi::structs::{CSiftManifestRead, CSiftPartitionEntry};
use crate::f2::storage::col_delta::srv_scan::sift_cdi_remap_load;
use crate::f2::storage::compact::runner::vac::maint_api::sift_f2_request_tail_if_due;
use crate::f2::storage::compact::runner::xform_rcache_api::{sift_transform_read_root, sift_transform_root_free};
use crate::f2::storage::compact::vacuum_vm::{CVmDirtySet, sift_vm_dirty_free};
use crate::f2::storage::compact::xform::root_cache::CSiftTransformRootView;
use crate::f2::storage::l0::uniq::insert::sift_f2_unique_insert;
use crate::f2::storage::part::prune::time_bounds::sift_f2_hot_cut;
use crate::f2::storage::root::dml::heap_probe::{
    HpStreamStateC, sift_f2s3_hp_same_tid_end_rs, sift_f2s3_hp_stream_next_rs,
};
use crate::f2::storage::root::dml::track::sift_f2_track_note_unchanged;
use crate::f2::storage::root::journal::lookup::sift_f2_journal_added;
use crate::f2::storage::root::rel::rel::{sift_f2_rel, sift_f2_stage_row};
use crate::f2::storage::root::tail::sift_f2_tail_relocate;
use crate::f2::storage::store::sift_f2_store_open;

const CIC_SNAPSHOT_LOG_MS: c_int = 5000;
const TRIG_UPDATE_BEFORE_ROW_OFF: usize = 17;
const SIFT_TID_BATCH_GRANULES: usize = 1024;
const USECS_PER_SEC: i64 = 1_000_000;
const SIFT_VALIDATION_VM_FLAG: u8 = pg::VISIBILITYMAP_ALL_VISIBLE as u8;
const SIFT_READ_STREAM_BATCHING: c_int = 0;
const UNIQUE_CHECK_NO: c_int = 0;
const UNIQUE_CHECK_EXISTING: c_int = 3;
const SIFT_F2_VACUUM_CLEANUP: c_int = 1;
const SIFT_JOB_VACUUM: c_int = 1;
const SIFT_XSTAT_COMMITTED: c_int = 2;
const SIFT_XSTAT_ABORTED: c_int = 3;
const INVALID_PROC_NUMBER: pg::ProcNumber = -1;
const PG_BACKEND_ST_PID_OFF: usize = 4;
const PG_BACKEND_ST_XACT_TS_OFF: usize = 24;
const PG_BACKEND_ST_APPNAME_OFF: usize = 240;
#[cfg(feature = "testing")]
const SIFT_TEST_PHASE_COL_FILL: c_int = 3;
#[cfg(feature = "testing")]
const SIFT_F2_GATE_CIC_PROBE: c_int = 49;
#[cfg(feature = "testing")]
const SIFT_F2_GATE_VACUUM_BULK_SETTLED: c_int = 57;

#[repr(C)]
struct SiftHotWalk {
    page: pg::Page,
    off: pg::OffsetNumber,
    next: pg::OffsetNumber,
    hops: u16,
    prior: pg::TransactionId,
}

#[repr(C)]
union FnCast<F: Copy> {
    raw: *mut c_void,
    func: F,
}

unsafe extern "C" {
    fn sift_tbl_ops(rel: *mut HostRel) -> *const SiftTableFormatOps;
    #[cfg(feature = "testing")]
    static sift_test_io_read_stream: bool;
    #[cfg(feature = "testing")]
    static sift_vm_page_reads: u64;
    #[cfg(feature = "testing")]
    static sift_test_build_gate: bool;
    #[cfg(feature = "testing")]
    static mut sift_scope_validated: u64;
}

unsafe extern "C-unwind" {
    #[cfg(feature = "testing")]
    fn sift_test_wait(key: c_int);
}

#[inline]
unsafe fn page_max_offset(page: pg::Page) -> pg::OffsetNumber {
    // SAFETY: `pd_lower` is at offset 12 in `PageHeaderData`; line pointers start at offset 24 (4 bytes each).
    unsafe {
        let lower = (*page.cast::<pg::PageHeaderData>()).pd_lower as usize;
        if lower <= 24 { 0 } else { ((lower - 24) / 4) as pg::OffsetNumber }
    }
}

#[inline]
unsafe fn page_item_id(page: pg::Page, off: pg::OffsetNumber) -> pg::ItemId {
    // SAFETY: `pd_linp` starts at byte offset 24 (`SizeOfPageHeaderData`) and is 1-indexed.
    unsafe { page.cast::<u8>().add(24 + (usize::from(off) - 1) * 4).cast::<pg::ItemIdData>() }
}

#[inline]
fn item_id_flags(lp: &pg::ItemIdData) -> u16 {
    lp.lp_flags() as u16
}

#[inline]
fn item_id_off(lp: &pg::ItemIdData) -> u16 {
    lp.lp_off() as u16
}

#[inline]
fn item_id_len(lp: &pg::ItemIdData) -> u32 {
    lp.lp_len() as u32
}

unsafe fn hot_walk_begin(w: &mut SiftHotWalk, page: pg::Page, root: pg::OffsetNumber) {
    *w = SiftHotWalk { page, off: 0, next: root, hops: 0, prior: 0 };
}

unsafe fn hot_walk_next(w: &mut SiftHotWalk) -> pg::HeapTupleHeader {
    // SAFETY: walks a locked PostgreSQL heap page HOT chain starting from `w.next`.
    unsafe {
        let mut lp: pg::ItemId = ptr::null_mut();
        let max_off = page_max_offset(w.page);
        if w.next != 0 && w.next <= max_off {
            lp = page_item_id(w.page, w.next);
        }
        if !lp.is_null() && w.hops == 0 && item_id_flags(&*lp) == pg::LP_REDIRECT {
            w.next = item_id_off(&*lp);
            lp = ptr::null_mut();
            if w.next != 0 && w.next <= max_off {
                lp = page_item_id(w.page, w.next);
            }
        }
        w.off = w.next;
        w.next = 0;
        if lp.is_null() || item_id_flags(&*lp) != pg::LP_NORMAL as u16 || w.hops >= pg::MaxHeapTuplesPerPage as u16 {
            return ptr::null_mut();
        }
        w.hops += 1;
        let tuple = w.page.cast::<u8>().add(usize::from(item_id_off(&*lp))).cast::<pg::HeapTupleHeaderData>();
        if w.prior != 0 && pg::HeapTupleHeaderGetRawXmin(tuple) != w.prior {
            return ptr::null_mut();
        }
        if ((*tuple).t_infomask2 & pg::HEAP_HOT_UPDATED) != 0 {
            w.next = (*tuple).t_ctid.ip_posid;
            w.prior = pg::HeapTupleHeaderGetUpdateXid(tuple);
        }
        tuple
    }
}

/// # Safety
/// `page`, `first`, and `last` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn sift_hot_chain_ends_try(
    page: pg::Page,
    root: u16,
    first: *mut pg::HeapTupleHeader,
    last: *mut pg::HeapTupleHeader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: walks HOT chain on locked page and writes first/last tuple headers.
        unsafe {
            let mut w = SiftHotWalk { page, off: 0, next: root, hops: 0, prior: 0 };
            hot_walk_begin(&mut w, page, root);
            let f = hot_walk_next(&mut w);
            *first = f;
            *last = f;
            if !f.is_null() {
                loop {
                    let next = hot_walk_next(&mut w);
                    if next.is_null() {
                        break;
                    }
                    *last = next;
                }
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

unsafe extern "C-unwind" fn hp_stream_next(
    _s: *mut pg::ReadStream,
    cd: *mut c_void,
    pbd: *mut c_void,
) -> pg::BlockNumber {
    // SAFETY: invokes `sift_f2s3_hp_stream_next_rs` for the `HpStreamStateC`.
    unsafe {
        let st = &mut *cd.cast::<HpStreamStateC>();
        let (s0, s1) = if pbd.is_null() {
            (None, None)
        } else {
            let ints = pbd.cast::<c_int>();
            (ints.as_mut(), ints.add(1).as_mut())
        };
        sift_f2s3_hp_stream_next_rs(st.entries, st.n, &mut st.pos, s0, s1)
    }
}

unsafe fn hp_probe_gone(
    heap: *mut HostRel,
    oldest: pg::TransactionId,
    buf: pg::Buffer,
    tid: u64,
    rec: &mut PendDelRecC,
) -> bool {
    // SAFETY: probes a locked heap buffer's HOT chain for `tid` via `HeapTupleSatisfiesVacuum`.
    unsafe {
        let mut w = SiftHotWalk { page: ptr::null_mut(), off: 0, next: 0, hops: 0, prior: 0 };
        hot_walk_begin(&mut w, pg::BufferGetPage(buf), (tid & 0xFFFF) as pg::OffsetNumber);
        let mut xmax: pg::TransactionId = 0;
        let mut gone = true;
        while gone {
            let t = hot_walk_next(&mut w);
            if t.is_null() {
                break;
            }
            if ((*t).t_infomask & pg::HEAP_XMIN_COMMITTED) != 0 && ((*t).t_infomask & pg::HEAP_XMAX_INVALID as u16) != 0
            {
                return false;
            }
            let blk = (tid >> 16) as u32;
            let mut ht = pg::HeapTupleData {
                t_len: item_id_len(&*page_item_id(w.page, w.off)),
                t_self: pg::ItemPointerData {
                    ip_blkid: pg::BlockIdData { bi_hi: (blk >> 16) as u16, bi_lo: blk as u16 },
                    ip_posid: w.off,
                },
                t_tableOid: (*heap.cast::<pg::RelationData>()).rd_id,
                t_data: t,
            };
            let res = pg::HeapTupleSatisfiesVacuum(&mut ht, oldest, buf);
            if res == pg::HEAPTUPLE_DEAD {
                xmax = 0;
            } else if res == pg::HEAPTUPLE_RECENTLY_DEAD {
                xmax = pg::HeapTupleHeaderGetUpdateXid(ht.t_data);
            } else {
                gone = false;
            }
        }
        if gone {
            *rec = PendDelRecC { tid, xmax, cmax: 0 };
        }
        gone
    }
}

unsafe fn wr_log_older_snaps(phase: &str) {
    // SAFETY: logs backends holding older snapshots during CIC validation.
    unsafe {
        let lx = if pg::ActiveSnapshotSet() {
            (*pg::GetActiveSnapshot()).xmin
        } else {
            (&raw const pg::TransactionXmin).read()
        };
        if lx < 3 {
            return;
        }
        let mut nv: c_int = 0;
        let vx = pg::GetCurrentVirtualXIDs(
            lx,
            true,
            false,
            pg::PROC_IS_AUTOVACUUM | pg::PROC_IN_VACUUM | pg::PROC_IN_SAFE_IC,
            &mut nv,
        );
        let now = if nv != 0 { pg::GetCurrentTimestamp() } else { 0 };
        for i in 0..nv.max(0) as usize {
            let v = *vx.add(i);
            let s = if v.procNumber != INVALID_PROC_NUMBER {
                pg::pgstat_get_beentry_by_proc_number(v.procNumber)
            } else {
                ptr::null()
            };
            if !s.is_null() {
                let sb = s.cast::<u8>();
                let pid = sb.add(PG_BACKEND_ST_PID_OFF).cast::<c_int>().read_unaligned();
                let ts = sb.add(PG_BACKEND_ST_XACT_TS_OFF).cast::<pg::TimestampTz>().read_unaligned();
                if pid > 0 && ts != 0 && pg::TimestampDifferenceExceeds(ts, now, CIC_SNAPSHOT_LOG_MS) {
                    let app_ptr = sb.add(PG_BACKEND_ST_APPNAME_OFF).cast::<*const c_char>().read_unaligned();
                    let app = if !app_ptr.is_null() && app_ptr.read() != 0 {
                        CStr::from_ptr(app_ptr).to_string_lossy()
                    } else {
                        "-".into()
                    };
                    let age = (now - ts) / USECS_PER_SEC;
                    let msg = format!(
                        "CIC {phase} WaitForOlderSnapshots may block on PID {pid} (vxid {}/{}, app={app}, age={age}s)",
                        v.procNumber, v.localTransactionId
                    );
                    crate::storage::common::or_raise(crate::f2::storage::tier::policy::pg_ereport(
                        pg::LOG,
                        0,
                        &msg,
                        None,
                    ));
                }
            }
        }
        pg::pfree(vx.cast());
    }
}

/// # Safety
/// All output pointers and `heap` must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s3_hp_begin_try(
    heap: *mut HostRel,
    skip_visible: bool,
    sift_table_out: *mut bool,
    oldest_out: *mut u32,
    vm_ptr_out: *mut *mut SiftVmDirtySet,
    vm_heap_blocks_out: *mut u32,
    vm_nheap_blocks_out: *mut u32,
    ordered_out: *mut *mut pg::Tuplesortstate,
    max_entries_out: *mut usize,
    max_packed_out: *mut usize,
    hit_max_out: *mut usize,
    vm_pages_start_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: initializes heap-probe VM dirty set or datum tuplesort and probe budgets.
        unsafe {
            let crt = &crate::host::bindings().crt;
            let budget = (crt.sift_mem_budget_bytes)(SIFT_BUDGET_MAINT_MEM, 4, 1).min(PG_MAX_ALLOC_SIZE);
            let batch_lim = crate::c::sift_host_limit_get(c"probe_batch_bytes".as_ptr(), budget as i64) as usize;
            let batch = if batch_lim > 0 { batch_lim } else { budget };
            let probe = (crt.sift_mem_budget_bytes)(SIFT_BUDGET_MAINT_MEM, 8, 1);
            let vm = pg::palloc0(size_of::<CVmDirtySet>()).cast::<CVmDirtySet>();
            (*vm).all_dirty = true;
            *vm_ptr_out = vm.cast();
            let is_tbl = sift_pg_base::pg::externs::sift_tbl_is_table(heap);
            *sift_table_out = is_tbl;
            *oldest_out = pg::GetOldestNonRemovableTransactionId(heap.cast());
            *max_entries_out = (batch / size_of::<ProbeEntryC>()).max(1);
            *hit_max_out =
                (probe / size_of::<ProbeDeadHitC>()).min(PG_MAX_ALLOC_SIZE / size_of::<ProbeDeadHitC>()).max(64);
            #[cfg(feature = "testing")]
            {
                *vm_pages_start_out = (&raw const sift_vm_page_reads).read();
            }
            #[cfg(not(feature = "testing"))]
            {
                *vm_pages_start_out = 0;
            }
            *vm_heap_blocks_out = 0;
            *ordered_out = ptr::null_mut();
            *max_packed_out = 0;
            if skip_visible {
                if !is_tbl {
                    let def_bytes = probe.min(PG_MAX_ALLOC_SIZE) as i64;
                    let lim = crate::c::sift_host_limit_get(c"probe_vm_bytes".as_ptr(), def_bytes);
                    let bytes = if lim > 0 { lim as u64 } else { def_bytes as u64 };
                    let cap = bytes.saturating_mul(8).min(u64::from(u32::MAX - 1)) as u32;
                    *vm_heap_blocks_out = (crate::host::bindings().maint.sift_vm_dirty_capture)(
                        vm.cast::<SiftVmDirtySet>().as_mut(),
                        heap.as_ref(),
                        SIFT_VALIDATION_VM_FLAG,
                        cap,
                    );
                }
                *max_packed_out = (budget / 4).max(budget.min(256 * 1024)) / size_of::<u64>();
            } else {
                *ordered_out = pg::tuplesort_begin_datum(
                    pg::INT8OID,
                    pg::Int8LessOperator,
                    0,
                    false,
                    ((budget / 1024) as c_int).max(64),
                    ptr::null_mut(),
                    pg::TUPLESORT_NONE,
                );
            }
            *vm_nheap_blocks_out = (*vm).nheap_blocks;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `vm_ptr` and `ordered` may be null or valid; `vm_pages_out` must be valid.
pub(crate) unsafe fn sift_f2s3_hp_end(
    vm_ptr: *mut SiftVmDirtySet,
    ordered: *mut pg::Tuplesortstate,
    vm_pages_start: u64,
    heap_pages: u64,
    batches: u64,
    mut freed_extra: usize,
    vm_pages_out: *mut u64,
) {
    // SAFETY: releases probe VM dirty set, tuplesort state, and OS memory.
    unsafe {
        #[cfg(feature = "testing")]
        {
            *vm_pages_out = (&raw const sift_vm_page_reads).read().wrapping_sub(vm_pages_start);
            if (&raw const sift_test_build_gate).read() {
                let msg = format!(
                    "sift validation probe: {} VM pages, {heap_pages} heap pages, {batches} batches",
                    *vm_pages_out
                );
                crate::storage::common::or_raise(crate::f2::storage::tier::policy::pg_ereport(
                    crate::f2::storage::tier::policy::PG_DEBUG1,
                    0,
                    &msg,
                    None,
                ));
            }
        }
        #[cfg(not(feature = "testing"))]
        {
            let _ = (vm_pages_start, heap_pages, batches);
            *vm_pages_out = 0;
        }
        if !vm_ptr.is_null() {
            let vm = vm_ptr.cast::<CVmDirtySet>();
            freed_extra += ((*vm).nheap_blocks as usize + 7) / 8;
            sift_vm_dirty_free(vm);
            pg::pfree(vm.cast());
        }
        if !ordered.is_null() {
            pg::tuplesort_end(ordered);
        }
        (crate::host::bindings().crt.sift_mem_release_os)(freed_extra);
    }
}

/// # Safety
/// `ordered` must be valid; `err` valid or null.
pub(crate) unsafe fn sift_f2s3_hp_tuplesort_put_try(
    ordered: *mut pg::Tuplesortstate,
    val: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: puts int64 datum into `ordered`.
        unsafe { pg::tuplesort_putdatum(ordered, val as pg::Datum, false) };
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `ordered`, `has_out`, `val_out` must be valid; `err` valid or null.
pub(crate) unsafe fn sift_f2s3_hp_tuplesort_next_try(
    ordered: *mut pg::Tuplesortstate,
    has_out: *mut bool,
    val_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: reads next sorted int64 datum from `ordered`.
        unsafe {
            let mut value: pg::Datum = 0;
            let mut isnull = false;
            let has = pg::tuplesort_getdatum(ordered, true, false, &mut value, &mut isnull, ptr::null_mut());
            *has_out = has;
            *val_out = if has { value as i64 } else { 0 };
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `heap`, `vm_buf_inout`, `visible_out` must be valid; `err` valid or null.
pub(crate) unsafe fn sift_f2s3_hp_vm_check_try(
    heap: *mut HostRel,
    blk: u32,
    vm_buf_inout: *mut c_int,
    visible_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: queries PostgreSQL visibility map for `blk`.
        unsafe {
            *visible_out =
                (pg::visibilitymap_get_status(heap.cast(), blk, vm_buf_inout) & SIFT_VALIDATION_VM_FLAG) != 0;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

#[inline]
unsafe fn xid_foreign_status(xid: u32) -> c_int {
    // SAFETY: queries PG transaction progress and commit status.
    unsafe {
        if pg::TransactionIdIsInProgress(xid) {
            1
        } else if pg::TransactionIdDidCommit(xid) {
            SIFT_XSTAT_COMMITTED
        } else {
            SIFT_XSTAT_ABORTED
        }
    }
}

#[inline]
unsafe fn xid_aborted(xid: u32) -> bool {
    // SAFETY: mirrors `sift_xid_aborted` in `runtime.h`.
    unsafe { !pg::TransactionIdDidCommit(xid) && xid_foreign_status(xid) == SIFT_XSTAT_ABORTED }
}

#[inline]
fn xid_precedes(id1: u32, id2: u32) -> bool {
    if id1 < 3 || id2 < 3 { id1 < id2 } else { (id1.wrapping_sub(id2) as i32) < 0 }
}

/// # Safety
/// `heap`, `xmin_out`, `cmin_out`, `del_out`, `ended_out` must be valid; `err` valid or null.
pub(crate) unsafe fn sift_f2s3_hp_ended_try(
    heap: *mut HostRel,
    tid: u64,
    xmin_out: *mut u32,
    cmin_out: *mut u32,
    del_out: *mut PendDelRecC,
    ended_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: probes `sift_tbl_ops(heap)->row_ends` for `tid`.
        unsafe {
            let (mut xmin, mut cmin, mut xmax, mut cmax) = (0u32, 0u32, 0u32, 0u32);
            let ops = sift_tbl_ops(heap);
            let found = (*ops).row_ends.is_some_and(|f| {
                f(heap.as_ref(), tid, Some(&mut xmin), Some(&mut cmin), Some(&mut xmax), Some(&mut cmax))
            });
            let ended = found && xmax >= 3 && !xid_aborted(xmax);
            *ended_out = ended;
            if ended {
                *xmin_out = xmin;
                *cmin_out = if pg::TransactionIdIsCurrentTransactionId(xmin) { cmin } else { 0 };
                *del_out = PendDelRecC {
                    tid,
                    xmax,
                    cmax: if pg::TransactionIdIsCurrentTransactionId(xmax) { cmax } else { 0 },
                };
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `heap`, `rec_out`, `gone_out` must be valid; `err` valid or null.
pub(crate) unsafe fn sift_f2s3_hp_row_gone_try(
    heap: *mut HostRel,
    oldest: u32,
    tid: u64,
    rec_out: *mut PendDelRecC,
    gone_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: probes `sift_tbl_ops(heap)->row_ends` and checks committed xmax.
        unsafe {
            let (mut xmin, mut cmin, mut xmax, mut cmax) = (0u32, 0u32, 0u32, 0u32);
            let ops = sift_tbl_ops(heap);
            let found = (*ops).row_ends.is_some_and(|f| {
                f(heap.as_ref(), tid, Some(&mut xmin), Some(&mut cmin), Some(&mut xmax), Some(&mut cmax))
            });
            let gone = found && xmax != 0 && xid_foreign_status(xmax) == SIFT_XSTAT_COMMITTED;
            *gone_out = gone;
            if gone {
                let keep = xmax >= 3 && !xid_precedes(xmax, oldest);
                *rec_out = PendDelRecC { tid, xmax: if keep { xmax } else { 0 }, cmax: 0 };
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `err` must be valid or null.
pub(crate) unsafe fn sift_f2s3_hp_build_gate_21_try(err: *mut SiftErrBuf) -> SiftStatus {
    #[cfg(feature = "testing")]
    let res = guard(|| {
        // SAFETY: test build gate 21.
        unsafe {
            if (&raw const sift_test_build_gate).read() {
                sift_test_wait(21);
            }
        }
    })
    .map_err(SiftError::from);
    #[cfg(not(feature = "testing"))]
    let res: Result<(), SiftError> = Ok(());
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s3_wr_aminsert_try(
    index: *mut HostRel,
    values: *mut u64,
    isnull: *mut bool,
    heap_tid: *mut CItemPointerData,
    heap: *mut HostRel,
    check_unique: c_int,
    index_unchanged: bool,
    index_info: *mut PgIndexInfo,
    ret_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: performs columnar F2 `aminsert` (journal, unique check or stage row).
        unsafe {
            let mut by = CStageBy {
                xid: pg::GetCurrentTransactionId(),
                cid: pg::GetCurrentCommandId(true),
                ..CStageBy::default()
            };
            if check_unique != UNIQUE_CHECK_EXISTING {
                sift_f2_journal_added(&*index, &*heap, values, isnull, &*heap_tid);
            }
            let heap_trig = (*heap.cast::<pg::RelationData>()).trigdesc;
            let has_br_upd =
                !heap_trig.is_null() && heap_trig.cast::<u8>().add(TRIG_UPDATE_BEFORE_ROW_OFF).cast::<bool>().read();
            let pg_info = &*index_info.cast::<pg::IndexInfo>();
            by.unchanged = index_unchanged && !has_br_upd && pg_info.ii_Predicate.is_null();
            if check_unique != UNIQUE_CHECK_NO {
                if by.unchanged {
                    sift_f2_track_note_unchanged(&*index, &*heap_tid);
                }
                *ret_out = sift_f2_unique_insert(
                    &*index,
                    &*heap,
                    values.cast(),
                    isnull,
                    &*heap_tid,
                    check_unique,
                    &mut *index_info,
                );
            } else {
                by.provisional = pg_info.ii_CheckedUnchanged && (crate::host::bindings().f1.sift_col_track_on)(index);
                sift_f2_stage_row(index, values.cast(), isnull, heap_tid, by);
                *ret_out = false;
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

pub(crate) fn sift_f2s3_wr_overlay_rows(part_rows: u64) -> u64 {
    (crate::host::bindings().preagg.sift_f2s_overlay_rows)(part_rows)
}

/// # Safety
/// `info`, `stats` (may be null), `res_out` must be valid; `err` valid or null.
pub(crate) unsafe fn sift_f2s3_wr_amvacuumcleanup_try(
    info: *mut pg::IndexVacuumInfo,
    stats: *mut pg::IndexBulkDeleteResult,
    res_out: *mut *mut pg::IndexBulkDeleteResult,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: runs F2 vacuum cleanup via `sift_f2_vacuum_run`.
        unsafe {
            *res_out = (crate::host::bindings().maint.sift_f2_vacuum_run)(
                info.as_mut(),
                stats.as_mut(),
                SIFT_F2_VACUUM_CLEANUP,
            );
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
pub(crate) unsafe fn f2e_probe_open(
    heap: *mut HostRel,
    state: *mut HpStreamStateC,
    boundary: i32,
    stream: *mut *mut HostReadStream,
    strategy: *mut *mut pg::BufferAccessStrategyData,
    carried: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: initializes read stream and access strategy for heap probe.
        unsafe {
            if boundary != 0 {
                hp_stream_next(ptr::null_mut(), state.cast(), ptr::null_mut());
                *carried = (*state).pos;
            }
            if (*state).pos < (*state).n {
                let bas = pg::GetAccessStrategy(pg::BufferAccessStrategyType::BAS_BULKREAD);
                *strategy = bas;
                #[cfg(feature = "testing")]
                let io_stream_on = (&raw const sift_test_io_read_stream).read();
                #[cfg(not(feature = "testing"))]
                let io_stream_on = true;
                if !bas.is_null() && io_stream_on {
                    *stream = pg::read_stream_begin_relation(
                        pg::READ_STREAM_MAINTENANCE | SIFT_READ_STREAM_BATCHING,
                        bas,
                        heap.cast(),
                        pg::ForkNumber::MAIN_FORKNUM,
                        Some(hp_stream_next),
                        state.cast(),
                        2 * size_of::<c_int>(),
                    )
                    .cast();
                }
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `stream` and `strategy` may be null or valid.
pub(crate) unsafe fn f2e_probe_close(stream: *mut HostReadStream, strategy: *mut pg::BufferAccessStrategyData) {
    // SAFETY: closes optional read stream and frees optional access strategy.
    unsafe {
        if !stream.is_null() {
            sift_pg_base::pg::externs::read_stream_end(stream);
        }
        if !strategy.is_null() {
            pg::FreeAccessStrategy(strategy);
        }
    }
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2e_probe_next(
    heap: *mut HostRel,
    state: *mut HpStreamStateC,
    stream: *mut c_void,
    strategy: *mut c_void,
    arg: *mut c_void,
    record: unsafe extern "C" fn(*mut c_void, u32, u32, PendDelRecC),
    boundary: i32,
    carried: i32,
    oldest: u32,
    next: u32,
    retained: *mut i32,
    remaining: *mut i32,
    pages: *mut u64,
    probed: *mut u64,
    found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: reads next heap buffer (from boundary, read stream, or direct ReadBufferExtended) and probes TIDs.
        unsafe {
            if (&raw const pg::InterruptPending).read() != 0 {
                pg::ProcessInterrupts();
            }
            let mut buf: pg::Buffer = 0;
            let mut span = [0 as c_int; 2];
            *retained = boundary;
            *remaining = 0;
            if carried != 0 {
                buf = boundary;
                span[1] = carried;
                *retained = 0;
            } else if !stream.is_null() {
                let mut data: *mut c_void = ptr::null_mut();
                buf = pg::read_stream_next_buffer(stream.cast(), &mut data);
                if buf != 0 && !data.is_null() {
                    let ints = data.cast::<c_int>();
                    span[0] = ints.read_unaligned();
                    span[1] = ints.add(1).read_unaligned();
                }
            } else {
                let blk = hp_stream_next(ptr::null_mut(), state.cast(), span.as_mut_ptr().cast());
                if blk != u32::MAX {
                    buf = pg::ReadBufferExtended(
                        heap.cast(),
                        pg::ForkNumber::MAIN_FORKNUM,
                        blk,
                        pg::ReadBufferMode::RBM_NORMAL,
                        strategy.cast(),
                    );
                }
            }
            *found = buf != 0;
            if *found {
                let end = span[0] + span[1];
                *pages = u64::from(carried == 0);
                pg::LockBuffer(buf, pg::BufferLockMode(pg::BUFFER_LOCK_SHARE));
                let mut i = span[0];
                while i < end {
                    let mut rec = PendDelRecC { tid: 0, xmax: 0, cmax: 0 };
                    let nx = sift_f2s3_hp_same_tid_end_rs((*state).entries, i, end);
                    *probed += 1;
                    let tid = (*(*state).entries.add(i as usize)).tid;
                    if hp_probe_gone(heap, oldest, buf, tid, &mut rec) {
                        record(arg, i as u32, nx as u32, rec);
                    }
                    i = nx;
                }
                pg::LockBuffer(buf, pg::BufferLockMode(pg::BUFFER_LOCK_UNLOCK));
                if pg::BufferGetBlockNumber(buf) == next {
                    *retained = buf;
                } else {
                    pg::ReleaseBuffer(buf);
                }
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2e_vac_prepare(
    rel: *mut HostRel,
    heap: *mut HostRel,
    callback: *mut c_void,
    arg: *mut c_void,
    validate: bool,
    probe: bool,
    spec: *mut *mut CSiftPartSpec,
    part_cx: *mut *mut HostMemCtx,
    p_cx: *mut *mut HostMemCtx,
    vm_ptr: *mut *mut c_void,
    dead_max: *mut usize,
    batch_granules: *mut u32,
    sparse: *mut bool,
    tids: *mut *mut u64,
    ntids: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: prepares VM dirty set, optional sparse TIDs, AllocSet contexts, and vacuum batch budgets.
        unsafe {
            let vm = pg::palloc0(size_of::<CVmDirtySet>()).cast::<CVmDirtySet>();
            (*vm).all_dirty = true;
            if validate {
                #[cfg(feature = "testing")]
                sift_pg_base::pg::externs::sift_test_phase_wait(SIFT_F2_GATE_CIC_PROBE);
                pg::pgstat_progress_update_param(pg::PROGRESS_CREATEIDX_TUPLES_DONE, 0);
            }
            if !probe {
                (crate::host::bindings().maint.sift_vm_dirty_build)(
                    vm.cast::<SiftVmDirtySet>().as_mut(),
                    heap.as_ref(),
                );
                *sparse = sift_vac_sparse_collect(vm.cast(), callback.cast(), arg, tids, ntids);
            }
            *spec = &raw mut (*sift_f2_rel(rel)).spec;
            let crt = &crate::host::bindings().crt;
            *part_cx =
                (crt.sift_mem_allocset_create)(pg::CurrentMemoryContext.cast(), c"sift f2 bulkdelete part".as_ptr());
            *p_cx = (crt.sift_mem_allocset_create)(
                pg::CurrentMemoryContext.cast(),
                c"sift f2 bulkdelete partition".as_ptr(),
            );
            *vm_ptr = vm.cast();
            let b4 = (crt.sift_mem_budget_bytes)(SIFT_BUDGET_MAINT_MEM, 4, 1);
            *dead_max = (b4 / size_of::<PendDelRecC>()).min(PG_MAX_ALLOC_SIZE / size_of::<PendDelRecC>()).max(64);
            let b8 = (crt.sift_mem_budget_bytes)(SIFT_BUDGET_MAINT_MEM, 8, 1);
            *batch_granules = (b8 / 16384).min(SIFT_TID_BATCH_GRANULES).max(64) as u32;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel`, `entry`, and `remap` must be valid; `err` valid or null.
pub(crate) unsafe fn f2e_vac_remap(
    rel: *mut HostRel,
    entry: *mut c_void,
    version: u64,
    remap: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: loads column-delta remap map for `entry`.
        unsafe {
            *remap =
                sift_cdi_remap_load(rel.as_ref(), entry.cast::<CSiftPartitionEntry>().as_ref(), None, version).cast();
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `callback`, `tids`, and `dead` must be valid for `n` items; `err` valid or null.
pub(crate) unsafe fn f2e_vac_dead(
    callback: *mut c_void,
    arg: *mut c_void,
    tids: *const u64,
    dead: *mut u8,
    n: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: invokes PG's `IndexBulkDeleteCallback` for each packed TID.
        unsafe {
            let cb: unsafe extern "C-unwind" fn(*mut pg::ItemPointerData, *mut c_void) -> bool =
                FnCast { raw: callback }.func;
            for i in 0..n {
                let addr = *tids.add(i);
                let blk = (addr >> 16) as u32;
                let mut ip = pg::ItemPointerData {
                    ip_blkid: pg::BlockIdData { bi_hi: (blk >> 16) as u16, bi_lo: blk as u16 },
                    ip_posid: (addr & 0xFFFF) as u16,
                };
                *dead.add(i) = u8::from(cb(&mut ip, arg));
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2e_vac_sparse(
    rel: *mut HostRel,
    entry: *mut c_void,
    desc: *mut c_void,
    remap: *mut c_void,
    tids: *const u64,
    n: i32,
    record: unsafe extern "C" fn(*mut c_void, PendDelRecC),
    arg: *mut c_void,
    part: *mut *mut CSiftPart,
    dir: *mut *mut c_void,
    masks: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: delegates to `sift_vac_sparse_remaps`.
        unsafe {
            sift_vac_sparse_remaps(
                rel,
                entry.cast(),
                desc.cast(),
                remap.cast(),
                tids,
                n,
                part.cast(),
                dir.cast(),
                masks.cast(),
                record as *const c_void,
                arg,
            );
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// Pointers may be null or valid.
pub(crate) unsafe fn f2e_vac_release(
    part: *mut HostMemCtx,
    partition: *mut HostMemCtx,
    vm: *mut SiftVmDirtySet,
    tids: *mut u64,
    bytes: usize,
) {
    // SAFETY: frees temporary vacuum allocations, contexts, and VM dirty set.
    unsafe {
        if !tids.is_null() {
            pg::pfree(tids.cast());
        }
        if !part.is_null() {
            pg::MemoryContextDelete(part.cast());
        }
        if !partition.is_null() {
            pg::MemoryContextDelete(partition.cast());
        }
        (crate::host::bindings().crt.sift_mem_release_os)(bytes);
        if !vm.is_null() {
            sift_vm_dirty_free(vm.cast());
            pg::pfree(vm.cast());
        }
    }
}

pub(crate) fn f2e_vac_progress(scanned: u64) {
    // SAFETY: updates CREATE INDEX progress counter.
    unsafe { pg::pgstat_progress_update_param(pg::PROGRESS_CREATEIDX_TUPLES_DONE, scanned as i64) };
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2e_vac_hash(
    rel: *mut HostRel,
    part: *mut CSiftPart,
    desc: *mut c_void,
    dir: *mut c_void,
    masks: *mut c_void,
    remap: *mut c_void,
    tids: *const u64,
    first: i32,
    end: i32,
    record: unsafe extern "C" fn(*mut c_void, PendDelRecC),
    arg: *mut c_void,
    probe: bool,
    sparse: bool,
    used: *mut bool,
    probes: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: sets sequential maintenance I/O mode and runs sparse TID hash probe when eligible.
        unsafe {
            if !probe {
                (*part).io_mode = SIFT_IOS_MAINT_SEQ;
            }
            let do_use = sparse && (*part).remote.is_null();
            *used = do_use;
            if do_use {
                sift_vac_sparse_probe_hash(
                    rel,
                    part.cast(),
                    desc.cast(),
                    dir.cast(),
                    masks.cast(),
                    remap.cast(),
                    tids.add(first as usize),
                    end - first,
                    record as *const c_void,
                    arg,
                    probes,
                );
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// All output pointers and `info` must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2e_bulk_begin(
    info: *mut pg::IndexVacuumInfo,
    irel: *mut *mut HostRel,
    heaprel: *mut *mut HostRel,
    ctx: *mut *mut c_void,
    trace: *mut *mut c_void,
    report_progress: *mut bool,
    custom: *mut bool,
    track_on: *mut bool,
    origin: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: initializes bulkdelete trace, error context, pacing, and horizon read guard.
        unsafe {
            let index = (*info).index.cast::<HostRel>();
            let heap = (*info).heaprel.cast::<HostRel>();
            let err_ctx = pg::palloc0(size_of::<CErrCtx>()).cast::<CErrCtx>();
            let tr = pg::palloc0(size_of::<CSiftF2Trace>()).cast::<CSiftF2Trace>();
            *ctx = err_ctx.cast();
            *trace = tr.cast();
            let prog = (*info).report_progress;
            *custom = prog && sift_pg_table::am::utility::sift_concurrent_validation_start(heap, index);
            let is_autovac = (&raw const pg::MyBackendType).read() == pg::BackendType::B_AUTOVAC_WORKER;
            if !prog && !is_autovac {
                let oid = (*index.cast::<pg::RelationData>()).rd_id;
                (crate::host::bindings().maint.sift_maint_rel_vacuum_begin)(oid, true);
            }
            (crate::host::bindings().maint.sift_f2_pace_begin)();
            sift_f2_trace_begin(tr, index, SIFT_JOB_VACUUM, false);
            (crate::host::bindings().crt.sift_horizon_vacuum_read_begin)(index);
            sift_f2_trace_phase(tr, c"bulkdelete".as_ptr());
            *irel = index;
            *heaprel = heap;
            *report_progress = prog;
            *track_on = (crate::host::bindings().f1.sift_col_track_on)(index);
            *origin = if prog { sift_col_ric_origin(index) } else { 0 };
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    let status = super::write_status(unsafe { err.as_mut() }, res);
    if status == SiftStatus::Ok {
        // SAFETY: pushes error context after successful bulkdelete initialization.
        unsafe {
            let oid = (*(*irel).cast::<pg::RelationData>()).rd_id;
            (crate::host::bindings().crt.sift_errctx_push)((*ctx).cast(), oid);
        }
    }
    status
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
pub(crate) unsafe fn f2e_bulk_witness(
    rel: *mut HostRel,
    heap: *mut HostRel,
    hearing: *mut bool,
    valid: *mut bool,
    trigger: *mut u32,
    witness: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: reads row-trigger witness state for `rel`/`heap` and frees trigger list.
        unsafe {
            let own = sift_col_hear_find(rel.as_ref(), true);
            let mut h = [CHear::default(); 2];
            let heap_oid = (*heap.cast::<pg::RelationData>()).rd_id;
            sift_col_hear_read(heap_oid, rel.as_ref(), own.as_ref(), Some(&mut h));
            *hearing = sift_col_track_deaf(heap.as_ref()).is_null();
            let ok = h[0].ok && h[1].ok && h[0].witness == h[1].witness;
            *valid = ok;
            if ok && !own.is_null() {
                let first = (*(*own.cast::<pg::List>()).elements).ptr_value.cast::<CHearTrig>();
                *trigger = (*first).oid;
                *witness = h[0].witness;
            }
            pg::list_free_deep(own.cast());
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` and `replaced` must be valid; `err` valid or null.
pub(crate) unsafe fn f2e_bulk_validate(rel: *mut HostRel, replaced: *mut bool, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: runs validation trace step, scope validation if scoped, and older-snapshot logging.
        unsafe {
            sift_f2_trace_step(1, 0);
            #[cfg(feature = "testing")]
            if (&raw const sift_test_build_gate).read() {
                sift_test_wait(20);
            }
            let preagg = &crate::host::bindings().preagg;
            if (preagg.sift_f2_scoped)(rel) {
                let heap_oid = (*(*rel.cast::<pg::RelationData>()).rd_index).indrelid;
                let heap = pg::table_open(heap_oid, ACCESS_SHARE_LOCK).cast::<HostRel>();
                #[cfg(feature = "testing")]
                {
                    sift_scope_validated += 1;
                }
                wr_log_older_snaps("scope journal validation");
                sift_pg_col::scope::tramps::sift_scope_journals_validate();
                #[cfg(feature = "testing")]
                sift_pg_base::pg::externs::sift_test_phase_wait(SIFT_TEST_PHASE_COL_FILL);
                sift_f2_progress_scopes(&*heap, &*rel);
                *replaced = (preagg.sift_f2_scope_validate)(&*heap, &*rel);
                sift_f2_progress_scopes_done(&*heap, &*rel);
                pg::table_close(heap.cast(), NO_LOCK);
            }
            wr_log_older_snaps("validation");
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` must be valid; `err` valid or null.
pub(crate) unsafe fn f2e_bulk_release(rel: *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: ends vacuum read horizon guard for `rel`.
        unsafe { (crate::host::bindings().crt.sift_horizon_vacuum_read_end)(rel) };
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel`, `heap`, `ctx`, `trace` must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2e_bulk_end(
    rel: *mut HostRel,
    heap: *mut HostRel,
    ctx: *mut c_void,
    trace: *mut c_void,
    replaced: bool,
    custom: bool,
    progress: bool,
    success: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: finishes bulkdelete tail relocation, trace, validation arming, and gate.
        unsafe {
            if success && replaced {
                let store = sift_f2_store_open(rel);
                let horizon = (crate::host::bindings().maint.sift_standby_safe_horizon)(rel.as_ref(), false);
                let hot_cut = sift_f2_hot_cut(sift_f2_rel(rel).cast());
                sift_f2_tail_relocate(&*rel, &*store, horizon, hot_cut);
                let _ = sift_f2_request_tail_if_due(rel);
            }
            sift_f2_trace_end(trace.cast());
            pg::pfree(trace);
            if success && custom {
                sift_pg_table::am::utility::sift_concurrent_validation_arm(heap);
            }
            #[cfg(feature = "testing")]
            if success && !progress {
                sift_pg_base::pg::externs::sift_test_phase_wait(SIFT_F2_GATE_VACUUM_BULK_SETTLED);
            }
            #[cfg(not(feature = "testing"))]
            let _ = progress;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: pops and frees `ctx` unconditionally.
    unsafe {
        (crate::host::bindings().crt.sift_errctx_pop)(ctx.cast());
        pg::pfree(ctx);
    }
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel`, `e`, `out`, `np_out` must be valid; `err` valid or null.
pub unsafe fn sift_f2_pg_mf_read_parts_try(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    out: *mut *mut CPartDesc,
    np_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes outputs before guarded call.
    unsafe {
        *out = ptr::null_mut();
        *np_out = 0;
    }
    let res = guard(|| {
        // SAFETY: reads partition descriptors for `e`.
        unsafe {
            *out = sift_rs_manifest_read_parts_impl(&*rel, &*e.cast(), &mut *np_out).cast();
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel`, `out` must be valid (`lo`, `hi` may be null); `err` valid or null.
pub unsafe fn sift_f2_pg_mf_read_range_try(
    rel: *mut HostRel,
    lo: *const u8,
    hi: *const u8,
    out: *mut CSiftManifestRead,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-initializes `out` before guarded call.
    unsafe { *out = CSiftManifestRead::new_zeroed() };
    let res = guard(|| {
        // SAFETY: reads manifest range `[lo, hi]`.
        unsafe {
            *out = sift_rs_manifest_read_range_impl(
                &*rel,
                lo.cast::<sift_f2_manifest::bounds::BoundBytes>().as_ref(),
                hi.cast::<sift_f2_manifest::bounds::BoundBytes>().as_ref(),
            );
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` and non-null edit arrays must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2_pg_mf_commit_update_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    update: *const CPartDesc,
    expect: *const CPartDesc,
    nupdate: c_int,
    release: *const CExtent,
    nrelease: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: commits manifest update edit for `part_id`.
        unsafe {
            let mut ed = sift_pg_table::types::CSiftManifestEdit::new_zeroed();
            ed.part_id = part_id;
            ed.key_lo = key_lo;
            ed.update_parts = update.cast();
            ed.expect_parts = expect.cast();
            ed.nupdate = nupdate;
            ed.release = release.cast();
            ed.nrelease = nrelease;
            let _ = sift_manifest_commit(rel, &ed);
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` must be valid; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pg_horizon_vac_begin_try(rel: *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: begins horizon vacuum read for `rel`.
        unsafe { (crate::host::bindings().crt.sift_horizon_vacuum_read_begin)(rel) };
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `err` must be valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pg_vac_delay_point_try(err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: calls PostgreSQL's `vacuum_delay_point`.
        unsafe { sift_pg_sys::version::vacuum_delay_point() };
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` and `ver_out` must be valid; `err` valid or null.
pub unsafe fn sift_f2_pg_meta_manifest_version_try(
    rel: *mut HostRel,
    ver_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes `ver_out` to 0 before guarded call.
    unsafe { *ver_out = 0 };
    let res = guard(|| {
        // SAFETY: reads `manifest_version` from `rel`'s metapage.
        unsafe {
            *ver_out = crate::f2::storage::root::rel::meta_ops::sift_col_meta_read(rel).manifest_version;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

pub fn sift_f2_pg_maint_step_budget_spent() -> bool {
    let maint = &crate::host::bindings().maint;
    (maint.sift_maint_step_spent)((maint.sift_f2_step_budget)())
}

/// # Safety
/// `rel`, `rv_out`, `ok_out` must be valid; `err` valid or null.
pub(crate) unsafe fn sift_f2_pg_xform_read_root_try(
    rel: *mut HostRel,
    rv_out: *mut CSiftTransformRootView,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: reads transform root view for `rel`.
        unsafe { *ok_out = sift_transform_read_root(rel, rv_out) };
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rv` must point to a valid `CSiftTransformRootView`.
pub(crate) unsafe fn sift_f2_pg_xform_root_free(rv: *mut CSiftTransformRootView) {
    // SAFETY: frees transform root view resources.
    unsafe { sift_transform_root_free(rv) };
}

#[cfg(feature = "testing")]
const XFORM_VISIT_SPECS: [(&[u8], &[u8]); 4] = [
    (b"col.compact.transform_log", b"resolve_preagg.visits"),
    (b"col.compact.transform_log", b"source_gens.visits"),
    (b"col.compact.transform_log", b"to_scope_log.visits"),
    (b"col.compact.transform_log", b"has_folded.visits"),
];

#[cfg(feature = "testing")]
fn xform_visit_ids() -> &'static [usize; 4] {
    static TABLE: OnceLock<[usize; 4]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let phases = sift_pg_base::pg::bounds::phases();
        let resources = sift_pg_base::pg::bounds::resources();
        let mut out = [usize::MAX; 4];
        for (i, res) in resources.iter().enumerate() {
            let Some(rid) = res.id.get().map(CStr::to_bytes) else { continue };
            let Some(p) = phases.get(res.phase as usize).and_then(|p| p.id.get()).map(CStr::to_bytes) else { continue };
            for (k, &(want_p, want_r)) in XFORM_VISIT_SPECS.iter().enumerate() {
                if p == want_p && rid == want_r {
                    out[k] = i;
                }
            }
        }
        out
    })
}

pub(crate) fn sift_f2_pg_xform_visit(tag: c_int) {
    #[cfg(feature = "testing")]
    if (1..=4).contains(&tag) {
        let id = xform_visit_ids()[(tag - 1) as usize];
        if id < 4096 {
            // SAFETY: single-backend visit counter array.
            unsafe {
                sift_pg_base::pg::bounds::sift_backend_visits[id] =
                    sift_pg_base::pg::bounds::sift_backend_visits[id].wrapping_add(1);
            }
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = tag;
}
