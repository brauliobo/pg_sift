//! Direct Rust implementations of PostgreSQL runtime helpers formerly in
//! `postgres/rt/standby.c` and `postgres/rt/inval.c`.

use super::ne_u32;
use crate::crt::{
    entry::{CSiftMaintOptions, sift_maintenance_wal_rate},
    host::pg_syms::CSiftOwnerSql,
    xid_cache::fxid_from_allowable_at,
};
use core::{
    ffi::{c_char, c_int},
    mem::MaybeUninit,
    ptr,
};
use sift_abi::xid::xid_precedes;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::{
    abi::consts_shared::{SIFT_PART_CHANGE, SIFT_PART_FLUSH},
    pg::{dlist, externs, guard},
    sys,
};
use sift_pg_sys::pg::{self, LWLockMode, SysCacheIdentifier};

#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_test_cut_with_standby: bool;
    static sift_test_dsm_fail: *const c_char;
}

#[cfg(feature = "testing")]
#[inline]
pub(crate) fn test_dsm_fail_has(tag: &[u8]) -> bool {
    // SAFETY: reads backend-local GUC string pointer.
    unsafe {
        !sift_test_dsm_fail.is_null()
            && sift_pg_base::cstr::cstr_bytes(sift_test_dsm_fail).windows(tag.len()).any(|w| w == tag)
    }
}

pub(crate) fn sift_crt_pg_lock_held() -> bool {
    // SAFETY: called on the backend thread while MyProc and its lock lists are live.
    unsafe {
        if pg::InterruptHoldoffCount > 0 {
            return true;
        }
        let (l, my_proc, excl, mut held) = (sys::pg_layout(), pg::MyProc, 1i32 << pg::ExclusiveLock, false);
        let lk_len = (l.proclock_holdmask + 4).max(l.proclock_mylock + core::mem::size_of::<*const u8>());
        let tag_len = l.lock_tag + core::mem::size_of::<pg::LOCKTAG>();
        for i in 0..(l.num_lock_partitions as usize) {
            dlist::for_each(&raw const (*my_proc).myProcLocks[i], |node| {
                if !held {
                    let lk = opt_slice(node.cast::<u8>().byte_sub(l.proclock_proclink), lk_len);
                    let mask = ne_u32(lk, l.proclock_holdmask) as i32;
                    let mylock = lk[l.proclock_mylock..].as_ptr().cast::<*const u8>().read_unaligned();
                    let tg = &*opt_slice(mylock, tag_len)[l.lock_tag..].as_ptr().cast::<pg::LOCKTAG>();
                    let f4 = i32::from(tg.locktag_field4);
                    held = mask != 0
                        && i32::from(tg.locktag_type) == pg::LOCKTAG_ADVISORY
                        && (f4 == SIFT_PART_CHANGE || (f4 == SIFT_PART_FLUSH && (mask & excl) != 0));
                }
            });
            if held {
                return true;
            }
        }
        false
    }
}

