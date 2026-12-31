use super::cb_sql::PREV_OA_HOOK;
use super::pg_syms::{
    BTREE_AM_OID, CSiftAnalyzerConfig, CSiftMaintOptions, DEPENDENCY_NORMAL, NO_LOCK, OAT_DROP, OAT_POST_ALTER,
    OAT_POST_CREATE, PERFORM_DELETION_CONCURRENTLY, RELATION_RELATION_ID, SUBXACT_EVENT_ABORT_SUB,
    SUBXACT_EVENT_COMMIT_SUB, XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT,
    XACT_EVENT_PARALLEL_COMMIT, XACT_EVENT_PRE_COMMIT, XACT_EVENT_PRE_PREPARE, XACT_EVENT_PREPARE, pfree,
    relation_close, sift_am_oid_is_derived, sift_async_maintenance, sift_catalog, sift_col_alter_check,
    sift_col_is_index_oid, sift_col_ric_record, sift_col_track_dropping, sift_db_has_extension,
    sift_derived_allows_async_refresh, sift_derived_options_async_refresh, sift_keystore_follow_owner,
    sift_lane_alter_refuse, sift_list_lookup_reset, sift_maint_rel_vacuum_begin, sift_maint_rel_vacuum_end,
    sift_maint_table, smgrGetPendingDeletes,
};
use super::worker_par;
use super::{io_meta, pg};
use crate::abi::pg_types::{CDependEdge, CObjectAccessDrop};
use crate::crt::dispatch::{sift_xact_keep_for_statement, sift_xact_touch};
use crate::f1::ks::rel::sift_drop_stats;
use crate::f1::store::entry::sift_store_meta_peek;
use crate::shm::maint::claim::sift_maint_rel_purge;
use crate::shm::manifest_epoch::{manifest_invalidate, sift_shm_manifest_drop_rel};
use crate::table::am::router::sift_tbl_dropping;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostRel;
use sift_abi::pg::FIRST_NORMAL_XID;
use sift_host::SiftError;
use sift_host::sift_abi_types::CSiftCatalog;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg::{CommandCounterIncrement, IndexGetRelation, LogAccessExclusiveLock};
enum Oids {
    /// The indexes of a table.
    Indexes(u32),
    /// The relations that this transaction changed.
    Changed,
    /// The indexes of a table that this transaction retired.
    Retired { heap: u32, xid: u32 },
}
fn list(wanted: Oids) -> Result<Vec<u32>, SiftError> {
    let mut oids = ptr::null_mut();
    unsafe {
        let count = match wanted {
            Oids::Indexes(table) => {
                let heap: *mut HostRel = super::open_relation(table, NO_LOCK)?.cast();
                let count = pg::sift_crt_pg_index_list(heap, &mut oids)?;
                guard(|| relation_close(heap, NO_LOCK))?;
                count
            }
            Oids::Changed => pg::sift_crt_pg_invalidations(&mut oids)?,
            Oids::Retired { heap, xid } => pg::sift_crt_pg_retired_indexes(heap, xid, &mut oids)?,
        };
        let listed = sift_pg_base::guard::opt_slice(oids, count as usize).to_vec();
        if !oids.is_null() {
            guard(|| pfree(oids.cast()))?;
        }
        Ok(listed)
    }
}
fn access_method(relid: u32) -> Result<u32, SiftError> {
    Ok(guard(|| crate::crt::host::leaf::queries::relid_relam(relid))?)
}
fn has_index_am(heapoid: u32, am: u32) -> Result<bool, SiftError> {
    for id in list(Oids::Indexes(heapoid))? {
        if access_method(id)? == am {
            return Ok(true);
        }
    }
    Ok(false)
}
fn has_col_deps(target: u32) -> Result<bool, SiftError> {
    let mut scan = [0u64; 4];
    let mut edge = CDependEdge { rel: 0, rel_subid: 0, other_subid: 0, deptype: 0 };
    let mut found = false;
    unsafe {
        let at = scan.as_mut_ptr().cast();
        pg::sift_crt_pg_depend_begin(at, RELATION_RELATION_ID.into(), target.into(), 1)?;
        while !found && pg::sift_crt_pg_depend_next(at, (&raw mut edge).cast())? != 0 {
            found =
                edge.deptype == DEPENDENCY_NORMAL && edge.rel_subid == 0 && guard(|| sift_col_is_index_oid(edge.rel))?;
        }
        pg::sift_crt_pg_depend_end(at)?;
    }
    Ok(found)
}
fn btree_col_deps(heapoid: u32, ixoid: u32) -> Result<bool, SiftError> {
    if has_col_deps(heapoid)? || has_col_deps(ixoid)? {
        return Ok(true);
    }
    for id in list(Oids::Indexes(heapoid))? {
        if access_method(id)? == BTREE_AM_OID && has_col_deps(id)? {
            return Ok(true);
        }
    }
    Ok(false)
}
/// Whether a query on a standby can still read storage of ours through this retired index.
fn serves_stored_data(heap: u32, index: u32, cat: &CSiftCatalog) -> Result<bool, SiftError> {
    let am = access_method(index)?;
    Ok(am == cat.col_am
        || am == cat.am
        || access_method(heap)? == cat.tbl_am
        || (am == BTREE_AM_OID && btree_col_deps(heap, index)?)
        || has_index_am(heap, cat.col_am)?
        || has_index_am(heap, cat.am)?)
}
/// Before a commit: a table whose index this transaction retired gets a lock record, so that standbys cancel
/// the queries that still use the index.
pub(crate) unsafe extern "C" fn index_retire_xact(ev: c_int, _arg: *mut c_void) {
    if ev != XACT_EVENT_PRE_COMMIT {
        return;
    }
    unsafe {
        pg_global::result(|| {
            let xid = super::pg_syms::GetTopFullTransactionIdIfAny() as u32;
            if xid < FIRST_NORMAL_XID || !guard(|| sift_db_has_extension())? {
                return Ok(());
            }
            let mut heaps = list(Oids::Changed)?;
            if heaps.is_empty() {
                return Ok(());
            }
            heaps.sort_unstable();
            heaps.dedup();
            let cat = &*guard(|| sift_catalog())?;
            for heap in heaps {
                for index in list(Oids::Retired { heap, xid })? {
                    if serves_stored_data(heap, index, cat)? {
                        guard(|| LogAccessExclusiveLock(super::pg_syms::MyDatabaseId, heap))?;
                        break;
                    }
                }
            }
            Ok(())
        })
    };
}
pub(crate) unsafe extern "C" fn forget_del_files(ev: c_int, _arg: *mut c_void) {
    // SAFETY: PostgreSQL calls this function at the end of a transaction.
    unsafe { pg_global::result(|| forget_files(ev)) };
}
fn forget_files(ev: c_int) -> Result<(), SiftError> {
    unsafe {
        if ev == XACT_EVENT_PRE_COMMIT || ev == XACT_EVENT_PRE_PREPARE {
            let mut files = ptr::null_mut();
            let n = smgrGetPendingDeletes(true, &mut files);
            if n == 0 {
                return Ok(());
            }
            if sift_db_has_extension() && !files.is_null() {
                for i in 0..(n as usize) {
                    sift_shm_manifest_drop_rel(&*files.add(i).cast())?;
                }
            }
            if !files.is_null() {
                pfree(files.cast());
            }
            return Ok(());
        }
        if matches!(ev, XACT_EVENT_COMMIT | XACT_EVENT_PREPARE | XACT_EVENT_PARALLEL_COMMIT) {
            return worker_par::sift_crt_ops_xact_files_end(false);
        }
        if ev != XACT_EVENT_ABORT && ev != XACT_EVENT_PARALLEL_ABORT {
            return Ok(());
        }
        let mut files = ptr::null_mut();
        let n = smgrGetPendingDeletes(false, &mut files);
        if n > 0 && !files.is_null() {
            for i in 0..(n as usize) {
                manifest_invalidate(&*files.add(i).cast())?;
            }
            pfree(files.cast());
        }
        worker_par::sift_crt_ops_xact_files_end(true)
    }
}
pub(crate) unsafe extern "C" fn forget_sub_files(ev: c_int, sub: u32, parent: u32, _arg: *mut c_void) {
    if matches!(ev, SUBXACT_EVENT_COMMIT_SUB | SUBXACT_EVENT_ABORT_SUB) {
        let forget = || worker_par::sift_crt_ops_subxact_files(ev == SUBXACT_EVENT_ABORT_SUB, sub, parent);
        // SAFETY: PostgreSQL calls this function at the end of a subtransaction.
        unsafe { pg_global::result(forget) };
    }
}
struct ClassRow {
    am: u32,
    kind: u8,
    temp: bool,
    options: *mut u8,
}
/// The row of a relation in pg_class, as this command sees it; none when it is gone.
fn class_row(relid: u32, with_options: bool) -> Result<Option<ClassRow>, SiftError> {
    let mut options = ptr::null_mut();
    let (mut am, mut kinds) = (0u64, 0u64);
    let found =
        unsafe { pg::sift_crt_pg_class_info(relid.into(), with_options.into(), &mut options, &mut am, &mut kinds)? };
    let [kind, persistence, ..] = kinds.to_le_bytes();
    let row = ClassRow { am: am as u32, kind, temp: persistence == b't', options: options.cast() };
    Ok((found != 0).then_some(row))
}
pub(crate) unsafe extern "C" fn object_access(
    access: c_int,
    class_id: u32,
    object_id: u32,
    sub_id: c_int,
    arg: *mut c_void,
) {
    unsafe {
        pg_global::result(|| {
            super::cache_prog::sift_r3_host_phase_visit(28);
            if let Some(previous) = PREV_OA_HOOK.with(Cell::get) {
                guard(|| previous(access, class_id, object_id, sub_id, arg))?;
            }
            let known = matches!(access, OAT_POST_CREATE | OAT_DROP | OAT_POST_ALTER);
            if !known || class_id != RELATION_RELATION_ID || sub_id != 0 || !guard(|| sift_db_has_extension())? {
                return Ok(());
            }
            let cat = &*guard(|| sift_catalog())?;
            if access == OAT_POST_CREATE {
                guard(|| sift_col_ric_record(object_id, cat.col_am))?;
                return Ok(());
            }
            let Some(row) = class_row(object_id, access == OAT_POST_ALTER)? else {
                return Ok(());
            };
            let table = row.kind == b'r' || row.kind == b'm';
            let ours = row.kind == b'i'
                && (row.am == cat.col_am || row.am == cat.am || guard(|| sift_am_oid_is_derived(row.am))?);
            let stored = ours || (table && row.am == cat.tbl_am);
            if stored {
                sift_xact_touch();
            }
            if access == OAT_DROP {
                if ours && row.am == cat.col_am {
                    let concurrent = (*arg.cast::<CObjectAccessDrop>()).dropflags & PERFORM_DELETION_CONCURRENTLY != 0;
                    sift_drop_stats.owners.fetch_add(1, Ordering::Relaxed);
                    guard(|| sift_col_track_dropping(object_id, IndexGetRelation(object_id, false), concurrent))?;
                }
                if stored {
                    let maintenance = guard(|| sift_maint_table())?;
                    if !maintenance.is_null() {
                        guard(|| sift_maint_rel_purge(maintenance, super::pg_syms::MyDatabaseId, object_id))?;
                    }
                    if table {
                        guard(|| sift_tbl_dropping(object_id, row.temp))?;
                    }
                }
                return Ok(());
            }
            if table && has_index_am(object_id, cat.col_am)? {
                guard(|| sift_keystore_follow_owner(object_id))?;
            }
            if ours { index_altered(object_id, &row, cat) } else { Ok(()) }
        })
    };
}
/// After ALTER INDEX: checks changed options, and stops or restarts the maintenance they turn off or on.
unsafe fn index_altered(relid: u32, before: &ClassRow, cat: &CSiftCatalog) -> Result<(), SiftError> {
    unsafe {
        guard(|| CommandCounterIncrement())?;
        let Some(after) = class_row(relid, true)? else {
            return Ok(());
        };
        let bytes = |options: *mut u8| {
            let words: *const u32 = options.cast();
            words.as_ref().map(|header| sift_pg_base::guard::opt_slice(options, (header >> 2) as usize))
        };
        if bytes(before.options) == bytes(after.options) {
            return Ok(());
        }
        let index: *mut HostRel = super::open_relation(relid, NO_LOCK)?.cast();
        let (mut am, mut old, mut new) = (0u64, ptr::null_mut(), ptr::null_mut());
        let enabled = pg::sift_crt_pg_index_options(index, before.options, &mut old, &mut new, &mut am)? != 0;
        let am = am as u32;
        let derived = guard(|| sift_am_oid_is_derived(am))?;
        let refreshes = !derived || sift_derived_options_async_refresh(new.cast());
        let refreshed = !derived || sift_derived_options_async_refresh(old.cast());
        let allowed = !derived || guard(|| sift_derived_allows_async_refresh(index))?;
        let was_enabled = old.cast::<CSiftMaintOptions>().as_ref().is_none_or(|options| options.enabled && refreshed);
        if am == cat.col_am {
            guard(|| sift_col_alter_check(&*index, before.options as usize))?;
        } else if am == cat.preagg_am {
            guard(|| sift_list_lookup_reset(index, before.options as u64))?;
        } else if am == cat.am {
            let mut config = core::mem::MaybeUninit::<CSiftAnalyzerConfig>::zeroed();
            pg::sift_crt_pg_analyzer_config(index, config.as_mut_ptr().cast())?;
            let (wanted, mut stored, mut flags) = ((*config.as_ptr()).hash, 0u32, 0u32);
            guard(|| {
                if sift_store_meta_peek(index, &mut stored, &mut flags) && stored != wanted {
                    sift_lane_alter_refuse(index, c"analyzer options".as_ptr());
                }
            })?;
        }
        if !enabled || !allowed || (refreshed && !refreshes) {
            guard(|| {
                if sift_maint_rel_vacuum_begin(relid, true) {
                    sift_maint_rel_vacuum_end(relid, true, true);
                }
            })?;
        } else if !was_enabled && sift_async_maintenance {
            guard(|| io_meta::sift_meta_restart_maintenance(index, am == cat.col_am))?;
        }
        guard(|| relation_close(index, NO_LOCK))?;
        Ok(())
    }
}
pub(crate) fn index_retire_begin() {
    sift_xact_keep_for_statement(Some(index_retire_xact));
}
