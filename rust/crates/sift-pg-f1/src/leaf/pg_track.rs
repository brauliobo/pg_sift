use crate::host;
use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::ffi::{CItemPointerData, CSiftColDef};
use sift_abi::handles::{OrphanShm, SiftCPaggSpec, SiftCcPolicy, TrackTriggerC};
use sift_abi::{HostCallInfo, HostMemCtx, HostRel, HostSlot, PgBitmapset, SiftErrBuf, SiftStatus};
use sift_col_api::format::SIFT_CONN_MAX_CONNECTIONS;
use sift_col_api::types_f1_wire_types::SIFT_COL_CUT_MAX;
use sift_f1_store::track_transaction_hooks_records::{ORPHAN_SHM_SLOTS, OrphanShmC};
use sift_host::SiftError;
use sift_pg_base::pg::{CallArgs, McxtOps};
use sift_pg_base::sys as pg_sys;
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_col::am::tramps::CChainRootsPrefix;
use sift_pg_sys::pg;

#[repr(C)]
struct SiftColF1RelC {
    nconn: c_int,
    conn_found: [c_int; SIFT_CONN_MAX_CONNECTIONS],
    policy: *mut SiftCcPolicy,
    pagg: crate::pagg::types::SiftCPaggSpecC,
    hint: crate::wbuf::SiftCWbufHintC,
    cut: [c_int; SIFT_COL_CUT_MAX],
    ncut: c_int,
    journal_tagatt: u16,
}

unsafe extern "C" {
    fn GetSysCacheHashValue(cache_id: c_int, key1: usize, key2: usize, key3: usize, key4: usize) -> u32;
    fn RelationGetPartitionKey(rel: *mut pg::RelationData) -> *mut pg::PartitionKeyData;
    fn RelationGetPartitionDesc(rel: *mut pg::RelationData, omit_detached: bool) -> *mut pg::PartitionDescData;
    fn sift_host_oid_scan_begin(
        relid: u32,
        idxid: u32,
        attnum: i16,
        key_oid: u32,
        cat_out: *mut *mut pg::RelationData,
    ) -> *mut pg::SysScanDescData;
    #[cfg(feature = "testing")]
    fn get_call_result_type(
        fcinfo: *mut pg::FunctionCallInfoBaseData,
        result_type_id: *mut u32,
        result_tupdesc: *mut pg::TupleDesc,
    ) -> c_int;
    #[cfg(feature = "testing")]
    fn HeapTupleHeaderGetDatum(tuple: *mut pg::HeapTupleHeaderData) -> usize;
    #[cfg(feature = "testing")]
    static sift_test_no_supersede: bool;
    #[cfg(feature = "testing")]
    static sift_test_col_record_partitions: bool;
    #[cfg(feature = "testing")]
    static sift_test_col_net: bool;
}

#[repr(C)]
struct HotRootsBuf {
    rel: u32,
    relnumber: u32,
    blk: u32,
    cid: u32,
    roots_read: bool,
    _pad: u8,
    roots: [u16; 292],
}

thread_local! {
    static ORPHAN_SHM_PTR: Cell<*mut OrphanShmC> = const { Cell::new(ptr::null_mut()) };
    static ORPHAN_SHM_UNAVAIL: Cell<bool> = const { Cell::new(false) };
    static ORPHAN_OWNS_SLOT: Cell<bool> = const { Cell::new(false) };
    static MY_SLOT_IDX: Cell<c_int> = const { Cell::new(-1) };
    static WORKER_CX: Cell<*mut HostMemCtx> = const { Cell::new(ptr::null_mut()) };
    static ROWMEMO_HOT: UnsafeCell<HotRootsBuf> = const {
        UnsafeCell::new(HotRootsBuf {
            rel: 0,
            relnumber: 0,
            blk: 0,
            cid: 0,
            roots_read: false,
            _pad: 0,
            roots: [0; 292],
        })
    };
}

unsafe extern "C" fn orphan_shm_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: `ptr` points to a newly allocated `OrphanShmC` DSM segment.
    unsafe {
        let bytes: *mut u8 = ptr.cast();
        sift_pg_base::guard::opt_slice_mut(bytes, size_of::<OrphanShmC>()).fill(0);
    }
}

