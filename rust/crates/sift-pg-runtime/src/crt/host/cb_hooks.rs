//! Object access, index retirement, and pending-delete xact hooks for `crt`.

use super::pg;
use crate::f1::ks::rel::sift_drop_stats;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::pg_syms::{
    ACCESS_SHARE_LOCK, BTREE_AM_OID, CSiftAnalyzerConfig, CSiftMaintOptions,
    CommandCounterIncrement, DEPENDENCY_NORMAL, INDEX_RELATION_ID, IndexGetRelation,
    IsTransactionState, LogAccessExclusiveLock, NO_LOCK, OAT_DROP, OAT_POST_ALTER, OAT_POST_CREATE,
    PERFORM_DELETION_CONCURRENTLY, RELATION_RELATION_ID, SUBXACT_EVENT_ABORT_SUB,
    SUBXACT_EVENT_COMMIT_SUB, XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT,
    XACT_EVENT_PARALLEL_COMMIT, XACT_EVENT_PRE_COMMIT, XACT_EVENT_PRE_PREPARE, XACT_EVENT_PREPARE,
    get_rel_relkind, pfree, relation_close, sift_am_oid_is_derived, sift_async_maintenance,
    sift_catalog, sift_col_alter_check, sift_col_is_index_oid, sift_col_ric_record,
    sift_col_track_dropping, sift_db_has_extension, sift_derived_allows_async_refresh,
    sift_derived_options_async_refresh, sift_keystore_follow_owner, sift_lane_alter_refuse,
    sift_list_lookup_reset, sift_maint_rel_vacuum_begin, sift_maint_rel_vacuum_end,
    sift_maint_table, smgrGetPendingDeletes, table_close,
};
use super::{io_meta, misc_host, worker_par};
use crate::crt::dispatch::{sift_xact_keep_for_statement, sift_xact_touch};
use crate::f1::store::store_entry::sift_store_meta_peek;
use crate::shm::maint_claim::sift_maint_rel_purge;
use crate::shm::shm_manifest_epoch::{sift_shm_manifest_drop_rel, sift_shm_manifest_invalidate};
use crate::table::am::router::sift_tbl_dropping;

use super::cb_sql::PREV_OA_HOOK;
use crate::abi::pg_types::CDependEdge;
use crate::abi::pg_types::CObjectAccessDrop;

unsafe fn scan_index_oids(heapoid: u32, mut pred: impl FnMut(u32) -> bool) -> bool {
    let mut eb = SiftErrBuf::default();
    // SAFETY: opens heap with `NoLock`, fetches its index OIDs, evaluates `pred`, closes.
    unsafe {
        let Ok(h) = super::open_relation(heapoid, NO_LOCK, &mut eb) else {
            return false;
        };
        if h.is_null() {
            return false;
        }
        let mut la_ret: u64 = 0;
        let mut la_p0: *mut c_void = h;
        let n = if pg::sift_crt_pg_index_list(la_p0, &mut la_p0, &mut la_ret, &mut eb)
            == SiftStatus::Ok
        {
            la_ret as usize
        } else {
            0
        };
        let mut found = false;
        if n > 0 && !la_p0.is_null() {
            for &id in core::slice::from_raw_parts(la_p0.cast::<u32>(), n) {
                if pred(id) {
                    found = true;
                    break;
                }
            }
            pfree(la_p0);
        }
        relation_close(h.cast(), NO_LOCK);
        found
    }
}

unsafe fn has_index_am(heapoid: u32, am: u32) -> bool {
    // SAFETY: checks whether any index of `heapoid` has access method `am`.
    unsafe { scan_index_oids(heapoid, |id| super::leaf_queries::relid_relam(id) == am) }
}

unsafe fn has_col_deps(target: u32) -> bool {
    let mut sc = [0u64; 4];
    let mut e = CDependEdge {
        rel: 0,
        rel_subid: 0,
        other_subid: 0,
        deptype: 0,
    };
    let mut found = false;
    // SAFETY: scans `pg_depend` for normal whole-relation dependents that are `sift_col` indexes.
    unsafe {
        misc_host::sift_depend_scan_begin(
            sc.as_mut_ptr().cast(),
            RELATION_RELATION_ID,
            target,
            true,
        );
        while !found
            && misc_host::sift_depend_scan_next(sc.as_mut_ptr().cast(), (&raw mut e).cast())
        {
            found =
                e.deptype == DEPENDENCY_NORMAL && e.rel_subid == 0 && sift_col_is_index_oid(e.rel);
        }
        misc_host::sift_depend_scan_end(sc.as_mut_ptr().cast());
    }
    found
}

