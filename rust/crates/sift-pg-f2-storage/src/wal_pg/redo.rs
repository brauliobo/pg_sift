//! PostgreSQL custom RMGR, manifest publish locks, wide-block LRU, and WAL critical sections
//! ported from `postgres/buf/wal/redo.c`.

use super::xlog::{page_set_lsn, rel_needs_wal};
use crate::f2::manifest::col_delta_overlay::iter::sift_rs_col_delta_part_map_free;
use crate::f2::manifest::core_f2_dsm_rt::{
    sift_rs_orphan_hints_failed, sift_rs_swept_clean_evict, sift_rs_swept_clean_oldest,
};
use crate::f2::manifest::core_walk_meta::sift_rs_vm_identify;
use crate::f2::manifest::mf::io::{CSiftOwnerStats, CSiftRouteStats};
use crate::f2::manifest::mf::rt_parts::{sift_rs_manifest_new_gen_impl, sift_rs_manifest_read_parts_impl};
use crate::f2::manifest::mf::rt_read::sift_rs_manifest_read_range_impl;
use crate::f2::manifest::pg_io::pg_call_res;
#[cfg(feature = "testing")]
use crate::f2::manifest::vm_xlog_rt::sift_rs_cf2_test_sql;
use crate::f2::manifest::vm_xlog_rt::{sift_rs_cf2_vm_desc, sift_rs_cf2_vm_redo};
use crate::f2::manifest::wide_cache_rt::WideBlkKey;
use crate::f2::storage::l0::del::pg_hooks::sift_pd_xlog_redo;
use crate::f2::storage::l0::ops::l0_api::{sift_l0_xlog_desc, sift_l0_xlog_redo};
use crate::storage::abi::structs::CSiftManifestRead;
use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use sift_abi::HostRel;
use sift_abi::hash::fmix64;
use sift_abi::pg::BLCKSZ;
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};
use sift_pg_base::abi::shared_types::{CCacheKind, SiftCacheLru, SiftCacheLruNode};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRef;
#[cfg(feature = "testing")]
use sift_pg_base::pg::{PgError, SqlCall, pg_entry};
use sift_pg_base::pg::{RelFields as _, dlist};
use sift_pg_sys::pg;
use sift_pg_table::types::CSiftManifestPublish;
#[cfg(feature = "testing")]
use sift_pg_table::types::CSiftPartTailView;

#[unsafe(no_mangle)]
pub static sift_owner_stats: [AtomicU64; size_of::<CSiftOwnerStats>() / 8] =
    [const { AtomicU64::new(0) }; size_of::<CSiftOwnerStats>() / 8];

#[unsafe(no_mangle)]
pub static sift_route_stats: [AtomicU64; size_of::<CSiftRouteStats>() / 8] =
    [const { AtomicU64::new(0) }; size_of::<CSiftRouteStats>() / 8];

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_io_read_stream: AtomicBool = AtomicBool::new(true);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_manifest_full_reads: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_manifest_dir_visits: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_manifest_partlist_reads: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
static PLAN_TAIL_HYDRATIONS: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" {
    static mut sift_xlog_pages_written: u64;
}