fn orphan_shm_ptr() -> *mut OrphanShmC {
    if ORPHAN_SHM_PTR.get().is_null() && !ORPHAN_SHM_UNAVAIL.get() {
        // SAFETY: maps or creates the shared memory segment for orphan tracking.
        let p = unsafe { host::sift_dsm_try(c"sift_col_orphans_1".as_ptr(), size_of::<OrphanShmC>(), orphan_shm_init) }
            .cast::<OrphanShmC>();
        ORPHAN_SHM_PTR.set(p);
        ORPHAN_SHM_UNAVAIL.set(p.is_null());
    }
    ORPHAN_SHM_PTR.get()
}

unsafe extern "C" fn orphan_worker_exit(_code: c_int, _arg: usize) {
    let shm = orphan_shm_ptr();
    let idx = MY_SLOT_IDX.get();
    if shm.is_null() || !ORPHAN_OWNS_SLOT.get() || idx < 0 || (idx as usize) >= ORPHAN_SHM_SLOTS {
        return;
    }
    // SAFETY: `shm` is mapped and `idx` is in bounds; acquires/releases spinlock via atomic TAS.
    unsafe {
        let lock = &*(&raw mut (*shm).lock).cast::<core::sync::atomic::AtomicU8>();
        while lock.swap(1, Ordering::Acquire) != 0 {
            core::hint::spin_loop();
        }
        let slot = &mut (*shm).slots[idx as usize];
        if slot.db == pg::MyDatabaseId && slot.worker_pid == pg::MyProcPid {
            slot.worker_pid = 0;
            slot.procno = 0;
            slot.state = 0;
        }
        lock.store(0, Ordering::Release);
    }
    ORPHAN_OWNS_SLOT.set(false);
    MY_SLOT_IDX.set(-1);
}

unsafe extern "C" fn gone_xact_cb(ev: c_int, _arg: *mut c_void) {
    // SAFETY: called from PostgreSQL transaction callback.
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_pg_base::guard::call_host(|eb| crate::track::drop::sift_rs_col_track_gone_xact(ev, Some(eb)))
        });
    }
}

unsafe extern "C" fn rowmemo_reset_cb(ev: c_int, _arg: *mut c_void) {
    // XACT_EVENT_COMMIT = 0, XACT_EVENT_ABORT = 2, XACT_EVENT_PREPARE = 3
    if ev == 0 || ev == 2 || ev == 3 {
        ROWMEMO_HOT.with(|cell| {
            // SAFETY: backend-local single-threaded reset on transaction end.
            unsafe { (*cell.get()).roots_read = false };
        });
    }
}

unsafe extern "C" fn rowmemo_inval_cb(_arg: usize, cid: c_int, h: u32) {
    crate::track::rows::sift_rs_col_rows_memo_inval(cid == pg::SysCacheIdentifier::INDEXRELID.0 as c_int, h);
}

fn col_key_cut(r: &CSiftColRel) -> bool {
    if r.f1.is_null() {
        return false;
    }
    // SAFETY: `r.f1` points to a valid `SiftColF1RelC`.
    let ncut = unsafe { (*r.f1.cast::<SiftColF1RelC>()).ncut };
    ncut > 0
        && sift_pg_col::settings::sift_col_format_minor.load(Ordering::Relaxed)
            >= i32::from(crate::abi::bm::SIFT_COL_FORMAT_PRESENCE)
}

fn col_int_cut_leaf(r: &CSiftColRel) -> c_int {
    if !col_key_cut(r) || r.schema.is_null() {
        return -1;
    }
    // SAFETY: `r.f1` and `r.schema` are live; `cut[0]` is a valid column index.
    unsafe {
        let c0 = (*r.f1.cast::<SiftColF1RelC>()).cut[0];
        let schema = &*r.schema.cast::<crate::table::col::api::SiftColSchema>();
        let def = &schema.cols()[c0 as usize];
        if def.parent < 0 && def.kind == sift_abi::col::SIFT_COLK_SCALAR && def.store == sift_abi::col::SIFT_COLS_INT {
            c0
        } else {
            -1
        }
    }
}

