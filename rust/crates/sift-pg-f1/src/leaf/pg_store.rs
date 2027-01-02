//! PostgreSQL leaf helpers for Format 1 maintenance and workers, ported from `postgres/am/table/f1_store.c`.

use crate::consts::{SIFT_COL_FORMAT_PRESENCE, SIFT_COL_UNIT_MAX_ROWS};
use crate::host::{
    sift_depend, sift_drop_object, sift_index_quarantined, sift_maint_worker_options, sift_mem_budget_bytes,
    sift_meta_peek_format_major, sift_quarantine_skips, sift_undepend, sift_vacuum_rewrite_cap, sift_worker_nap,
    sift_worker_register, sift_worker_subject_db, sift_xact_touch,
};
use crate::root::am::sift_col_format_minor;
use crate::root::rowkey::sift_col_track_on;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostMemTracker, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_host::pg_consts::SIFT_SKIP_WRITE;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::guard::run_ffi;
use sift_pg_base::pg::{externs as pg_externs, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::am::index_api::{sift_col_format_major, sift_col_is_index, sift_col_rel};
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_col::am::relation_access::sift_col_options;
use sift_pg_col::host::types::{SiftCPaggSpecC, SiftCWbufHintC};
use sift_pg_col::ks_catalog::sift_keystore_note_drop;
use sift_pg_sys::pg as pg_sys;

use sift_pg_base::c::sift_host_limit_get;

unsafe extern "C" {
    static sift_async_maintenance: bool;
    static sift_maintenance_naptime: c_int;
    static sift_vacuum_rewrite_limit: c_int;
}

pub(crate) const F1_FORMAT_MAJOR: u16 = 1;
const SIFT_WK_COL_ORPHANS: i32 = 6;
pub(crate) const F1_BUDGET_MAINT_MEM: i32 = 2;
const F1_MERGE_MAX_FANIN: i64 = 64;
const SIFT_COL_OPTIONS_DEAD_REWRITE_PCT_OFF: usize = 240;
const F1_META_HIGH_WATER_OFF: usize = 52;
const SIFT_META_MAINT_REQ_AT_OFF: usize = 56;
const SIFT_META_LAST_SHRINK_OFF: usize = 680;
const SIFT_META_SHRINK_BLOCKED_OFF: usize = 698;
const LP_UNUSED: u32 = 0;
const LP_DEAD: u32 = 3;

#[repr(C)]
#[derive(Debug)]
pub struct SiftColF1RelC {
    pub nconn: c_int,
    pub conn_found: [c_int; 8],
    pub policy: *mut sift_abi::handles::SiftCcPolicy,
    pub pagg: SiftCPaggSpecC,
    pub hint: SiftCWbufHintC,
    pub cut: [c_int; 4],
    pub ncut: c_int,
    pub journal_tagatt: u16,
}

const _: () = assert!(size_of::<SiftColF1RelC>() == 3664);

#[inline]
pub unsafe fn sift_col_key_cut_rel(r: *const CSiftColRel) -> bool {
    unsafe {
        if r.is_null() || (*r).f1.is_null() {
            return false;
        }
        let f1 = &*(*r).f1.cast::<SiftColF1RelC>();
        f1.ncut > 0 && sift_col_format_minor.load(Ordering::Relaxed) >= SIFT_COL_FORMAT_PRESENCE as i32
    }
}

pub(crate) unsafe fn check_for_interrupts_status(
    ptr_rel: &HostRel,
    num: i64,
    value: u64,
    offs: *mut u16,
    out_result: &mut u64,
    out_num: &mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(&mut *err, || {
            *out_num = num;
            let heap: pg_sys::Relation = ptr_rel.as_ptr().cast();
            let mut vmbuf: pg_sys::Buffer = *out_num as i32;
            let blk = value as pg_sys::BlockNumber;
            let mut nout = 0usize;
            guard(|| {
                pg_sys::CHECK_FOR_INTERRUPTS();
                let vis = pg_sys::visibilitymap_get_status(heap, blk, &mut vmbuf);
                if (vis & (pg_sys::VISIBILITYMAP_ALL_VISIBLE as u8)) == 0 {
                    let buf = pg_sys::ReadBuffer(heap, blk);
                    let mut dirty = pg_sys::SnapshotData {
                        snapshot_type: pg_sys::SnapshotType::SNAPSHOT_DIRTY,
                        ..pg_sys::SnapshotAnyData
                    };
                    pg_sys::LockBuffer(buf, pg_sys::BufferLockMode::BUFFER_LOCK_SHARE);
                    let page = pg_sys::BufferGetPage(buf);
                    let mx = pg_sys::PageGetMaxOffsetNumber(page);
                    let mut off = pg_sys::FirstOffsetNumber as u16;
                    while off <= mx {
                        let lp = pg_sys::PageGetItemId(page, off);
                        let flags = (*lp).lp_flags();
                        let is_used = flags != LP_UNUSED;
                        let is_normal = flags == pg_sys::LP_NORMAL as u32;
                        let is_dead = flags == LP_DEAD;
                        let is_hot = is_normal && {
                            let hdr = pg_sys::PageGetItem(page, lp).cast::<pg_sys::HeapTupleHeaderData>();
                            ((*hdr).t_infomask2 & pg_sys::HEAP_ONLY_TUPLE) != 0
                        };
                        if !is_used || is_hot {
                            off += 1;
                            continue;
                        }
                        let mut tid = pg_sys::ItemPointerData {
                            ip_blkid: pg_sys::BlockIdData { bi_hi: (blk >> 16) as u16, bi_lo: (blk & 0xffff) as u16 },
                            ip_posid: off,
                        };
                        let mut tup = pg_sys::HeapTupleData::new_zeroed();
                        let mut ad = false;
                        if is_dead
                            || !pg_sys::heap_hot_search_buffer(&mut tid, heap, buf, &mut dirty, &mut tup, &mut ad, true)
                        {
                            sift_pg_base::guard::opt_slice_mut(offs, nout + 1)[nout] = off;
                            nout += 1;
                        }
                        off += 1;
                    }
                    pg_sys::UnlockReleaseBuffer(buf);
                }
            })?;
            *out_num = i64::from(vmbuf);
            *out_result = nout as u64;
            Ok(())
        })
    }
}

