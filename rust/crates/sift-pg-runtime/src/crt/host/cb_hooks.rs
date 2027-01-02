use super::cb_sql::PREV_OA_HOOK;
use super::pg_syms::{
    BTREE_AM_OID, CSiftMaintOptions, DEPENDENCY_NORMAL, OAT_DROP, OAT_POST_ALTER, OAT_POST_CREATE,
    PERFORM_DELETION_CONCURRENTLY, RELATION_RELATION_ID, SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB,
    XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT, XACT_EVENT_PARALLEL_COMMIT, XACT_EVENT_PRE_COMMIT,
    XACT_EVENT_PRE_PREPARE, XACT_EVENT_PREPARE, sift_am_oid_is_derived, sift_async_maintenance, sift_catalog,
    sift_col_alter_check, sift_col_is_index_oid, sift_col_ric_record, sift_col_track_dropping, sift_db_has_extension,
    sift_derived_allows_async_refresh, sift_derived_options_async_refresh, sift_keystore_follow_owner,
    sift_lane_alter_refuse, sift_list_lookup_reset, sift_maint_rel_vacuum_begin, sift_maint_rel_vacuum_end,
    sift_maint_table,
};
use super::worker_par;
use super::{io_meta, pg};
use crate::abi::pg_types::{CDependEdge, CObjectAccessDrop};
use crate::bm25::entry::misc_api::index_analyzer_config;
use crate::crt::dispatch::{sift_xact_keep_for_statement, sift_xact_touch};
use crate::f1::ks::rel::sift_drop_stats;
use crate::f1::store::entry::sift_store_meta_peek;
use crate::shm::manifest_epoch::{manifest_invalidate, sift_shm_manifest_drop_rel};
use crate::table::am::router::sift_tbl_dropping;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::FIRST_NORMAL_XID;
use sift_host::SiftError;
use sift_host::sift_abi_types::CSiftCatalog;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::types::LockMode;
use sift_pg_base::pg::{guard, xact};
use sift_pg_f2_storage::manifest::fsm::rt_sweep;
use sift_pg_sys::pg::{CommandCounterIncrement, IndexGetRelation, LogAccessExclusiveLock};
use sift_shm::RelFileLocator;
enum Oids {
    /// The indexes of a table.
    Indexes(u32),
    /// The relations that this transaction changed.
    Changed,
    /// The indexes of a table that this transaction retired.
    Retired { heap: u32, xid: u32 },
}
fn list(wanted: Oids) -> Result<Vec<u32>, SiftError> {
    match wanted {
        Oids::Indexes(table) => {
            let heap = super::open_relation(table, LockMode::NO_LOCK)?;
            pg::sift_crt_pg_index_list(&heap)
        }
        Oids::Changed => pg::sift_crt_pg_invalidations(),
        Oids::Retired { heap, xid } => pg::sift_crt_pg_retired_indexes(heap, xid),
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
pub(crate) extern "C" fn index_retire_xact(ev: c_int, _arg: *mut c_void) {
    if ev != XACT_EVENT_PRE_COMMIT {
        return;
    }
    unsafe {
        pg_global::result(|| {
            let xid = sift_pg_sys::pg::GetTopFullTransactionIdIfAny().value as u32;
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
/// The files that the commit deletes, in a database that can have some of ours.
fn files_of_commit() -> Result<Vec<CRelFileLocator>, SiftError> {
    let mut files = xact::files_to_delete(true)?;
    if !files.is_empty() && !guard(sift_db_has_extension)? {
        files.clear();
    }
    Ok(files)
}
fn locator(file: &CRelFileLocator) -> RelFileLocator {
    RelFileLocator { spc_oid: file.spc_oid, db_oid: file.db_oid, rel_number: file.rel_number }
}
fn at_transaction_event(event: c_int) -> Result<(), SiftError> {
    match event {
        XACT_EVENT_PRE_COMMIT | XACT_EVENT_PRE_PREPARE => {
            let files = files_of_commit()?;
            for file in &files {
                sift_shm_manifest_drop_rel(&locator(file))?;
            }
            if event == XACT_EVENT_PRE_COMMIT {
                rt_sweep::files_to_delete(&files)?;
            }
        }
        XACT_EVENT_COMMIT | XACT_EVENT_PREPARE | XACT_EVENT_PARALLEL_COMMIT => {
            if event == XACT_EVENT_COMMIT {
                rt_sweep::files_deleted();
            }
            worker_par::sift_crt_ops_xact_files_end(false)?;
        }
        XACT_EVENT_ABORT | XACT_EVENT_PARALLEL_ABORT => {
            for file in &xact::files_to_delete(false)? {
                manifest_invalidate(&locator(file))?;
            }
            worker_par::sift_crt_ops_xact_files_end(true)?;
        }
        _ => {}
    }
    Ok(())
}
pub(crate) extern "C" fn forget_del_files(event: c_int, _arg: *mut c_void) {
    // SAFETY: PostgreSQL calls this, and no Rust frame is above it.
    unsafe { pg_global::result(|| at_transaction_event(event)) };
}
pub(crate) extern "C" fn forget_sub_files(ev: c_int, sub: u32, parent: u32, _arg: *mut c_void) {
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
    use sift_pg_sys::pg as sys_pg;
    Ok(guard(|| unsafe {
        let tup = sys_pg::SearchSysCache1(sys_pg::SysCacheIdentifier::RELOID, relid as usize);
        if tup.is_null() {
            return None;
        }
        let f = &*sys_pg::GETSTRUCT::<sys_pg::FormData_pg_class>(tup);
        let (am, kind, temp) = (f.relam, f.relkind as u8, f.relpersistence as u8 == b't');
        let mut is_null = true;
        let opts = if with_options {
            let d = sys_pg::SysCacheGetAttr(
                sys_pg::SysCacheIdentifier::RELOID,
                tup,
                sys_pg::Anum_pg_class_reloptions,
                &raw mut is_null,
            );
            if is_null {
                ptr::null_mut()
            } else {
                sys_pg::pg_detoast_datum_copy(ptr::with_exposed_provenance_mut(d)).cast()
            }
        } else {
            ptr::null_mut()
        };
        sys_pg::ReleaseSysCache(tup);
        Some(ClassRow { am, kind, temp, options: opts })
    })?)
}
pub(crate) unsafe extern "C" fn object_access(
    access: c_int,
    class_id: u32,
    object_id: u32,
    sub_id: c_int,
    arg: *mut c_void,
) {
    unsafe {
        super::cache_prog::sift_r3_host_phase_visit(28);
        let previous = PREV_OA_HOOK.with(Cell::get);
        let known = matches!(access, OAT_POST_CREATE | OAT_DROP | OAT_POST_ALTER)
            && class_id == RELATION_RELATION_ID
            && sub_id == 0;
        // The server calls this for every function a statement runs: no error guard for those.
        if !known && previous.is_none() {
            return;
        }
        pg_global::result(|| {
            if let Some(previous) = previous {
                guard(|| previous(access, class_id, object_id, sub_id, arg))?;
            }
            if !known || !guard(|| sift_db_has_extension())? {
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
                    if let Some(table) = guard(|| sift_maint_table())? {
                        table.purge_rel(crate::maint::my_db_id(), object_id, None);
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
fn index_altered(relid: u32, before: &ClassRow, cat: &CSiftCatalog) -> Result<(), SiftError> {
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
        let open = super::open_relation(relid, LockMode::NO_LOCK)?;
        let index = open.as_ptr();
        let (mut am, mut old, mut new) = (0u64, ptr::null_mut(), ptr::null_mut());
        let enabled = pg::sift_crt_pg_index_options(index, before.options, &mut old, &mut new, &mut am)? != 0;
        let am = am as u32;
        let derived = guard(|| sift_am_oid_is_derived(am))?;
        let refreshes = !derived || sift_derived_options_async_refresh(new.cast());
        let refreshed = !derived || sift_derived_options_async_refresh(old.cast());
        let allowed = !derived || guard(|| sift_derived_allows_async_refresh(sift_pg_base::pg::held(index)))?;
        let was_enabled = old.cast::<CSiftMaintOptions>().as_ref().is_none_or(|options| options.enabled && refreshed);
        if am == cat.col_am {
            guard(|| sift_col_alter_check(&*index, before.options as usize))?;
        } else if am == cat.preagg_am {
            guard(|| sift_list_lookup_reset(index, before.options as u64))?;
        } else if am == cat.am {
            let (wanted, mut stored, mut flags) = (index_analyzer_config(&open)?.hash, 0u32, 0u32);
            guard(|| {
                if sift_store_meta_peek(index.cast(), &mut stored, &mut flags) && stored != wanted {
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
            guard(|| io_meta::sift_meta_restart_maintenance(sift_pg_base::pg::held(index), am == cat.col_am))?;
        }
        Ok(())
    }
}
pub(crate) fn index_retire_begin() {
    sift_xact_keep_for_statement(Some(index_retire_xact));
}