unsafe fn update_may_move_rows(rel: *mut pg::RelationData, updated: *const pg::Bitmapset) -> bool {
    // SAFETY: `rel` is an open table relation and `updated` is a valid PG Bitmapset.
    unsafe {
        if (*(*rel).rd_rel).relkind != b'p' as c_char {
            return false;
        }
        let key = RelationGetPartitionKey(rel);
        for i in 0..((*key).partnatts as usize) {
            let attno = c_int::from(*(*key).partattrs.add(i));
            if attno == 0 || pg::bms_is_member(attno + 7, updated) {
                return true;
            }
        }
        let desc = RelationGetPartitionDesc(rel, true);
        for i in 0..((*desc).nparts as usize) {
            if !*(*desc).is_leaf.add(i) {
                return true;
            }
        }
        false
    }
}

pub(crate) fn relation_info(ptr: &HostRel, old_rel: &HostRel) -> Result<(i64, *mut CSiftColDef, bool, i64), SiftError> {
    // SAFETY: `ptr` and `old_rel` are open PostgreSQL relations.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let r = &*sift_pg_col::am::index_api::sift_col_rel(ptr.as_ptr()).cast::<CSiftColRel>();
            let cl = col_int_cut_leaf(r);
            if cl >= 0 {
                let schema = &*r.schema.cast::<crate::table::col::api::SiftColSchema>();
                let d = schema.cols().as_ptr().add(cl as usize);
                let is_name = *r.name.add((*d).attno as usize);
                let old_att = crate::root::rowkey::sift_col_index_attno_in(ptr, c_int::from((*d).attno), old_rel);
                (i64::from(cl), d.cast_mut().cast(), is_name, i64::from(old_att))
            } else {
                (i64::from(cl), ptr::null_mut(), false, 0)
            }
        })
    }
}

pub(crate) fn track_info(ptr: &HostRel, heap: &HostRel) -> Result<u64, SiftError> {
    // SAFETY: `ptr` is an open index and `heap` is its open heap relation.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let r = &*sift_pg_col::am::index_api::sift_col_rel(ptr.as_ptr()).cast::<CSiftColRel>();
            let key: i16 = if r.rowkey {
                let rd_index = (*ptr.as_ptr().cast::<pg::RelationData>()).rd_index;
                *(*rd_index).indkey.values.as_ptr().add((r.rowkey_attno - 1) as usize)
            } else {
                0
            };
            let ok = key == 0
                || (crate::root::rowkey::sift_col_row_key_notnull(heap, key)
                    && crate::root::rowkey::sift_col_row_key_unique(heap, key) != 0);
            u64::from(ok)
        })
    }
}

pub(crate) fn slot_getsomeattrs(
    slot: &HostSlot,
    upto: i64,
    cut_att: i64,
    cut_def: Option<&CSiftColDef>,
    cut_name: bool,
) -> Result<(bool, i64), SiftError> {
    // SAFETY: `slot` is a live TupleTableSlot and `cut_def` is an optional valid column def.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let sl = slot.as_ptr().cast::<pg::TupleTableSlot>();
            let mut nl = false;
            pg::slot_getsomeattrs(sl, (upto as c_int).max(cut_att as c_int));
            let key = pg::slot_getattr(sl, cut_att as c_int, &mut nl);
            let mut n = 0i64;
            if !nl && let Some(def) = cut_def {
                let mut v = crate::table::col::dict::SiftColValueC::default();
                host::sift_col_datum_values(ptr::from_ref(def).cast(), key, cut_name, (&raw mut v).cast());
                n = v.v as i64;
            }
            (nl, n)
        })
    }
}