pub(crate) fn sift_crt_pg_standby_xmin() -> u64 {
    // SAFETY: reads PostgreSQL shared memory under the server's LWLocks and spinlocks.
    unsafe {
        #[cfg(feature = "testing")]
        if sift_test_cut_with_standby {
            return 0;
        }
        let (l, mut oldest) = (sys::pg_layout(), 0u32);
        let lwlocks =
            opt_slice_mut(pg::MainLWLockArray, pg::REPLICATION_SLOT_CONTROL_LOCK_IDX.max(pg::PROC_ARRAY_LOCK_IDX) + 1);
        let (slot_ctl, nslots) = (pg::ReplicationSlotCtl, pg::max_replication_slots);
        if !slot_ctl.is_null() && nslots > 0 {
            let ctl_bytes =
                opt_slice_mut(slot_ctl.cast::<u8>(), l.replslotctl_slots + nslots as usize * l.size_replicationslot);
            let lock = &raw mut lwlocks[pg::REPLICATION_SLOT_CONTROL_LOCK_IDX].lock;
            pg::LWLockAcquire(lock, LWLockMode::LW_SHARED);
            for s in ctl_bytes[l.replslotctl_slots..].chunks_exact_mut(l.size_replicationslot) {
                if s[l.replslot_in_use] == 0 || ne_u32(s, l.replslot_data_database) != 0 {
                    continue;
                }
                let mutex = s[l.replslot_mutex..].as_mut_ptr().cast();
                externs::sift_shm_host_spin_lock(mutex);
                let (eff, dx) = (ne_u32(s, l.replslot_effective_xmin), ne_u32(s, l.replslot_data_xmin));
                externs::sift_shm_host_spin_unlock(mutex);
                let xm = if eff != 0 { eff } else { dx };
                if xm != 0 && (oldest == 0 || xid_precedes(xm, oldest)) {
                    oldest = xm;
                }
            }
            pg::LWLockRelease(lock);
        }
        let (wal_ctl, nsenders) = (pg::WalSndCtl, pg::max_wal_senders);
        if !wal_ctl.is_null() && nsenders > 0 {
            let ctl_bytes = opt_slice_mut(
                wal_ctl.cast::<u8>(),
                l.walsndctl_walsnds + nsenders as usize * core::mem::size_of::<pg::WalSnd>(),
            );
            let walsnds =
                opt_slice_mut(ctl_bytes[l.walsndctl_walsnds..].as_mut_ptr().cast::<pg::WalSnd>(), nsenders as usize);
            let proc_lock = &raw mut lwlocks[pg::PROC_ARRAY_LOCK_IDX].lock;
            for w in walsnds {
                externs::sift_shm_host_spin_lock(&raw mut w.mutex);
                let active = crate::maint::pace_crash::sift_standby_sender_active(ptr::from_mut(w).cast());
                let (pid, ap, rc) = (if active { w.pid } else { 0 }, w.apply, w.write.max(w.flush));
                externs::sift_shm_host_spin_unlock(&raw mut w.mutex);
                if pid == 0 || (ap == 0 && rc != 0) {
                    continue;
                }
                pg::LWLockAcquire(proc_lock, LWLockMode::LW_SHARED);
                let pr = pg::BackendPidGetProcWithLock(pid);
                if !pr.is_null() && (*pr).xmin != 0 && (oldest == 0 || xid_precedes((*pr).xmin, oldest)) {
                    oldest = (*pr).xmin;
                }
                pg::LWLockRelease(proc_lock);
            }
        }
        if oldest != 0 { fxid_from_allowable_at(pg::ReadNextFullTransactionId().value, oldest) } else { 0 }
    }
}

pub(crate) fn sift_crt_pg_owner_sql(q: &CSiftOwnerSql, rel: u32) -> Result<(), SiftError> {
    let (mut uid, mut sec, mut sec_set, mut nest, mut pushed, mut spi) = (0u32, 0 as c_int, false, None, false, false);
    // SAFETY: runs SPI as the relation owner under an error guard; cleanup reverses state unconditionally.
    unsafe {
        let run_res = guard(|| {
            let tup = pg::SearchSysCache1(SysCacheIdentifier::RELOID, rel as usize);
            if tup.is_null() {
                return 1u8;
            }
            let owner = (*pg::GETSTRUCT::<pg::FormData_pg_class>(tup)).relowner;
            pg::ReleaseSysCache(tup);
            pg::GetUserIdAndSecContext(&raw mut uid, &raw mut sec);
            pg::SetUserIdAndSecContext(
                owner,
                sec | pg::SECURITY_LOCAL_USERID_CHANGE | pg::SECURITY_RESTRICTED_OPERATION,
            );
            sec_set = true;
            nest = Some(pg::NewGUCNestLevel());
            pg::RestrictSearchPath();
            if !pg::ActiveSnapshotSet() {
                pg::PushActiveSnapshot(pg::GetTransactionSnapshot());
                pushed = true;
            }
            pg::SPI_connect();
            spi = true;
            let (ty, val) = (q.types.cast_mut(), q.values.cast_mut());
            if pg::SPI_execute_with_args(q.sql, q.nargs, ty, val, q.nulls, q.read_only, q.limit) != q.expect {
                return 2u8;
            }
            if let Some(rows) = q.rows {
                rows(q.out);
            }
            0u8
        });
        let cleanup_res = guard(|| {
            if spi {
                pg::SPI_finish();
            }
            if pushed {
                pg::PopActiveSnapshot();
            }
            if let Some(n) = nest {
                pg::AtEOXact_GUC(false, n);
            }
            if sec_set {
                pg::SetUserIdAndSecContext(uid, sec);
            }
        });
        match (run_res, cleanup_res) {
            (Ok(0), Ok(())) => Ok(()),
            (Ok(_), Err(err)) | (Err(err), _) => Err(err.into()),
            (Ok(1), Ok(())) => Err(SiftError::invariant(format!("cache lookup failed for relation {rel}"))),
            (Ok(_), Ok(())) => {
                let sql = sift_pg_base::cstr::cstr_lossy(q.sql);
                Err(SiftError::invariant(format!("sift: could not run a statement as the owner of a relation: {sql}")))
            }
        }
    }
}