pub(crate) unsafe fn maint_relation_get_index_list(
    flag: bool,
    heap: *mut HostRel,
    relid: u64,
    tbls: *mut u32,
    num: i64,
) -> Result<u64, SiftError> {
    unsafe {
        let n = guard(|| {
            let list = if flag {
                pg_sys::RelationGetIndexList(heap.cast())
            } else {
                pg_sys::find_all_inheritors(relid as u32, pg_sys::NoLock as i32, ptr::null_mut())
            };
            let len = pg_sys::list_length(list).max(0) as usize;
            let cap = num.max(0) as usize;
            let count = len.min(cap);
            let elems = sift_pg_base::guard::opt_slice(if count > 0 { (*list).elements } else { ptr::null() }, count);
            for (d, e) in sift_pg_base::guard::opt_slice_mut(tbls, count).iter_mut().zip(elems) {
                *d = e.oid_value;
            }
            count as u64
        })?;
        Ok(n)
    }
}

pub(crate) fn object_address_set(trigger: u64) -> Result<(), SiftError> {
    unsafe {
        guard(|| {
            let obj =
                pg_sys::ObjectAddress { classId: pg_sys::TriggerRelationId, objectId: trigger as u32, objectSubId: 0 };
            sift_drop_object((&raw const obj).cast());
        })?;
        Ok(())
    }
}

pub(crate) fn note_drop(heapoid: u64) -> Result<(), SiftError> {
    guard(|| {
        sift_xact_touch();
        sift_keystore_note_drop(heapoid as u32);
    })?;
    Ok(())
}

pub(crate) fn worker_register(xid: u64) -> Result<u64, SiftError> {
    unsafe {
        let ok = guard(|| {
            let db = sift_worker_subject_db();
            sift_worker_register(SIFT_WK_COL_ORPHANS, db, xid as u32 as usize)
        })?;
        Ok(u64::from(ok))
    }
}