pub(crate) fn track_hash(idx: u64) -> Result<(u64, u64, u64), SiftError> {
    // SAFETY: reads syscache hash values and index liveness.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            host::sift_xact_touch();
            let v1 = u64::from(GetSysCacheHashValue(pg::SysCacheIdentifier::RELOID.0 as c_int, idx as usize, 0, 0, 0));
            let v2 =
                u64::from(GetSysCacheHashValue(pg::SysCacheIdentifier::INDEXRELID.0 as c_int, idx as usize, 0, 0, 0));
            let live = u64::from(sift_pg_col::am::connection_api::sift_col_track_index_live(idx as u32));
            (live, v1, v2)
        })
    }
}

pub(crate) fn item_pointer_set(
    ptr: &HostRel,
    tg_rel: &HostRel,
    hot: bool,
    blk: u64,
    off: u64,
    trig_is_heap_only: bool,
    tg_tuple: Option<&pg::HeapTupleData>,
) -> Result<u64, SiftError> {
    // SAFETY: `ptr` and `tg_rel` are open relations; `tg_tuple` is the trigger tuple.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            if !hot {
                let mut tid = CItemPointerData {
                    bi_hi: ((blk as u32) >> 16) as u16,
                    bi_lo: (blk as u32) as u16,
                    ip_posid: off as u16,
                };
                #[cfg(feature = "testing")]
                let chase_root =
                    trig_is_heap_only && !sift_pg_col::test::gucs::sift_test_no_chain_root.load(Ordering::Relaxed);
                #[cfg(not(feature = "testing"))]
                let chase_root = trig_is_heap_only;
                if chase_root {
                    ROWMEMO_HOT.with(|cell| {
                        tid.ip_posid = sift_pg_col::am::connection_api::sift_chain_root(
                            Some(&mut *cell.get().cast::<CChainRootsPrefix>()),
                            Some(tg_rel),
                            Some(&tid),
                        );
                    });
                }
                crate::root::supersede::sift_col_tomb_hold_tid(ptr, &tid);
            }
            if (!hot || pg::RelationGetIndexPredicate(ptr.as_ptr().cast()).is_null())
                && crate::conn::pg::io::sift_conn_journal_on(Some(ptr))
                && let Some(tup) = tg_tuple
                && let Some(old) = sift_pg_base::pg::borrow::PgRef::from_raw(ptr::from_ref(tup).cast_mut())
            {
                crate::conn::pg::io::sift_conn_ended_row(ptr, tg_rel, old, hot);
            }
            0
        })
    }
}

pub(crate) fn col_row_key_attno(
    ptr: &HostRel,
    ptr2: &HostRel,
    old_rel: &HostRel,
    updatedcols: Option<&PgBitmapset>,
    fired_by_update: bool,
) -> Result<u64, SiftError> {
    // SAFETY: `ptr`, `ptr2`, `old_rel` are open relations; `updatedcols` is a PG Bitmapset or None.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let oatt = crate::root::rowkey::sift_col_row_key_attno(ptr, old_rel);
            let heap_raw = ptr2.as_ptr().cast::<pg::RelationData>();
            let td = (*heap_raw).trigdesc;
            let no_before_upd = td.is_null()
                || !td.cast::<u8>().add(pg_sys::pg_layout().trigdesc_upd_before_row).cast::<bool>().read_unaligned();
            let upd: *const pg::Bitmapset = updatedcols.map_or(ptr::null(), |b| ptr::from_ref(b).cast());
            let ok = fired_by_update
                && !upd.is_null()
                && !pg::bms_is_member(c_int::from(oatt) + 7, upd)
                && no_before_upd
                && pg::RelationGetIndexPredicate(ptr.as_ptr().cast()).is_null()
                && crate::root::am::sift_col_updates_supersede()
                && !update_may_move_rows(old_rel.as_ptr().cast(), upd);
            u64::from(ok)
        })
    }
}

pub(crate) fn rowmemo_reset() -> Result<(), SiftError> {
    // SAFETY: registers transaction and syscache invalidation callbacks once.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            host::sift_xact_touch();
            let _ = host::sift_xact_callback(Some(rowmemo_reset_cb));
            host::sift_syscache_register(pg::SysCacheIdentifier::RELOID.0 as c_int, Some(rowmemo_inval_cb), 0);
            host::sift_syscache_register(pg::SysCacheIdentifier::INDEXRELID.0 as c_int, Some(rowmemo_inval_cb), 0);
        })
    }
}