unsafe fn btree_col_deps(heapoid: u32, ixoid: u32) -> bool {
    // SAFETY: checks direct deps on heap/index and any btree indexes of heap.
    unsafe {
        has_col_deps(heapoid)
            || has_col_deps(ixoid)
            || scan_index_oids(heapoid, |id| {
                super::leaf_queries::relid_relam(id) == BTREE_AM_OID && has_col_deps(id)
            })
    }
}

pub(crate) unsafe extern "C" fn index_retire_xact(ev: c_int, _arg: *mut c_void) {
    // SAFETY: replicates `core_worker_par_ext.c:index_retire_xact` in Rust using leaf primitives.
    unsafe {
        let fxid = super::pg_syms::GetTopFullTransactionIdIfAny();
        let xid = (fxid & 0xFFFF_FFFF) as u32;
        if ev != XACT_EVENT_PRE_COMMIT || xid < 3 || !sift_db_has_extension() {
            return;
        }
        let mut eb = SiftErrBuf::default();
        let mut ia_p0: *mut c_void = core::ptr::null_mut();
        let mut ia_ret: u64 = 0;
        if pg::sift_crt_pg_invalidations(&mut ia_p0, &mut ia_ret, &mut eb) != SiftStatus::Ok
            || ia_ret == 0
            || ia_p0.is_null()
        {
            return;
        }
        let raw_oids = core::slice::from_raw_parts(ia_p0.cast::<u32>(), ia_ret as usize);
        let mut heaps = std::vec::Vec::new();
        for &o in raw_oids {
            if !heaps.contains(&o) {
                heaps.push(o);
            }
        }
        pfree(ia_p0);
        if heaps.is_empty() {
            return;
        }
        let cat = &*sift_catalog();
        let Ok(idxs) = super::open_table(INDEX_RELATION_ID, ACCESS_SHARE_LOCK, &mut eb) else {
            return;
        };
        if idxs.is_null() {
            return;
        }
        let mut buf = [0u64; 128];
        for h in heaps {
            let mut sa_ret: u64 = 0;
            let n = if pg::sift_crt_pg_scan_indexes(
                idxs,
                buf.as_mut_ptr().cast(),
                u64::from(h),
                64,
                &mut sa_ret,
                &mut eb,
            ) == SiftStatus::Ok
            {
                sa_ret as usize
            } else {
                0
            };
            let mut found = false;
            for k in 0..n {
                let ix_oid = (buf[k * 2] & 0xFFFF_FFFF) as u32;
                let indislive = (buf[k * 2] >> 32) != 0;
                let xmin = buf[k * 2 + 1] as u32;
                let am = super::leaf_queries::relid_relam(ix_oid);
                if !indislive
                    && xmin == xid
                    && (am == cat.col_am
                        || am == cat.am
                        || super::leaf_queries::relid_relam(h) == cat.tbl_am
                        || (am == BTREE_AM_OID && btree_col_deps(h, ix_oid))
                        || has_index_am(h, cat.col_am)
                        || has_index_am(h, cat.am))
                {
                    found = true;
                    break;
                }
            }
            if found {
                LogAccessExclusiveLock(super::pg_syms::MyDatabaseId, h);
            }
        }
        table_close(idxs.cast(), ACCESS_SHARE_LOCK);
    }
}