const PUBLISH_STRIPES: usize = 256;
const PG_CACHE_LINE_SIZE: usize = 128;
const SIFT_F2_MAINT_LOCK_BLKNO: u32 = 0xFFFF_F800;
const SIFT_WIDE_BLOCK_SIZE: usize = 65536;
const XLR_INFO_MASK: u8 = 0x0F;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_part_map_free(m: *mut sift_abi::handles::SiftColDeltaPartMap) {
    pg_call_res(None, || unsafe { sift_pg_base::host_result!(sift_rs_col_delta_part_map_free(m.cast())) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_read_range(r: &HostRel, lo: *const u8, hi: *const u8) -> CSiftManifestRead {
    sift_rs_manifest_read_range_impl(r, unsafe { lo.cast::<[u8; 40]>().as_ref() }, unsafe {
        hi.cast::<[u8; 40]>().as_ref()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_manifest_read_parts(r: &HostRel, e: &SiftPartitionEntry, n: &mut c_int) -> *mut SiftPartDesc {
    sift_rs_manifest_read_parts_impl(r, e, n)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_manifest_new_gen(r: &HostRel, n: u32) -> u64 {
    sift_rs_manifest_new_gen_impl(r, n)
}

pub(crate) fn sift_cf2_rt_blk_holdoff(buf: i32) -> u32 {
    u32::from(buf > 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_blk_locked_by_me(buf: i32) -> bool {
    if buf < 0 {
        return false;
    }
    unsafe { pg::buf_locked_by_me(buf) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_blk_share_now(buf: i32) -> bool {
    if buf < 0 {
        return true;
    }
    unsafe { pg::buf_share_now(buf) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_maintenance_busy(rel: *mut HostRel) -> bool {
    let rel = unsafe { &*rel };
    let rt = &crate::host::bindings().runtime;
    if (rt.sift_maint_rel_claimed)(rel.oid()) {
        return true;
    }
    let id = rel.lock_id();
    let reltag = pg::LOCKTAG {
        locktag_field1: id.dbId,
        locktag_field2: id.relId,
        locktag_field3: 0,
        locktag_field4: 0,
        locktag_type: pg::LOCKTAG_RELATION as u8,
        locktag_lockmethodid: pg::DEFAULT_LOCKMETHOD as u8,
    };
    let tag = pg::LOCKTAG {
        locktag_field1: id.dbId,
        locktag_field2: id.relId,
        locktag_field3: SIFT_F2_MAINT_LOCK_BLKNO,
        locktag_field4: 0,
        locktag_type: pg::LOCKTAG_PAGE as u8,
        locktag_lockmethodid: pg::DEFAULT_LOCKMETHOD as u8,
    };
    unsafe {
        (rt.sift_inspect_lock_busy)((&raw const reltag).cast(), pg::ShareUpdateExclusiveLock as c_int)
            || (rt.sift_inspect_lock_busy)((&raw const tag).cast(), pg::ExclusiveLock as c_int)
    }
}

#[inline]
fn align_cache_line(p: *mut c_void) -> *mut pg::LWLockPadded {
    let addr = p.addr();
    let aligned = (addr + PG_CACHE_LINE_SIZE - 1) & !(PG_CACHE_LINE_SIZE - 1);
    p.with_addr(aligned).cast()
}

unsafe extern "C" fn publish_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: `sift_dsm_join` reserves `PUBLISH_STRIPES` aligned `LWLockPadded` slots.
    let locks = unsafe { opt_slice(align_cache_line(ptr).cast::<UnsafeCell<pg::LWLockPadded>>(), PUBLISH_STRIPES) };
    let tranche = (crate::host::bindings().runtime.core_tranche_new)(c"SiftManifestPublishWait");
    for slot in locks {
        // SAFETY: initialized once under DSM creation lock before any acquirer.
        unsafe { pg::LWLockInitialize(&raw mut (*slot.get()).lock, tranche) };
    }
}

static PUBLISH_LOCKS: AtomicPtr<pg::LWLockPadded> = AtomicPtr::new(ptr::null_mut());

#[unsafe(no_mangle)]
pub extern "C" fn sift_manifest_publish_lock(rel: &HostRel, mode: pg::LWLockMode) -> CSiftManifestPublish {
    let mut locks = PUBLISH_LOCKS.load(Ordering::Acquire);
    if locks.is_null() {
        let rt = &crate::host::bindings().runtime;
        let raw = unsafe {
            (rt.sift_dsm_join)(
                c"SiftManifestPublishWait".as_ptr(),
                PUBLISH_STRIPES * size_of::<pg::LWLockPadded>() + PG_CACHE_LINE_SIZE,
                publish_init,
            )
        };
        locks = align_cache_line(raw);
        let tranche = unsafe { (*locks).lock.tranche as c_int };
        (rt.core_tranche_register)(tranche, c"SiftManifestPublishWait");
        PUBLISH_LOCKS.store(locks, Ordering::Release);
    }
    let loc = rel.locator();
    let stripe = (fmix64((u64::from(loc.db_oid) << 32) | u64::from(loc.rel_number)) as usize) % PUBLISH_STRIPES;
    unsafe {
        let slot = &opt_slice(locks.cast::<UnsafeCell<pg::LWLockPadded>>(), PUBLISH_STRIPES)[stripe];
        let lock = &raw mut (*slot.get()).lock;
        pg::LWLockAcquire(lock, mode);
        CSiftManifestPublish { lock: lock.cast(), holdoff: pg::InterruptHoldoffCount, _pad: 0 }
    }
}

#[cfg(feature = "testing")]
pub(crate) fn sift_cf2_rt_proc_info(max_slots: &mut c_int, my_slot: &mut c_int) {
    unsafe {
        *max_slots = pg::MaxBackends + pg::NUM_AUX_PROCS;
        let leader = pg::ParallelLeaderProcNumber;
        *my_slot = if leader == -1 { pg::MyProcNumber } else { leader };
    }
}

unsafe extern "C" fn swept_oldest_cb(_: *mut c_void) -> u64 {
    sift_rs_swept_clean_oldest()
}
unsafe extern "C" fn swept_evict_cb(_: *mut c_void) -> bool {
    sift_rs_swept_clean_evict()
}

sift_pg_base::pg_backend_local! {
    static SWEPT_KIND: UnsafeCell<CCacheKind> = const {
        UnsafeCell::new(CCacheKind {
            name: c"clean_orphan_sweeps".as_ptr(),
            oldest: Some(swept_oldest_cb),
            evict_one: Some(swept_evict_cb),
            evict_all: None,
            counts: ptr::null_mut(),
            bytes: None,
            ctx: ptr::null_mut(),
        })
    };
    static SWEPT_REG: Cell<bool> = const { Cell::new(false) };
    static ALLOC_REG: Cell<bool> = const { Cell::new(false) };
    static RS_XACT_CB: Cell<Option<unsafe extern "C" fn(c_int)>> = const { Cell::new(None) };
    static RS_SUBXACT_CB: Cell<Option<unsafe extern "C" fn(bool, u32, u32)>> = const { Cell::new(None) };
    static RS_EXIT_CB: Cell<Option<unsafe extern "C" fn(bool)>> = const { Cell::new(None) };
    static WIDE_BLK_LRU: UnsafeCell<SiftCacheLru> = const {
        UnsafeCell::new(SiftCacheLru {
            name: c"sift cache wide blocks".as_ptr(),
            htab_name: ptr::null(),
            keysize: size_of::<WideBlkKey>(),
            entrysize: size_of::<WideBlkEntry>(),
            node_off: offset_of!(WideBlkEntry, node),
            drop_fn: Some(wide_blk_drop),
            hold_in_xact: false,
            kind: ptr::null(),
            cx: ptr::null_mut(),
            htab: ptr::null_mut(),
            lru: dlist::EMPTY,
        })
    };
    static WIDE_BLK_KIND: UnsafeCell<CCacheKind> = const {
        UnsafeCell::new(CCacheKind {
            name: c"core_f2_wide_blocks".as_ptr(),
            oldest: None,
            evict_one: None,
            evict_all: None,
            counts: ptr::null_mut(),
            bytes: None,
            ctx: ptr::null_mut(),
        })
    };
}

pub(crate) fn sift_cf2_rt_swept_cache_register() {
    SWEPT_REG.with(|reg| {
        if !reg.get() {
            SWEPT_KIND.with(|kind| unsafe { (crate::host::bindings().crt.sift_cache_register)(kind.get()) });
            reg.set(true);
        }
    });
}

unsafe extern "C" fn alloc_xact_cb(ev: c_int, _: *mut c_void) {
    let is_end = matches!(ev, 0 | 1 | 2 | 4 | 5);
    if is_end && let Some(cb) = RS_XACT_CB.with(Cell::get) {
        unsafe { cb(ev) };
    }
}

unsafe extern "C" fn alloc_subxact_cb(ev: c_int, my: u32, parent: u32, _: *mut c_void) {
    if matches!(ev, 1 | 2)
        && let Some(cb) = RS_SUBXACT_CB.with(Cell::get)
    {
        unsafe { cb(ev == 2, my, parent) };
    }
}

unsafe extern "C" fn alloc_exit_cb(_: c_int, _: usize) {
    if let Some(cb) = RS_EXIT_CB.with(Cell::get) {
        unsafe { cb(sift_rs_orphan_hints_failed()) };
    }
}

pub(crate) fn sift_cf2_rt_register_alloc_cbs(
    x: unsafe extern "C" fn(c_int),
    s: unsafe extern "C" fn(bool, u32, u32),
    e: unsafe extern "C" fn(bool),
) {
    RS_XACT_CB.with(|c| c.set(Some(x)));
    RS_SUBXACT_CB.with(|c| c.set(Some(s)));
    RS_EXIT_CB.with(|c| c.set(Some(e)));
    ALLOC_REG.with(|reg| {
        if !reg.get() {
            let crt = &crate::host::bindings().crt;
            (crt.sift_xact_callback)(Some(alloc_xact_cb), ptr::null_mut());
            (crt.sift_subxact_callback)(Some(alloc_subxact_cb), ptr::null_mut());
            unsafe { (crt.sift_shm_register_before_exit)(alloc_exit_cb, 0) };
            reg.set(true);
        }
    });
}

#[repr(C)]
struct WideBlkEntry {
    key: WideBlkKey,
    node: SiftCacheLruNode,
    bytes: u32,
    data: *mut c_char,
}

unsafe extern "C" fn wide_blk_drop(entry: *mut c_void) {
    unsafe {
        let e = &mut *entry.cast::<WideBlkEntry>();
        if !e.data.is_null() {
            (crate::host::bindings().runtime.sift_cache_free)(e.data.cast());
            e.data = ptr::null_mut();
        }
    }
}

fn wide_lru_ptr() -> *mut SiftCacheLru {
    WIDE_BLK_LRU.with(|lru| {
        WIDE_BLK_KIND.with(|kind| unsafe {
            let lru_p = lru.get();
            if (*lru_p).kind.is_null() {
                let (kind_p, root) = (kind.get(), &crate::host::bindings().root);
                ((*kind_p).oldest, (*kind_p).evict_one, (*kind_p).evict_all, (*kind_p).ctx) = (
                    Some(root.sift_cache_lru_oldest),
                    Some(root.sift_cache_lru_evict),
                    Some(root.sift_cache_lru_clear),
                    lru_p.cast(),
                );
                (*lru_p).kind = kind_p.cast();
            }
            lru_p
        })
    })
}

pub(crate) unsafe fn sift_cf2_rt_wide_lru_op(
    op: u32,
    key: *const u8,
    entry: *mut c_void,
    bytes_io: *mut u32,
    data_io: *mut *mut c_void,
) -> *mut c_void {
    let b = crate::host::bindings();
    let lru = wide_lru_ptr();
    unsafe {
        match op {
            0 => {
                let e = (b.root.sift_cache_lru_find)(lru, key.cast()).cast::<WideBlkEntry>();
                if !e.is_null() {
                    (b.root.sift_cache_lru_touch)(lru, e.cast());
                    *bytes_io = (*e).bytes;
                    *data_io = (*e).data.cast();
                    let bu = (&raw const pg::pgBufferUsage).cast_mut();
                    (*bu).shared_blks_hit += i64::from(((*e).bytes as usize).div_ceil(BLCKSZ) as u32);
                }
                e.cast()
            }
            1 => {
                if (b.crt.sift_cache_limit_bytes)() > 0 && (b.crt.sift_cache_room)(SIFT_WIDE_BLOCK_SIZE) {
                    (b.runtime.sift_cache_lru_context)(Some(&mut *lru)).cast()
                } else {
                    ptr::null_mut()
                }
            }
            2 => {
                let Ok(raw) = (b.root.sift_cache_lru_enter)(lru, key.cast()) else {
                    return ptr::null_mut();
                };
                let e = raw.cast::<WideBlkEntry>();
                (*e).bytes = *bytes_io;
                (*e).data = (*data_io).cast();
                if !(b.crt.sift_cache_commit)() {
                    (b.root.sift_cache_lru_remove)(lru, e.cast());
                }
                e.cast()
            }
            3 if !entry.is_null() => {
                (b.runtime.sift_cache_free)(entry);
                ptr::null_mut()
            }
            _ => ptr::null_mut(),
        }
    }
}

static RMGR_REGISTERED: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
pub extern "C" fn sift_vm_rmgr_active() -> bool {
    RMGR_REGISTERED.load(Ordering::Relaxed)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cf2_rt_xlog_crit(
    op: u32,
    rel: *mut HostRel,
    buf: i32,
    d0: *const c_void,
    l0: u32,
    d1: *const c_void,
    l1: u32,
    rmid: u8,
    info: u8,
    flags: u32,
) {
    unsafe {
        let page = &mut *pg::BufferGetPage(buf).cast::<[u8; BLCKSZ]>();
        pg::CritSectionCount = pg::CritSectionCount.wrapping_add(1);
        pg::MarkBufferDirty(buf);
        if op == 1 {
            sift_xlog_pages_written = sift_xlog_pages_written.wrapping_add(1);
        }
        if rel_needs_wal(&*rel) {
            if flags & 8 != 0 {
                let _ = pg::log_newpage_buffer(buf, false);
            } else {
                pg::XLogBeginInsert();
                if flags & 4 != 0 {
                    page[12..14].copy_from_slice(&((flags >> 16) as u16).to_ne_bytes());
                }
                if !d0.is_null() && l0 > 0 {
                    pg::XLogRegisterData(d0.cast_mut() as _, l0);
                }
                if !d1.is_null() && l1 > 0 && flags & 2 == 0 {
                    pg::XLogRegisterData(d1.cast_mut() as _, l1);
                }
                pg::XLogRegisterBuffer(0, buf, if flags & 1 != 0 { 0x06 } else { 0x08 });
                if !d1.is_null() && l1 > 0 && flags & 2 != 0 {
                    pg::XLogRegisterBufData(0, d1.cast_mut() as _, l1);
                }
                page_set_lsn(page, pg::XLogInsert(rmid, info));
            }
        }
        pg::CritSectionCount = pg::CritSectionCount.wrapping_sub(1);
    }
}

unsafe extern "C" fn vm_redo(r: *mut pg::XLogReaderState) {
    unsafe {
        let info = (*(*r).record).header.xl_info & !XLR_INFO_MASK;
        let rt = &crate::host::bindings().runtime;
        match info {
            0x30 | 0x40 | 0xA0 => (rt.sift_col_delta_append_redo)(PgRef::from_raw(r)),
            0x50 => sift_l0_xlog_redo(&mut *r),
            0x60 => sift_pd_xlog_redo(&mut *r),
            0x80 => (rt.sift_fsm_struct_reuse_redo)(r.cast()),
            _ => sift_rs_cf2_vm_redo(&mut *r),
        }
    }
}

unsafe extern "C" fn vm_desc(buf: pg::StringInfo, r: *mut pg::XLogReaderState) {
    unsafe {
        let info = (*(*r).record).header.xl_info & !XLR_INFO_MASK;
        let rt = &crate::host::bindings().runtime;
        match info {
            0x30 | 0x40 | 0xA0 => (rt.sift_col_delta_append_desc)(PgRef::from_raw(buf), PgRef::from_raw(r)),
            0x50 => sift_l0_xlog_desc(&mut *buf.cast(), &mut *r),
            0x80 => pg::appendStringInfoString(buf, c"structural page reuse barrier".as_ptr()),
            _ => sift_rs_cf2_vm_desc(&mut *buf.cast(), &mut *r),
        }
    }
}

unsafe extern "C" fn vm_mask(page: *mut c_char, _blkno: pg::BlockNumber) {
    unsafe {
        pg::mask_page_lsn_and_checksum(page);
        let special =
            usize::from(sift_abi::bytes::u16_at(sift_pg_base::guard::opt_slice(page.cast::<u8>(), BLCKSZ), 16));
        if BLCKSZ.saturating_sub(special) > 0 {
            pg::mask_unused_space(page);
        } else {
            (&mut *page.cast::<[u8; BLCKSZ]>())[12..14].copy_from_slice(&24u16.to_ne_bytes());
        }
    }
}

static VM_RMGR: pg::RmgrData = pg::RmgrData {
    rm_name: c"pg_sift_table_vm".as_ptr(),
    rm_redo: Some(vm_redo),
    rm_desc: Some(vm_desc),
    rm_identify: Some(sift_rs_vm_identify),
    rm_startup: None,
    rm_cleanup: None,
    rm_mask: Some(vm_mask),
    rm_decode: None,
};

#[unsafe(no_mangle)]
pub extern "C" fn sift_vm_xlog_init() {
    unsafe {
        if pg::process_shared_preload_libraries_in_progress {
            pg::RegisterCustomRmgr(142, &VM_RMGR);
            RMGR_REGISTERED.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_redo_test(r: *mut pg::XLogReaderState) {
    unsafe { vm_redo(r) };
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_note_plan_tail_hydration(tv: *const CSiftPartTailView) {
    if let Some(tv) = unsafe { tv.as_ref() }
        && (tv.tail_backed || tv.has_col_delta)
    {
        PLAN_TAIL_HYDRATIONS.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(feature = "testing")]
fn cf2_test_sql_call(which: u32, relid: u32, arg1: i64) -> Result<i64, PgError> {
    let mut v = 0i64;
    let mut eb = sift_abi::SiftErrBuf::default();
    let st = sift_rs_cf2_test_sql(which, relid, arg1, Some(&mut v), Some(&mut eb));
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok(v)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_require_compat(call: SqlCall<'_>) -> Result<(), PgError> {
    cf2_test_sql_call(0, call.value(0), call.value(1)).map(|_| ())
}
#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_middle_leaf(call: SqlCall<'_>) -> Result<i64, PgError> {
    cf2_test_sql_call(1, call.value(0), 0)
}
#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_note_orphans(call: SqlCall<'_>) -> Result<(), PgError> {
    cf2_test_sql_call(2, call.value(0), 0).map(|_| ())
}
#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_swept_start(call: SqlCall<'_>) -> Result<i64, PgError> {
    cf2_test_sql_call(3, call.value(0), 0)
}
#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_swept_current(call: SqlCall<'_>) -> Result<bool, PgError> {
    Ok(cf2_test_sql_call(4, call.value(0), 0)? != 0)
}
#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_plan_tail_hydrations(_call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(PLAN_TAIL_HYDRATIONS.load(Ordering::Relaxed) as i64)
}