pub(crate) fn phase_visit(concurrent: bool, heapoid: u64) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        static VISIT_ID: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
        let id = *VISIT_ID.get_or_init(|| {
            sift_pg_base::pg::bounds::resources().iter().position(|r| r.id.text() == c"col_track_dropping.visits")
        });
        if let Some(id) = id.filter(|&i| i < 4096) {
            // SAFETY: backend-local visit counter array.
            unsafe {
                sift_pg_base::pg::bounds::sift_backend_visits[id] =
                    sift_pg_base::pg::bounds::sift_backend_visits[id].wrapping_add(1);
            }
        }
    }
    // SAFETY: updates backend-local drop stats and calls keystore/xact hooks.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::ks::rel::sift_drop_stats.events.fetch_add(1, Ordering::Relaxed);
            if !concurrent {
                sift_pg_col::ks_catalog::sift_keystore_note_drop(heapoid as u32);
            } else {
                crate::ks::rel::sift_drop_stats.deferred.fetch_add(1, Ordering::Relaxed);
                host::sift_xact_keep_for_statement(Some(gone_xact_cb));
            }
        })
    }
}

pub(crate) fn xact_callback() -> Result<(u64, i64), SiftError> {
    // SAFETY: registers transaction callback and checks current transaction state.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let _ = host::sift_xact_callback(Some(gone_xact_cb));
            if pg::IsTransactionState() {
                let ts = pg::GetCurrentStatementStartTimestamp();
                host::sift_xact_keep_for_statement(Some(gone_xact_cb));
                (1, ts)
            } else {
                (0, 0)
            }
        })
    }
}

pub(crate) fn shm_register_before_exit() -> Result<(), SiftError> {
    // SAFETY: registers process-exit cleanup for the orphan worker slot.
    unsafe { sift_pg_base::pg::pg_try_call(|| host::sift_shm_register_before_exit(orphan_worker_exit, 0)) }
}

pub(crate) fn drop_worker_drop_one_inner(trig_oid: u64, relid: u64, funcoid: u64) -> Result<u64, SiftError> {
    const ERRCODE_LOCK_NOT_AVAILABLE: c_int = crate::store::host::make_sqlstate(*b"55P03") as c_int;
    // SAFETY: runs a single orphan-trigger drop transaction, retrying on lock_timeout.
    unsafe {
        pg::SetCurrentStatementStartTimestamp();
        pg::StartTransactionCommand();
        let res = sift_pg_base::pg::pg_try_call(|| {
            pg::SetConfigOption(
                c"lock_timeout".as_ptr(),
                c"20".as_ptr(),
                pg::GucContext::PGC_SUSET,
                pg::GucSource::PGC_S_SESSION,
            );
            pg::LockRelationOid(relid as u32, 8); // AccessExclusiveLock
            pg::SetConfigOption(
                c"lock_timeout".as_ptr(),
                c"0".as_ptr(),
                pg::GucContext::PGC_SUSET,
                pg::GucSource::PGC_S_SESSION,
            );
            pg::PushActiveSnapshot(pg::GetTransactionSnapshot());
            if crate::leaf::maintenance_callbacks::sift_rs_b2_cb_u64(3, None, None, trig_oid as i64, funcoid, None) != 0
            {
                crate::track::orphan_worker::sift_col_track_delete_trigger(trig_oid as u32);
            }
            pg::PopActiveSnapshot();
            pg::CommitTransactionCommand();
        });
        let wcx = WORKER_CX.get();
        let reset_and_abort = || {
            pg::AbortCurrentTransaction();
            let _ = sift_pg_base::pg::pg_try_call(|| {
                pg::SetConfigOption(
                    c"lock_timeout".as_ptr(),
                    c"0".as_ptr(),
                    pg::GucContext::PGC_SUSET,
                    pg::GucSource::PGC_S_SESSION,
                );
            });
        };
        match res {
            Ok(()) => Ok(1),
            Err(err) if err.sqlstate().0 == ERRCODE_LOCK_NOT_AVAILABLE => {
                if !wcx.is_null() {
                    sift_pg_base::pg::mcxt::McxtRef::from_raw(wcx).switch(reset_and_abort);
                } else {
                    reset_and_abort();
                }
                Ok(0)
            }
            Err(err) => Err(err),
        }
    }
}