pub(crate) fn sift_crt_pg_invalidations() -> Result<Vec<u32>, SiftError> {
    let mut out = Vec::new();
    // SAFETY: reads and frees the server-allocated invalidation message array under a guard.
    guard(|| unsafe {
        let (mut ms, mut init_f) = (ptr::null_mut(), false);
        let nm = pg::xactGetCommittedInvalidationMessages(&raw mut ms, &raw mut init_f);
        if nm > 0 && !ms.is_null() {
            let l = sys::pg_layout();
            let (rc_id, db) = (l.sharedinvalrelcache_id as i8, pg::MyDatabaseId);
            let msgs = sift_pg_base::guard::opt_slice(ms.cast::<u8>(), nm as usize * l.size_sharedinvalidationmessage);
            for msg in msgs.chunks_exact(l.size_sharedinvalidationmessage) {
                if (msg[l.sinval_id] as i8) == rc_id && ne_u32(msg, l.sinval_rc_dbid) == db {
                    let rel_id = ne_u32(msg, l.sinval_rc_relid);
                    if rel_id != 0 {
                        out.push(rel_id);
                    }
                }
            }
        }
        if !ms.is_null() {
            pg::pfree(ms.cast());
        }
    })?;
    Ok(out)
}

pub(crate) fn sift_crt_pg_retired_indexes(heap: u32, xid: u32) -> Result<Vec<u32>, SiftError> {
    let mut out = Vec::new();
    // SAFETY: scans pg_index under AccessShareLock and SnapshotSelf inside an error guard.
    guard(|| unsafe {
        let rel = pg::table_open(pg::IndexRelationId, pg::AccessShareLock);
        let mut key = MaybeUninit::<pg::ScanKeyData>::uninit();
        let eq = pg::BTEqualStrategyNumber as u16;
        pg::ScanKeyInit(key.as_mut_ptr(), pg::Anum_pg_index_indrelid, eq, pg::F_OIDEQ, heap as usize);
        let snap = &raw mut pg::SnapshotSelfData;
        let sc = pg::systable_beginscan(rel, pg::IndexIndrelidIndexId, true, snap, 1, key.as_mut_ptr());
        let mut t = pg::systable_getnext(sc);
        while !t.is_null() {
            let ix = &*pg::GETSTRUCT::<pg::FormData_pg_index>(t);
            if !ix.indislive && pg::HeapTupleHeaderGetXmin((*t).t_data) == xid {
                out.push(ix.indexrelid);
            }
            t = pg::systable_getnext(sc);
        }
        pg::systable_endscan(sc);
        pg::table_close(rel, pg::AccessShareLock);
    })?;
    Ok(out)
}

pub(crate) fn sift_crt_pg_start_tx() -> Result<(), SiftError> {
    // SAFETY: starts a backend transaction command and pushes a transaction snapshot.
    let fail = guard(|| unsafe {
        pg::SetCurrentStatementStartTimestamp();
        pg::StartTransactionCommand();
        pg::PushActiveSnapshot(pg::GetTransactionSnapshot());
        #[cfg(feature = "testing")]
        {
            test_dsm_fail_has(b"maint_rescan")
        }
        #[cfg(not(feature = "testing"))]
        false
    })?;
    if fail {
        return Err(crate::crt::host::pg_err(
            pg::ERRCODE_DISK_FULL as u32,
            "sift test: the rescan of the database fails (maint_rescan)",
            None,
            None,
        ));
    }
    Ok(())
}