pub(crate) fn worker_nap(nap_ms: i64) -> Result<(), SiftError> {
    guard(|| sift_worker_nap(nap_ms))?;
    Ok(())
}

pub(crate) fn shm_wake(wake_procno: i64) -> Result<(), SiftError> {
    unsafe {
        guard(|| {
            let proc_ptr = (*pg_sys::ProcGlobal).allProcs.offset(wake_procno as isize);
            pg_sys::SetLatch(&raw mut (*proc_ptr).procLatch);
        })?;
        Ok(())
    }
}

pub(crate) fn undepend(value: u64, idx: u64) -> Result<(), SiftError> {
    unsafe {
        guard(|| {
            sift_undepend(
                pg_sys::TriggerRelationId,
                value as u32,
                i32::from(pg_sys::DEPENDENCY_AUTO),
                pg_sys::RelationRelationId,
                idx as u32,
            );
            let trig =
                pg_sys::ObjectAddress { classId: pg_sys::TriggerRelationId, objectId: value as u32, objectSubId: 0 };
            let idxa =
                pg_sys::ObjectAddress { classId: pg_sys::RelationRelationId, objectId: idx as u32, objectSubId: 0 };
            sift_depend((&raw const idxa).cast(), (&raw const trig).cast(), pg_sys::DEPENDENCY_NORMAL);
        })?;
        Ok(())
    }
}

pub(crate) fn report_invariant(value: u64) -> Result<(), SiftError> {
    Err(SiftError::invariant(format!("segment {value} left the directory while its partitions were recorded")))
}

pub(crate) fn trk_naptime_ms() -> u64 {
    unsafe { i64::from(sift_maintenance_naptime) as u64 }
}

pub(crate) fn is_parallel_worker(ptr_rel: &HostRel) -> u64 {
    unsafe {
        let rel = ptr_rel.as_ptr().cast::<pg_sys::RelationData>();
        let ok = sift_async_maintenance
            && pg_sys::IsUnderPostmaster
            && pg_sys::ParallelWorkerNumber < 0
            && !pg_sys::RecoveryInProgress()
            && (*(*rel).rd_rel).relpersistence != pg_sys::RELPERSISTENCE_TEMP as c_char
            && sift_col_track_on(ptr_rel.as_ptr());
        u64::from(ok)
    }
}

pub(crate) fn quarantine_skips(ptr_rel: &HostRel) -> u64 {
    u64::from(unsafe { sift_quarantine_skips(ptr_rel.as_ptr(), SIFT_SKIP_WRITE as u32) })
}

pub(crate) unsafe fn spin_acquire(lock: *mut u8) {
    unsafe { pg_externs::sift_shm_host_spin_lock(lock.cast()) };
}

pub(crate) unsafe fn spin_release(lock: *mut u8) {
    unsafe { pg_externs::sift_shm_host_spin_unlock(lock.cast()) };
}

pub(crate) fn worker_env() -> (u64, i64, i64, bool, bool, bool, bool) {
    unsafe {
        (
            u64::from(pg_sys::MyDatabaseId),
            i64::from(pg_sys::MyProcPid),
            i64::from(pg_sys::MyProcNumber),
            pg_sys::IsUnderPostmaster,
            pg_sys::ParallelWorkerNumber >= 0,
            sift_async_maintenance,
            pg_sys::IsInParallelMode(),
        )
    }
}

pub(crate) fn index_state(ptr_rel: &HostRel) -> (u64, bool, bool, *mut c_char) {
    unsafe {
        let rel_ptr = ptr_rel.as_ptr();
        let idx = rel_ptr.cast::<pg_sys::RelationData>();
        let is_col = sift_col_is_index(rel_ptr);
        let quar = sift_index_quarantined(rel_ptr);
        let f1 = is_col
            && sift_maint_worker_options(rel_ptr)
            && !quar
            && sift_meta_peek_format_major(rel_ptr) == F1_FORMAT_MAJOR;
        let relkind = (*(*idx).rd_rel).relkind;
        let f2 = relkind == pg_sys::RELKIND_INDEX as c_char
            && is_col
            && !quar
            && sift_col_format_major(Some(ptr_rel)) == F1_FORMAT_MAJOR
            && sift_col_track_on(rel_ptr);
        let name = (*(*idx).rd_rel).relname.data.as_mut_ptr();
        (relkind as u8 as u64, f1, f2, name)
    }
}