pub(crate) fn host_oid_scan_begin(
    value: u64,
    heapoid_filter: u64,
    flag: bool,
    wcx: Option<&HostMemCtx>,
) -> Result<(u64, *mut TrackTriggerC), SiftError> {
    const TRIGGER_RELATION_ID: u32 = 2620;
    const TRIGGER_RELID_NAME_INDEX_ID: u32 = 2701;
    const ANUM_PG_TRIGGER_TGRELID: i16 = 2;
    // SAFETY: scans pg_trigger under AccessShareLock and copies matching trigger pairs into `wcx`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let funcoid = value as u32;
            let hf = heapoid_filter as u32;
            let mut trel: *mut pg::RelationData = ptr::null_mut();
            let sc = if hf != 0 {
                sift_host_oid_scan_begin(
                    TRIGGER_RELATION_ID,
                    TRIGGER_RELID_NAME_INDEX_ID,
                    ANUM_PG_TRIGGER_TGRELID,
                    hf,
                    &mut trel,
                )
            } else {
                trel = pg::table_open(TRIGGER_RELATION_ID, 1);
                pg::systable_beginscan(trel, 0, false, ptr::null_mut(), 0, ptr::null_mut())
            };
            let layout = pg_sys::pg_layout();
            let mut items: Vec<(u32, u32)> = Vec::new();
            loop {
                let tp = pg::systable_getnext(sc);
                if tp.is_null() {
                    break;
                }
                let tg = pg::GETSTRUCT::<u8>(tp);
                let tgfoid = tg.add(layout.pgtrig_tgfoid).cast::<u32>().read_unaligned();
                let oid = tg.add(layout.pgtrig_oid).cast::<u32>().read_unaligned();
                let tgrelid = tg.add(layout.pgtrig_tgrelid).cast::<u32>().read_unaligned();
                if tgfoid == funcoid && (!flag || sift_pg_col::track::host::sift_col_track_trigger_index(oid) == 0) {
                    items.push((oid, tgrelid));
                }
            }
            pg::systable_endscan(sc);
            pg::table_close(trel, 1);
            let n = items.len();
            let arr = if n > 0 {
                let mcxt = wcx.map_or(sift_pg_base::pg::externs::CurrentMemoryContext.cast(), |c| c.as_ptr().cast());
                let p = pg::MemoryContextAlloc(mcxt, n * size_of::<[u32; 2]>()).cast::<[u32; 2]>();
                for (i, (oid, relid)) in items.into_iter().enumerate() {
                    p.add(i).write([oid, relid]);
                }
                p.cast::<TrackTriggerC>()
            } else {
                ptr::null_mut()
            };
            (n as u64, arr)
        })
    }
}

pub(crate) fn orphan_shm_get() -> *mut OrphanShm {
    orphan_shm_ptr().cast()
}

pub(crate) fn worker_slot(flag: bool, idx: i64) {
    ORPHAN_OWNS_SLOT.set(flag);
    MY_SLOT_IDX.set(idx as c_int);
}

pub(crate) fn worker_context(cur_cx: &HostMemCtx) {
    WORKER_CX.set(cur_cx.as_ptr());
}

pub(crate) fn worker_cleanup() -> *mut HostMemCtx {
    // SAFETY: backend-local cleanup.
    unsafe { orphan_worker_exit(0, 0) };
    WORKER_CX.get()
}

pub(crate) fn rows_test_no_track() -> (u64, bool, bool, bool, bool) {
    #[cfg(feature = "testing")]
    // SAFETY: reads backend-local test GUCs.
    unsafe {
        (
            0,
            sift_pg_col::test::gucs::sift_test_no_track.load(Ordering::Relaxed),
            sift_test_no_supersede,
            sift_test_col_record_partitions,
            sift_test_col_net,
        )
    }
    #[cfg(not(feature = "testing"))]
    (0, false, false, true, true)
}