pub(crate) fn sift_crt_pg_pace_enter(relid: u32) -> Result<bool, SiftError> {
    // SAFETY: inspects relation visibility, opens relation with AccessShareLock, and enters foreground pacing.
    Ok(guard(|| unsafe {
        if !crate::crt::host::sql_inspect::sift_may_inspect_rel(relid) {
            return false;
        }
        let (mut rel_rate, rel) = (-1 as c_int, pg::try_relation_open(relid, pg::AccessShareLock));
        if !rel.is_null() {
            if (*(*rel).rd_rel).relkind == b'i' as c_char && !(*rel).rd_options.is_null() {
                rel_rate = (*(*rel).rd_options.cast::<CSiftMaintOptions>()).wal_rate;
            }
            pg::relation_close(rel, pg::AccessShareLock);
        }
        let eff = if rel_rate < 0 { sift_maintenance_wal_rate } else { rel_rate };
        eff > 0 && crate::maint::pace_crash::sift_f2_pace_fg_enter(eff, if rel_rate > 0 { relid } else { 0 })
    })?)
}

pub(crate) fn sift_crt_pg_prevent_write(what: &core::ffi::CStr) -> Result<(), SiftError> {
    // SAFETY: `what` is a valid NUL-terminated command name.
    Ok(guard(|| unsafe {
        pg::PreventCommandIfReadOnly(what.as_ptr());
        pg::PreventCommandDuringRecovery(what.as_ptr());
    })?)
}

pub(crate) fn sift_crt_pg_rel_info(oid: u32) -> Option<(u8, bool, u32, bool, core::ptr::NonNull<pg::RelationData>)> {
    // SAFETY: looks up relation in relcache; caller closes the returned relation.
    unsafe {
        let rel = core::ptr::NonNull::new(pg::RelationIdGetRelation(oid))?;
        let r = &*(*rel.as_ptr()).rd_rel;
        Some((r.relkind as u8, r.relhassubclass, r.relam, r.relhasindex, rel))
    }
}

#[cfg(feature = "testing")]
pub(crate) fn sift_crt_pg_postwal_fault() -> Result<(), SiftError> {
    if test_dsm_fail_has(b"manifest_drop_snap") {
        return Err(crate::crt::host::pg_err(
            pg::ERRCODE_INSUFFICIENT_RESOURCES as u32,
            "sift test: the snapshot of the slot cannot be dropped (manifest_drop_snap)",
            None,
            None,
        ));
    }
    Ok(())
}

pub(crate) fn sift_crt_pg_index_list(rel: &sift_abi::HostRel) -> Result<Vec<u32>, SiftError> {
    let mut out = Vec::new();
    // SAFETY: `rel` is an open relation; `RelationGetIndexList` returns a PG list of Oids.
    guard(|| unsafe {
        let ix = pg::RelationGetIndexList(rel.as_ptr().cast());
        let n = pg::list_length(ix);
        for j in 0..(n.max(0) as usize) {
            out.push((*pg::list_nth_cell(ix, j)).oid_value);
        }
        pg::list_free(ix);
    })?;
    Ok(out)
}

pub(crate) fn sift_crt_pg_log(msg: &core::ffi::CStr, detail: Option<&core::ffi::CStr>, hint: Option<&core::ffi::CStr>) {
    // SAFETY: called on the backend thread with valid NUL-terminated C strings.
    unsafe {
        if pg::errstart(pg::LOG, ptr::null()) {
            let _ = pg::errmsg_internal(c"%s".as_ptr(), msg.as_ptr());
            if let Some(d) = detail {
                let _ = pg::errdetail(c"%s".as_ptr(), d.as_ptr());
            }
            if let Some(h) = hint {
                let _ = pg::errhint(c"%s".as_ptr(), h.as_ptr());
            }
            pg::errfinish(ptr::null(), 0, ptr::null());
        }
    }
}