pub(crate) unsafe extern "C" fn forget_del_files(ev: c_int, _arg: *mut c_void) {
    // SAFETY: drops or invalidates SHM manifest entries for pending SMGR deletes.
    unsafe {
        if ev == XACT_EVENT_PRE_COMMIT || ev == XACT_EVENT_PRE_PREPARE {
            let mut files: *mut CRelFileLocator = ptr::null_mut();
            let n = smgrGetPendingDeletes(true, &mut files);
            if n == 0 {
                return;
            }
            if sift_db_has_extension() && !files.is_null() {
                for i in 0..(n as usize) {
                    sift_shm_manifest_drop_rel(files.add(i).cast());
                }
            }
            if !files.is_null() {
                pfree(files.cast());
            }
            return;
        }
        if matches!(
            ev,
            XACT_EVENT_COMMIT | XACT_EVENT_PREPARE | XACT_EVENT_PARALLEL_COMMIT
        ) {
            worker_par::sift_crt_ops_xact_files_end(false);
            return;
        }
        if ev != XACT_EVENT_ABORT && ev != XACT_EVENT_PARALLEL_ABORT {
            return;
        }
        let mut files: *mut CRelFileLocator = ptr::null_mut();
        let n = smgrGetPendingDeletes(false, &mut files);
        if n > 0 && !files.is_null() {
            for i in 0..(n as usize) {
                sift_shm_manifest_invalidate(files.add(i).cast());
            }
            pfree(files.cast());
        }
        worker_par::sift_crt_ops_xact_files_end(true);
    }
}

pub(crate) unsafe extern "C" fn forget_sub_files(
    ev: c_int,
    sub: u32,
    parent: u32,
    _arg: *mut c_void,
) {
    if ev == SUBXACT_EVENT_COMMIT_SUB {
        worker_par::sift_crt_ops_subxact_files(false, sub, parent);
    } else if ev == SUBXACT_EVENT_ABORT_SUB {
        worker_par::sift_crt_ops_subxact_files(true, sub, parent);
    }
}