pub(crate) fn unpack_trigger(fcinfo: &HostCallInfo) -> crate::track::TrackTriggerEventC {
    let mut ev = crate::track::TrackTriggerEventC::default();
    // SAFETY: inspects PG FunctionCallInfoBaseData and TriggerData via `SiftPgLayout`.
    unsafe {
        let fc = fcinfo.as_ptr().cast::<pg::FunctionCallInfoBaseData>();
        let ctx = (*fc).context;
        let layout = pg_sys::pg_layout();
        if ctx.is_null() || (*ctx).type_.0 as i32 != layout.t_triggerdata {
            return ev;
        }
        let td = ctx.cast::<u8>();
        let event = td.add(layout.td_event).cast::<u32>().read_unaligned();
        let rel = td.add(layout.td_relation).cast::<*mut HostRel>().read_unaligned();
        let trigtuple = td.add(layout.td_trigtuple).cast::<*mut pg::HeapTupleData>().read_unaligned();
        let newtuple = td.add(layout.td_newtuple).cast::<*mut pg::HeapTupleData>().read_unaligned();
        let trigger = td.add(layout.td_trigger).cast::<*const u8>().read_unaligned();
        let oldtable = td.add(layout.td_oldtable).cast::<*mut c_void>().read_unaligned();
        let updatedcols = td.add(layout.td_updatedcols).cast::<*mut PgBitmapset>().read_unaligned();

        const TRIGGER_EVENT_ROW: u32 = 0x0000_0004;
        const TRIGGER_EVENT_BEFORE: u32 = 0x0000_0008;
        const TRIGGER_EVENT_INSTEAD: u32 = 0x0000_0010;
        const TRIGGER_EVENT_OPMASK: u32 = 0x0000_0003;
        const TRIGGER_EVENT_INSERT: u32 = 0x0000_0000;
        const TRIGGER_EVENT_UPDATE: u32 = 0x0000_0002;
        const HEAP_ONLY_TUPLE: u16 = 0x8000;

        let fired_after = (event & (TRIGGER_EVENT_BEFORE | TRIGGER_EVENT_INSTEAD)) == 0;
        let fired_for_row = (event & TRIGGER_EVENT_ROW) != 0;
        let fired_by_insert = (event & TRIGGER_EVENT_OPMASK) == TRIGGER_EVENT_INSERT;
        let fired_by_update = (event & TRIGGER_EVENT_OPMASK) == TRIGGER_EVENT_UPDATE;
        let is_hot =
            |t: *mut pg::HeapTupleData| -> bool { !t.is_null() && ((*(*t).t_data).t_infomask2 & HEAP_ONLY_TUPLE) != 0 };

        ev.called_as_trigger = true;
        ev.fired_after = fired_after;
        ev.fired_for_row = fired_for_row;
        ev.fired_by_insert = fired_by_insert;
        ev.fired_by_update = fired_by_update;
        ev.has_oldtable = !oldtable.is_null();
        ev.hot_new = fired_for_row && fired_by_update && is_hot(newtuple);
        ev.trig_is_heap_only = fired_for_row && is_hot(trigtuple);
        ev.tg_oid = trigger.add(layout.trig_tgoid).cast::<u32>().read_unaligned();
        ev.tg_relid = (*rel.cast::<pg::RelationData>()).rd_id;
        ev.tg_relation = rel;
        ev.tg_trigtuple = trigtuple;
        ev.tg_oldtable = oldtable;
        ev.tg_updatedcols = updatedcols;

        if fired_for_row && !trigtuple.is_null() && (*trigtuple).t_self.ip_posid != 0 {
            let s = (*trigtuple).t_self;
            ev.trig_blk = (u32::from(s.ip_blkid.bi_hi) << 16) | u32::from(s.ip_blkid.bi_lo);
            ev.trig_off = s.ip_posid;
        }
    }
    ev
}