pub(crate) fn sift_crt_pg_read_buffer(
    index: &sift_abi::HostRel,
    block: u32,
    timed: bool,
) -> Result<(i32, u64), SiftError> {
    let start = timed.then(std::time::Instant::now);
    let buf = guard(|| unsafe {
        pg::ReadBufferExtended(
            index.as_ptr().cast(),
            pg::ForkNumber::MAIN_FORKNUM,
            block,
            pg::ReadBufferMode::RBM_NORMAL,
            crate::crt::host::memory_transactions::sift_r3_host_maint_ring(),
        )
    })?;
    Ok((buf, start.map_or(0, |s| s.elapsed().as_micros() as u64)))
}

#[repr(C)]
pub(crate) struct CDependScan {
    catalog: pg::Relation,
    scan: pg::SysScanDesc,
    dependents: bool,
}

impl CDependScan {
    pub(crate) const fn empty() -> Self {
        Self { catalog: ptr::null_mut(), scan: ptr::null_mut(), dependents: false }
    }
}

macro_rules! guarded {
    ({ $($body:tt)* }) => {
        guard(|| unsafe { $($body)* })
    };
}

pub(crate) fn sift_crt_pg_depend_begin(
    s: &mut CDependScan,
    classid: u32,
    objid: u32,
    dep: bool,
) -> Result<(), SiftError> {
    Ok(guarded!({
        s.dependents = dep;
        s.catalog = pg::table_open(pg::DependRelationId, pg::AccessShareLock);
        let mut k = [MaybeUninit::<pg::ScanKeyData>::uninit(); 2];
        let (a0, a1, idx) = if dep {
            (pg::Anum_pg_depend_refclassid, pg::Anum_pg_depend_refobjid, pg::DependReferenceIndexId)
        } else {
            (pg::Anum_pg_depend_classid, pg::Anum_pg_depend_objid, pg::DependDependerIndexId)
        };
        let eq = pg::BTEqualStrategyNumber as u16;
        pg::ScanKeyInit(k[0].as_mut_ptr(), a0, eq, pg::F_OIDEQ, classid as usize);
        pg::ScanKeyInit(k[1].as_mut_ptr(), a1, eq, pg::F_OIDEQ, objid as usize);
        s.scan = pg::systable_beginscan(s.catalog, idx, true, ptr::null_mut(), 2, k[0].as_mut_ptr());
    })?)
}

pub(crate) fn sift_crt_pg_depend_next(
    s: &mut CDependScan,
    e: &mut crate::abi::pg_types::CDependEdge,
) -> Result<bool, SiftError> {
    Ok(guarded!({
        loop {
            let t = pg::systable_getnext(s.scan);
            if t.is_null() {
                return false;
            }
            let d = &*pg::GETSTRUCT::<pg::FormData_pg_depend>(t);
            let cls = if s.dependents { d.classid } else { d.refclassid };
            if cls == pg::RelationRelationId {
                *e = if s.dependents {
                    crate::abi::pg_types::CDependEdge {
                        rel: d.objid,
                        rel_subid: d.objsubid,
                        other_subid: d.refobjsubid,
                        deptype: d.deptype,
                    }
                } else {
                    crate::abi::pg_types::CDependEdge {
                        rel: d.refobjid,
                        rel_subid: d.refobjsubid,
                        other_subid: d.objsubid,
                        deptype: d.deptype,
                    }
                };
                return true;
            }
        }
    })?)
}

pub(crate) fn sift_crt_pg_depend_end(s: &mut CDependScan) -> Result<(), SiftError> {
    Ok(guarded!({
        pg::systable_endscan(s.scan);
        pg::table_close(s.catalog, pg::AccessShareLock);
    })?)
}

pub(crate) fn sift_crt_pg_quote_ident(rel: &sift_abi::HostRel) -> Result<core::ptr::NonNull<c_char>, SiftError> {
    Ok(guarded!({
        let r = rel.as_ptr().cast::<pg::RelationData>();
        let ns = if crate::crt::errctx_extlock::sift_extension_any_held() {
            ptr::null()
        } else {
            pg::get_namespace_name((*(*r).rd_rel).relnamespace)
        };
        core::ptr::NonNull::new_unchecked(pg::quote_qualified_identifier(ns, pg::RelationGetRelationName(r)))
    })?)
}