pub(crate) unsafe extern "C" fn object_access(
    access: c_int,
    class_id: u32,
    object_id: u32,
    sub_id: c_int,
    arg: *mut c_void,
) {
    // SAFETY: mirrors `core_worker_par_ext.c:object_access` in Rust.
    unsafe {
        super::cache_prog::sift_r3_host_phase_visit(28);
        if let Some(f) = PREV_OA_HOOK.with(Cell::get) {
            f(access, class_id, object_id, sub_id, arg);
        }
        if access == OAT_POST_CREATE
            && class_id == RELATION_RELATION_ID
            && sub_id == 0
            && sift_db_has_extension()
        {
            sift_col_ric_record(object_id, (*sift_catalog()).col_am);
        }
        if (access != OAT_DROP && access != OAT_POST_ALTER)
            || class_id != RELATION_RELATION_ID
            || sub_id != 0
            || !sift_db_has_extension()
        {
            return;
        }
        let cat = &*sift_catalog();
        let mut eb = SiftErrBuf::default();
        let mut la_p0: *mut c_void = core::ptr::null_mut();
        let mut la_ret: u64 = 0;
        let mut la_u1: u64 = 0;
        let mut la_u2: u64 = 0;
        let la_u3: u64 = u64::from(access == OAT_POST_ALTER);
        if pg::sift_crt_pg_class_info(
            u64::from(object_id),
            la_u3,
            &mut la_p0,
            &mut la_u1,
            &mut la_u2,
            &mut la_ret,
            &mut eb,
        ) != SiftStatus::Ok
            || la_ret == 0
        {
            return;
        }
        let relam = la_u1 as u32;
        let rk = (la_u2 & 0xFF) as u8;
        let pers = ((la_u2 >> 8) & 0xFF) as u8;
        let table = rk == b'r' || rk == b'm';
        let temp = pers == b't';
        let is_index = rk == b'i';
        let col = is_index && relam == cat.col_am;
        let preagg = is_index && relam == cat.preagg_am;
        let ours = is_index && (col || relam == cat.am || sift_am_oid_is_derived(relam));
        let stored = ours || (table && relam == cat.tbl_am);
        let before = if ours && access == OAT_POST_ALTER {
            la_p0
        } else {
            ptr::null_mut()
        };
        if stored {
            sift_xact_touch();
        }
        if access == OAT_DROP {
            if col {
                let d = &*arg.cast::<CObjectAccessDrop>();
                sift_drop_stats.owners.fetch_add(1, Ordering::Relaxed);
                sift_col_track_dropping(
                    object_id,
                    IndexGetRelation(object_id, false),
                    (d.dropflags & PERFORM_DELETION_CONCURRENTLY) != 0,
                );
            }
            if stored {
                let m = sift_maint_table();
                if !m.is_null() {
                    sift_maint_rel_purge(m, super::pg_syms::MyDatabaseId, object_id);
                }
            }
            if table && stored {
                sift_tbl_dropping(object_id, temp);
            }
            return;
        }
        if table && has_index_am(object_id, cat.col_am) {
            sift_keystore_follow_owner(object_id);
        }
        if !ours {
            return;
        }
        CommandCounterIncrement();
        let mut la2_p0: *mut c_void = core::ptr::null_mut();
        let mut la2_ret: u64 = 0;
        let mut la2_u1: u64 = 0;
        let mut la2_u2: u64 = 0;
        if pg::sift_crt_pg_class_info(
            u64::from(object_id),
            1,
            &mut la2_p0,
            &mut la2_u1,
            &mut la2_u2,
            &mut la2_ret,
            &mut eb,
        ) != SiftStatus::Ok
            || la2_ret == 0
        {
            return;
        }
        let after = la2_p0;
        let same = if before.is_null() || after.is_null() {
            before == after
        } else {
            let vb = (*before.cast::<u32>() >> 2) as usize;
            let va = (*after.cast::<u32>() >> 2) as usize;
            vb == va
                && core::slice::from_raw_parts(before.cast::<u8>(), vb)
                    == core::slice::from_raw_parts(after.cast::<u8>(), va)
        };
        if same {
            return;
        }
        let mut oa_ret: u64 = 0;
        if pg::sift_crt_pg_open_relation(
            u64::from(object_id),
            i64::from(NO_LOCK),
            &mut oa_ret,
            &mut eb,
        ) != SiftStatus::Ok
            || oa_ret == 0
        {
            return;
        }
        let idx = oa_ret as usize as *mut c_void;
        let mut ma_u0: u64 = 0;
        let mut ma_ret: u64 = 0;
        let mut ma_p1: *mut c_void = core::ptr::null_mut();
        let mut ma_p2: *mut c_void = before;
        let enabled = pg::sift_crt_pg_index_options(
            idx,
            ma_p2,
            &mut ma_p1,
            &mut ma_p2,
            &mut ma_u0,
            &mut ma_ret,
            &mut eb,
        ) == SiftStatus::Ok
            && ma_ret != 0;
        let old = ma_p1;
        let rd_opts = ma_p2;
        let idx_am = ma_u0 as u32;
        let derived = sift_am_oid_is_derived(idx_am);
        let ar = !derived || sift_derived_options_async_refresh(rd_opts);
        let war = !derived || sift_derived_options_async_refresh(old);
        let dis = !enabled
            || (derived && (!sift_derived_allows_async_refresh(idx.cast()) || (war && !ar)));
        let old_enabled = !old.is_null() && (*old.cast::<CSiftMaintOptions>()).enabled;
        let wdis = !old.is_null() && (!old_enabled || !war);
        if col {
            sift_col_alter_check(idx.cast(), before as usize);
        } else if preagg {
            sift_list_lookup_reset(idx.cast(), before as u64);
        } else if idx_am == cat.am {
            let mut cfg = core::mem::MaybeUninit::<CSiftAnalyzerConfig>::zeroed();

            let _ = pg::sift_crt_pg_analyzer_config(idx, cfg.as_mut_ptr().cast(), &mut eb);
            let cfg_hash = (*cfg.as_ptr()).hash;
            let mut h = 0u32;
            let mut fl = 0u32;
            if sift_store_meta_peek(idx.cast(), &mut h, &mut fl) && h != cfg_hash {
                sift_lane_alter_refuse(idx.cast(), c"analyzer options".as_ptr());
            }
        }
        if dis {
            if sift_maint_rel_vacuum_begin(object_id, true) {
                sift_maint_rel_vacuum_end(object_id, true, true);
            }
        } else if wdis && sift_async_maintenance {
            io_meta::sift_meta_restart_maintenance(idx.cast(), col);
        }
        relation_close(idx.cast(), NO_LOCK);
    }
}

pub(crate) unsafe fn index_retire_begin() {
    // SAFETY: registers `index_retire_xact` for the current statement.
    sift_xact_keep_for_statement(Some(index_retire_xact));
    let _ = (IsTransactionState, get_rel_relkind);
}