#[cfg(feature = "testing")]
pub fn test_col_drop_stats_sql(fcinfo: &HostCallInfo) -> Result<usize, SiftError> {
    // SAFETY: called from PostgreSQL SQL function `sift._test_col_drop_stats(bool)`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let s = &crate::ks::rel::sift_drop_stats;
            let queued = s.queued.load(Ordering::Relaxed);
            let mut vals: [usize; 10] = [
                s.events.load(Ordering::Relaxed) as usize,
                s.owners.load(Ordering::Relaxed) as usize,
                s.deferred.load(Ordering::Relaxed) as usize,
                s.unique_heaps.load(Ordering::Relaxed) as usize,
                s.cleanups.load(Ordering::Relaxed) as usize,
                s.runs.load(Ordering::Relaxed) as usize,
                s.temp_read.load(Ordering::Relaxed) as usize,
                s.temp_written.load(Ordering::Relaxed) as usize,
                (queued + u64::from(crate::track::drop::sift_rs_col_track_concurrent_valid())) as usize,
                s.peak_bytes.load(Ordering::Relaxed) as usize,
            ];
            let mut nulls = [false; 10];
            let mut desc: pg::TupleDesc = ptr::null_mut();
            let fc = fcinfo.as_ptr().cast::<pg::FunctionCallInfoBaseData>();
            let kind = get_call_result_type(fc, ptr::null_mut(), &mut desc);
            if kind != 1 {
                if pg::errstart(pg::ERROR, ptr::null()) {
                    pg::errmsg_internal(c"return type must be a row type".as_ptr());
                    pg::errfinish(ptr::null(), 0, ptr::null());
                }
            }
            if fcinfo.args().value::<bool>(0) {
                s.events.store(0, Ordering::Relaxed);
                s.owners.store(0, Ordering::Relaxed);
                s.deferred.store(0, Ordering::Relaxed);
                s.unique_heaps.store(0, Ordering::Relaxed);
                s.cleanups.store(0, Ordering::Relaxed);
                s.runs.store(0, Ordering::Relaxed);
                s.temp_read.store(0, Ordering::Relaxed);
                s.temp_written.store(0, Ordering::Relaxed);
                s.peak_bytes.store(0, Ordering::Relaxed);
            }
            let tup = pg::heap_form_tuple(desc, vals.as_mut_ptr(), nulls.as_mut_ptr());
            HeapTupleHeaderGetDatum((*tup).t_data)
        })
    }
}

pub(crate) mod raw {
    use super::*;

    #[allow(clippy::type_complexity)]
    pub(crate) unsafe fn private_relation(
        ptr: *mut c_void,
        flag: bool,
        cx: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> (
        SiftStatus,
        (
            u64,
            *mut c_void,
            *mut sift_pg_col::host::types::SiftColSchema,
            *mut SiftCcPolicy,
            *mut SiftCPaggSpec,
            *mut i32,
            *mut i32,
            i64,
            i64,
            i64,
            bool,
            bool,
        ),
    ) {
        let def = (
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            0,
            0,
            false,
            false,
        );
        // SAFETY: caller passes an open index relation and optional private memory context.
        unsafe {
            sift_pg_base::pg::pg_try_eb_or(err, def, || {
                let r_ptr = if flag {
                    sift_pg_col::am::index_api::sift_col_rel_private(ptr.cast(), cx.cast())
                } else {
                    sift_pg_col::am::index_api::sift_col_rel(ptr.cast())
                };
                let r = &*r_ptr.cast::<CSiftColRel>();
                let f1 = &*r.f1.cast::<SiftColF1RelC>();
                (
                    r.scope_cols.as_ptr().addr() as u64,
                    r_ptr,
                    r.schema.cast(),
                    f1.policy,
                    (&raw const f1.pagg).cast_mut().cast(),
                    f1.cut.as_ptr().cast_mut(),
                    r.scope_leaf.as_ptr().cast_mut(),
                    i64::from(f1.ncut),
                    i64::from(r.nscope),
                    i64::from(f1.nconn),
                    col_key_cut(r),
                    r.track,
                )
            })
        }
    }
}