pub(crate) fn maintenance_settings(
    ptr_rel: Option<&HostRel>,
    num5: i64,
    num6: i64,
) -> (u64, u64, u64, u64, i64, i64, i64, i64, bool, bool) {
    unsafe {
        let v1 = sift_vacuum_rewrite_cap();
        let v2 = sift_host_limit_get(c"merge_fanin".as_ptr(), F1_MERGE_MAX_FANIN) as u64;
        let v3 = sift_host_limit_get(c"unit_rows".as_ptr(), i64::from(SIFT_COL_UNIT_MAX_ROWS)) as u64;
        let n1 = i64::from(sift_vacuum_rewrite_limit);
        let n2 = i64::from(pg_sys::max_wal_size_mb);
        let n3 = i64::from(pg_sys::max_parallel_maintenance_workers);
        let (n4, f1, f2) = if let Some(rel) = ptr_rel {
            let idx = rel.as_ptr();
            let opts = sift_col_options(idx).cast::<u8>();
            let drp = if opts.is_null() {
                0
            } else {
                let b = sift_pg_base::guard::opt_slice(opts, SIFT_COL_OPTIONS_DEAD_REWRITE_PCT_OFF + 4);
                sift_abi::bytes::u32_at(b, SIFT_COL_OPTIONS_DEAD_REWRITE_PCT_OFF) as i32
            };
            let is_col = sift_col_is_index(idx);
            let kcut = if is_col {
                let cr = sift_col_rel(idx).cast::<CSiftColRel>();
                sift_col_key_cut_rel(cr)
            } else {
                false
            };
            (i64::from(drp), is_col, kcut)
        } else {
            (0, false, false)
        };
        let p5 = if num5 > 0 { num5 as i32 } else { 1 };
        let p6 = if num6 > 0 { num6 as i32 } else { 1 };
        let out = sift_mem_budget_bytes(F1_BUDGET_MAINT_MEM, p5, p6) as u64;
        (out, v1, v2, v3, n1, n2, n3, n4, f1, f2)
    }
}

pub(crate) fn maint_requested_at(snap: &HostSnap) -> (u64, u64, u64, i64, i64) {
    unsafe {
        let base = sift_pg_base::guard::opt_slice(ptr::from_ref(snap).cast::<u8>(), SIFT_META_SHRINK_BLOCKED_OFF + 2);
        let high_water = sift_abi::bytes::u32_at(base, F1_META_HIGH_WATER_OFF);
        let shrink_blocked = sift_abi::bytes::u16_at(base, SIFT_META_SHRINK_BLOCKED_OFF);
        let last_shrink = sift_abi::bytes::u64_at(base, SIFT_META_LAST_SHRINK_OFF) as i64;
        let maint_requested_at = sift_abi::bytes::u64_at(base, SIFT_META_MAINT_REQ_AT_OFF) as i64;
        (0, u64::from(high_water), u64::from(shrink_blocked), last_shrink, maint_requested_at)
    }
}

pub(crate) mod raw {
    use super::*;
    pub(crate) unsafe fn check_for_interrupts(
        ptr_rel: &HostRel,
        num: i64,
        value: u64,
        offs: *mut u16,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, (u64, i64)) {
        let (mut out_result, mut out_num) = (0u64, 0i64);
        let status =
            unsafe { check_for_interrupts_status(ptr_rel, num, value, offs, &mut out_result, &mut out_num, err) };
        (status, (out_result, out_num))
    }
}

pub(crate) fn parent(m2: &mut HostMemTracker, m1: &mut HostMemTracker) {
    unsafe {
        (*ptr::from_mut(m2).cast::<CMemTracker>()).parent = ptr::from_mut(m1).cast();
    }
}
