//! Direct Rust replacement for `src/host_pg/table_f2_cache_pg.c`.

#[path = "cache_gcache.rs"]
mod gcache;
pub(crate) use gcache::*;

use core::cell::{Cell, RefCell};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;
use sift_shm::RelFileLocator;

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f1_tbl_dml_ffi::f2_col_delta::CSiftColDeltaWatch;
use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::{
    CSiftColDeltaRecs, sift_col_delta_recs_init_hdrs, sift_col_delta_recs_next,
};
use crate::f2_fsm_manifest_ffi::mf_rt_tail::{part_tail_read_captured_inner, part_tail_read_inner};
use crate::f2_fsm_manifest_ffi::pg_io::{
    sift_f2_pg_blk_read_try, sift_f2_pg_buf_page, sift_f2_pg_buf_unlock_release,
};
use crate::f2_storage::store::types_scan::CSiftF2GranuleBuf;
use crate::f2d_storage_ffi::abi::CPendDelRec;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::CSiftF2Loc;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate_ops::locate_checked_packed_res;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    SIFT_PARTENTRY_TAIL_BACKED, partentry_disk_tail_blk, sift_f2s3_chk_mcxt_create_try,
};
use crate::f2d_storage_ffi::granule_codes_ffi::{
    sift_rs_granule_frame_f8, sift_rs_granule_frame_ref, sift_rs_granule_frame_str,
};
use crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::ffi_guard;
use crate::flip4_table_f2::cd_watch::{
    CSiftColDeltaWatchRead, sift_col_delta_watch_release, sift_rs_col_delta_watch_matches_fields,
    sift_rs_col_delta_watch_set, sift_rs_walk_reverse_run, sift_rs_watch_read_run,
};
use crate::guard::host_try;
use crate::r3_aex_ffi::{sift_cache_free, sift_host_mcxt_register_cb};
use crate::r3_core_ffi::cachebudget::CCacheKind;
use crate::r3_core_ffi::cachebudget_evict::sift_cache_tick;
use crate::r3_core_ffi::cachebudget_evict::{sift_cache_limit_bytes, sift_cache_register};
use crate::r3_core_ffi::cachebudget_ops::sift_rs_r3_cache_create_context;
use crate::r3_core_ffi::memtrack::sift_mem_trim_if_free;
use crate::r3_f2_fm_ffi::col_delta_core::chain::sift_rs_col_delta_page_summary;
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_r3_pend_del_read_chain;
use crate::r3_f2_gp_ffi::del_ops_ffi::{SIFT_PD_CHAIN_ALL, sift_pend_del_stamp};
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_bytes;
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::{sift_f2_gbuf_ref, sift_f2_gbuf_unref};
use crate::r3_f2_gp_ffi::gbuf_ffi::{sift_cache_adopt_in_raw, sift_cache_resync_context};
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_switch;
use crate::r3_f2_pc_ffi::pg_mcxt_delete;
use crate::r3_tbl2_ffi::cd_api_io::CSiftColDeltaDiskReader;
use crate::r3_tbl2_ffi::cd_compact::{CSiftColDeltaBatch, CSiftColDeltaEntryHdr};
use crate::r3_tbl2_ffi::cd_dir_cov::{CSiftColDeltaDirEntry, CSiftColDeltaPageReader};
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, SIFT_PD_TID_SUCC, cd_op, sift_f2_pg_gate, sift_f2_pg_gc_op_try,
    sift_f2_pg_pd_lock_page_try, sift_f2_pg_point, sift_f2_pg_rel_info, sift_f2_pg_top_xact_cx,
};
use crate::r3_tbl2_ffi::tbl_cache_util::{
    sift_rs_f2_rowix_free, sift_rs_f2_rowix_new, sift_rs_f2_rowix_newest, sift_rs_f2_rowix_prev,
    sift_rs_f2_rowix_push, sift_rs_pend_probe_free, sift_rs_pend_probe_load,
    sift_rs_pend_probe_new, sift_rs_pend_probe_page, sift_rs_pend_probe_seal,
    sift_rs_pend_probe_start, sift_rs_pend_probe_step,
};
use crate::r3_tbl2_ffi::tbl_chain_cache::{
    CPageStamp, sift_rs_cc_evict_one, sift_rs_cc_invalidate, sift_rs_cc_oldest,
    sift_rs_cc_uncached_gone,
};
use crate::r3_tbl2_ffi::tbl_gcache::{
    BKey, FKey, GKey, SIFT_CELL_F8, sift_rs_gc_b_evict_all, sift_rs_gc_b_evict_one,
    sift_rs_gc_b_oldest, sift_rs_gc_f_evict_all, sift_rs_gc_f_evict_one, sift_rs_gc_f_oldest,
    sift_rs_gc_f_unkept_gone, sift_rs_gc_g_evict_one, sift_rs_gc_g_oldest,
    sift_rs_gc_invalidate_all,
};
use crate::r3_tbl2_ffi::tbl_row_orch::row_pack_read_block_rs;
use crate::r3_tbl2_ffi::{INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR, SIFT_PD_TID_MASK, cstr_str};

const SIFT_F2_GATE_CD_LOG: c_int = 38;
const PD_PROBE_LOAD: c_int = -2;
const SIFT_PEND_DEL_REV: u16 = 1 << 2;
const SIFT_PAGE_HDR_SIZE: usize = 24;
const SIFT_PAGE_CRC_OFF: usize = 8;
const SIFT_FRAME_ROWS: usize = 256;
const SIFT_PAGE_OPAQUE_SIZE: usize = 32;
const BUFFER_LOCK_SHARE: c_int = 1;

#[cfg(feature = "testing")]
unsafe extern "C" {
    static mut sift_pend_del_reads: u64;
}

static CHAIN_CACHE_PAGES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn bump_chain_cache_pages() {
    CHAIN_CACHE_PAGES.fetch_add(1, Ordering::Relaxed);
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_test_chain_cache_pages() -> i64 {
    CHAIN_CACHE_PAGES.load(Ordering::Relaxed) as i64
}

use crate::r3_tbl2_ffi::pg_leaf::cd_disk::sift_col_delta_safe_cddir_entries;
use crate::r3_tbl2_ffi::pg_leaf::cd_exec::sift_col_delta_disk_reader;
use crate::r3_tbl2_ffi::pg_leaf::cd_fold::{
    cd_walk_rev_read_try as sift_pg_cd_walk_rev_read_try,
    cd_walk_rev_visit_try as sift_pg_cd_walk_rev_visit_try,
    cd_watch_read_page_try as sift_pg_cd_watch_read_page_try,
    cd_watch_visit_try as sift_pg_cd_watch_visit_try,
};

unsafe extern "C" {
    fn sift_f2_invalidator_register(cb: unsafe extern "C" fn(u32));
    fn sift_part_appends(loc: *const CRelFileLocator, part_id: u32) -> u64;
}

#[repr(C)]
struct CDiskReader {
    rel: *mut c_void,
    part_id: u32,
}

#[repr(C)]
struct PendDelPageHdr {
    magic: u32,
    flags: u16,
    nrecs: u16,
    crc32c: u32,
    next_blk: u32,
    min_xid: u64,
    max_xid: u64,
}
const _: () = assert!(size_of::<PendDelPageHdr>() == 32);

#[repr(C)]
struct SiftPageOpaquePrefix {
    page_gen: u64,
    part_id: u32,
    page_type: u8,
    flags: u8,
}

#[inline]
unsafe fn page_used(page: *const u8) -> u16 {
    let pd_lower = unsafe { *page.add(12).cast::<u16>() };
    pd_lower.saturating_sub(SIFT_PAGE_HDR_SIZE as u16)
}

#[inline]
unsafe fn stamp_of_page(page: *const u8, blk: u32) -> CPageStamp {
    let lsn_hi = unsafe { *page.cast::<u32>() };
    let lsn_lo = unsafe { *page.add(4).cast::<u32>() };
    let lsn = (u64::from(lsn_hi) << 32) | u64::from(lsn_lo);
    let pd_special = unsafe { *page.add(16).cast::<u16>() } as usize;
    let opaque = unsafe { &*page.add(pd_special).cast::<SiftPageOpaquePrefix>() };
    let used = unsafe { page_used(page) };
    let crc = unsafe {
        *page
            .add(SIFT_PAGE_HDR_SIZE + SIFT_PAGE_CRC_OFF)
            .cast::<u32>()
    };
    CPageStamp {
        blk,
        page_gen: opaque.page_gen,
        lsn,
        used,
        crc,
    }
}

struct PendingProbe {
    rel: *mut c_void,
    part_id: u32,
    rs: *mut c_void,
    nresult: c_int,
    pair: [CPendDelRec; 2],
}

impl Drop for PendingProbe {
    fn drop(&mut self) {
        if !self.rs.is_null() {
            unsafe { sift_rs_pend_probe_free(self.rs.cast()) };
            self.rs = ptr::null_mut();
        }
    }
}

struct PendDelLogRs {
    probe: Option<Box<PendingProbe>>,
    n: c_int,
    ix_rs: *mut c_void,
    deletes: Vec<CPendDelRec>,
}

impl Drop for PendDelLogRs {
    fn drop(&mut self) {
        if !self.ix_rs.is_null() {
            unsafe { sift_rs_f2_rowix_free(self.ix_rs) };
            self.ix_rs = ptr::null_mut();
        }
    }
}

struct ColDeltaLogRs {
    watch: CSiftColDeltaWatch,
    n: c_int,
    ix_rs: *mut c_void,
    headers: Vec<CSiftColDeltaEntryHdr>,
    err: Option<SiftError>,
}

impl Drop for ColDeltaLogRs {
    fn drop(&mut self) {
        if !self.ix_rs.is_null() {
            unsafe { sift_rs_f2_rowix_free(self.ix_rs) };
            self.ix_rs = ptr::null_mut();
        }
    }
}

unsafe extern "C" fn drop_pd_log_cb(arg: *mut c_void) {
    if !arg.is_null() {
        unsafe { drop(Box::from_raw(arg.cast::<PendDelLogRs>())) };
    }
}

unsafe extern "C" fn drop_cd_log_cb(arg: *mut c_void) {
    if !arg.is_null() {
        unsafe { drop(Box::from_raw(arg.cast::<ColDeltaLogRs>())) };
    }
}

/* ---- Direct C-ABI exports called by table_row_bridge.c (outside our slice) ---- */

unsafe fn pd_next_impl(p: &mut PendingProbe) -> c_int {
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 4,
            b: 24,
            ..Default::default()
        },
    );
    let mut blk = 0u32;
    let mut held = 0usize;
    loop {
        let step = unsafe {
            sift_rs_pend_probe_step(
                p.rs.cast(),
                p.pair.as_mut_ptr().cast(),
                &mut p.nresult,
                &mut blk,
                &mut held,
            )
        };
        if step != PD_PROBE_LOAD {
            return step;
        }
        let mut buf = 0i32;
        let mut eb = SiftErrBuf::zeroed();
        if unsafe { sift_f2_pg_pd_lock_page_try(p.rel, blk, p.part_id, &mut buf, &mut eb) }
            != SiftStatus::Ok
        {
            return -1;
        }
        let page = unsafe { sift_f2_pg_buf_page(buf) };
        let recs = unsafe {
            page.add(SIFT_PAGE_HDR_SIZE + size_of::<PendDelPageHdr>())
                .cast::<CPendDelRec>()
        };
        unsafe {
            sift_rs_pend_probe_load(p.rs.cast(), recs.cast(), held);
            sift_f2_pg_buf_unlock_release(buf);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_log_newest(l: *const c_void, tid: u64) -> c_int {
    let log = unsafe { &mut *l.cast_mut().cast::<PendDelLogRs>() };
    if let Some(p) = log.probe.as_mut() {
        unsafe { sift_rs_pend_probe_start(p.rs.cast(), tid) };
        return unsafe { pd_next_impl(p) };
    }
    unsafe { sift_rs_f2_rowix_newest(log.ix_rs, tid & SIFT_PD_TID_MASK) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_log_prev(l: *const c_void, i: c_int) -> c_int {
    let log = unsafe { &mut *l.cast_mut().cast::<PendDelLogRs>() };
    if let Some(p) = log.probe.as_mut() {
        return unsafe { pd_next_impl(p) };
    }
    unsafe { sift_rs_f2_rowix_prev(log.ix_rs, i) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_log_count(l: *const c_void) -> c_int {
    let log = unsafe { &*l.cast::<PendDelLogRs>() };
    if let Some(p) = log.probe.as_ref() {
        return p.nresult;
    }
    log.n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_log_rec(l: *const c_void, i: c_int) -> *const CPendDelRec {
    let log = unsafe { &*l.cast::<PendDelLogRs>() };
    if let Some(p) = log.probe.as_ref() {
        return unsafe { p.pair.as_ptr().add(i as usize) };
    }
    unsafe { log.deletes.as_ptr().add(i as usize) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_log_newest(l: *const c_void, tid: u64) -> c_int {
    let log = unsafe { &*l.cast::<ColDeltaLogRs>() };
    if log.n == 0 {
        -1
    } else {
        unsafe { sift_rs_f2_rowix_newest(log.ix_rs, tid) }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_log_prev(l: *const c_void, i: c_int) -> c_int {
    let log = unsafe { &*l.cast::<ColDeltaLogRs>() };
    unsafe { sift_rs_f2_rowix_prev(log.ix_rs, i) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_log_hdr(
    l: *const c_void,
    i: c_int,
) -> *const CSiftColDeltaEntryHdr {
    let log = unsafe { &*l.cast::<ColDeltaLogRs>() };
    unsafe { log.headers.as_ptr().add(i as usize) }
}

/* ---- Chain Cache host hooks ---- */

struct SyncCacheKind(CCacheKind);
unsafe impl Sync for SyncCacheKind {}

static CC_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"table_f2_chain_cache".as_ptr(),
    oldest: Some(sift_rs_cc_oldest),
    evict_one: Some(sift_rs_cc_evict_one),
    evict_all: None,
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
});

static GC_G_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"table_f2_point_cache".as_ptr(),
    oldest: Some(sift_rs_gc_g_oldest),
    evict_one: Some(sift_rs_gc_g_evict_one),
    evict_all: None,
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
});

static GC_F_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"table_f2_frame_cache".as_ptr(),
    oldest: Some(sift_rs_gc_f_oldest),
    evict_one: Some(sift_rs_gc_f_evict_one),
    evict_all: Some(sift_rs_gc_f_evict_all),
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
});

static GC_B_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"table_f2_row_pack_cache".as_ptr(),
    oldest: Some(sift_rs_gc_b_oldest),
    evict_one: Some(sift_rs_gc_b_evict_one),
    evict_all: Some(sift_rs_gc_b_evict_all),
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
});

#[derive(Copy, Clone)]
struct CacheCxState {
    cc_cx: *mut c_void,
    gc_inval_reg: bool,
    gc_g_cx: *mut c_void,
    gc_f_cx: *mut c_void,
    gc_fu_cx: *mut c_void,
    gc_b_cx: *mut c_void,
    gc_bu_cx: *mut c_void,
    gc_bu_blk: *mut c_void,
}

thread_local! {
    static CACHE_CX: Cell<CacheCxState> = const {
        Cell::new(CacheCxState {
            cc_cx: ptr::null_mut(),
            gc_inval_reg: false,
            gc_g_cx: ptr::null_mut(),
            gc_f_cx: ptr::null_mut(),
            gc_fu_cx: ptr::null_mut(),
            gc_b_cx: ptr::null_mut(),
            gc_bu_cx: ptr::null_mut(),
            gc_bu_blk: ptr::null_mut(),
        })
    };
}

unsafe extern "C" fn cc_uc_pd_gone(_arg: *mut c_void) {
    sift_rs_cc_uncached_gone(false);
}
unsafe extern "C" fn cc_uc_cd_gone(_arg: *mut c_void) {
    sift_rs_cc_uncached_gone(true);
}
unsafe extern "C" fn gc_fu_gone(_arg: *mut c_void) {
    let mut s = CACHE_CX.get();
    s.gc_fu_cx = ptr::null_mut();
    CACHE_CX.set(s);
    sift_rs_gc_f_unkept_gone();
}
unsafe extern "C" fn gc_bu_gone(_arg: *mut c_void) {
    let mut s = CACHE_CX.get();
    s.gc_bu_blk = ptr::null_mut();
    s.gc_bu_cx = ptr::null_mut();
    CACHE_CX.set(s);
}

fn ensure_gc_inval() {
    let mut s = CACHE_CX.get();
    if !s.gc_inval_reg {
        unsafe { sift_f2_invalidator_register(sift_rs_gc_invalidate_all) };
        s.gc_inval_reg = true;
        CACHE_CX.set(s);
    }
}

unsafe fn init_cache_kind(
    name: &core::ffi::CStr,
    kind: *const CCacheKind,
    with_inval: bool,
) -> *mut c_void {
    let mut cx = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_rs_r3_cache_create_context(name.as_ptr(), &mut cx, &mut eb) };
    unsafe { sift_cache_register(kind) };
    if with_inval {
        ensure_gc_inval();
    }
    cx
}

unsafe fn make_unkept_cx(
    name: &core::ffi::CStr,
    cb: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut c_void, SiftError> {
    let cx = crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt(unsafe { sift_f2_pg_top_xact_cx() }, name)?;
    host_try(|eb| unsafe {
        sift_host_mcxt_register_cb(cx.cast::<HostMemCtx>(), cb, ptr::null_mut(), eb)
    })?;
    Ok(cx)
}

unsafe fn pin_key_base(
    rel: *mut c_void,
    pin: *mut c_void,
    uc: *mut bool,
    rh: *mut u32,
) -> (RelFileLocator, u64, u32) {
    let mut cloc = CRelFileLocator::default();
    unsafe { sift_f2_pg_rel_info(rel, &mut cloc, ptr::null_mut(), rh, ptr::null_mut()) };
    let p = unsafe { &*pin.cast::<CSiftF2PartPin>() };
    unsafe { *uc = p.uncached };
    let loc = RelFileLocator {
        spc_oid: cloc.spc_oid,
        db_oid: cloc.db_oid,
        rel_number: cloc.rel_number,
    };
    (loc, p.part_gen, p.desc.header_blk)
}

pub(crate) unsafe fn cc_init_host() {
    let cx = unsafe { init_cache_kind(c"sift cache f2 table chains", &CC_KIND.0, false) };
    let mut s = CACHE_CX.get();
    s.cc_cx = cx;
    CACHE_CX.set(s);
    unsafe { sift_f2_invalidator_register(sift_rs_cc_invalidate) };
}

pub(crate) unsafe fn cc_adopt_uncached(cx: *mut c_void, is_cd: bool) {
    let mut eb = SiftErrBuf::zeroed();
    let cb: unsafe extern "C" fn(*mut c_void) = if is_cd { cc_uc_cd_gone } else { cc_uc_pd_gone };
    let _ = unsafe {
        sift_host_mcxt_register_cb(cx.cast::<HostMemCtx>(), cb, ptr::null_mut(), &mut eb)
    };
    unsafe { sift_cache_adopt_in_raw(cx, sift_f2_pg_top_xact_cx()) };
}

pub(crate) unsafe fn cc_adopt_cached(cx: *mut c_void) {
    let parent = CACHE_CX.get().cc_cx;
    unsafe {
        sift_cache_adopt_in_raw(cx, parent);
        sift_cache_resync_context(cx);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cc_rel_info(
    rel: *mut c_void,
    entry: *const c_void,
    loc_out: *mut RelFileLocator,
    rh_out: *mut u32,
    pid_out: *mut u64,
    mg_out: *mut u64,
    rec_out: *mut bool,
    tb_out: *mut bool,
    blk_out: *mut u32,
    app_out: *mut u64,
) {
    let mut cloc = CRelFileLocator::default();
    let mut flags = 0u8;
    unsafe { sift_f2_pg_rel_info(rel, &mut cloc, ptr::null_mut(), rh_out, &mut flags) };
    let e = unsafe { &*entry.cast::<CSiftPartitionEntry>() };
    let rec = (flags & (1 << 1)) != 0;
    let tb = (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0;
    unsafe {
        *loc_out = RelFileLocator {
            spc_oid: cloc.spc_oid,
            db_oid: cloc.db_oid,
            rel_number: cloc.rel_number,
        };
        *pid_out = e.part_id;
        *mg_out = e.manifest_gen;
        *rec_out = rec;
        *tb_out = tb;
        *blk_out = if tb {
            partentry_disk_tail_blk(e)
        } else {
            e.pend_del_blk
        };
        *app_out = if rec {
            0
        } else {
            sift_part_appends(&cloc, e.part_id as u32)
        };
    }
}

pub(crate) unsafe fn cc_read_pd_head_try(
    rel: *mut c_void,
    entry: *const c_void,
    ver: u64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut tv: CSiftPartTailView = unsafe { zeroed() };
        let ent = unsafe { &*entry.cast::<SiftPartitionEntry>() };
        if ver != 0 {
            part_tail_read_captured_inner(rel, ent, ver, unsafe {
                &mut *ptr::from_mut(&mut tv).cast()
            })?;
        } else {
            part_tail_read_inner(rel, ent, unsafe { &mut *ptr::from_mut(&mut tv).cast() })?;
        }
        unsafe { *out = tv.pd_head };
        Ok(())
    })
}

pub(crate) unsafe fn cc_stamp_read_try(
    rel: *mut c_void,
    blk: u32,
    out: *mut CPageStamp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut buf = 0i32;
        let mut page = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_f2_pg_blk_read_try(rel, blk, BUFFER_LOCK_SHARE, &mut buf, &mut page, eb)
        })?;
        let stamp = unsafe { stamp_of_page(page, blk) };
        unsafe {
            sift_f2_pg_buf_unlock_release(buf);
            *out = stamp;
        }
        Ok(())
    })
}

pub(crate) unsafe fn cc_pd_set_probe_rel(log: *mut c_void, rel: *mut c_void) {
    let l = unsafe { &mut *log.cast::<PendDelLogRs>() };
    if let Some(p) = l.probe.as_mut() {
        p.rel = rel;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cc_pd_load_try(
    rel: *mut c_void,
    entry: *const c_void,
    head: u32,
    cx_out: *mut *mut c_void,
    log_out: *mut *mut c_void,
    stamp_out: *mut CPageStamp,
    is_probe_out: *mut bool,
    stable_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let e = unsafe { &*entry.cast::<CSiftPartitionEntry>() };
        let mut cx = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_f2s3_chk_mcxt_create_try(c"sift cache f2 chain log".as_ptr(), &mut cx, eb)
        })?;
        let res = (|| -> Result<(*mut PendDelLogRs, CPageStamp, bool, bool), SiftError> {
            let per = size_of::<CPendDelRec>()
                + size_of::<i32>()
                + 4 * (size_of::<u64>() + size_of::<i32>());
            let lim = sift_cache_limit_bytes() / per;
            let count = unsafe { sift_pend_del_stamp(rel, e.part_id, head, SIFT_PD_CHAIN_ALL) }
                .count as usize;
            let mut log = Box::new(PendDelLogRs {
                probe: None,
                n: 0,
                ix_rs: ptr::null_mut(),
                deletes: Vec::new(),
            });
            let mut stamp = CPageStamp::default();
            let stable;
            if lim == 0 || count > lim {
                let _ = cd_op(
                    2,
                    &mut CSiftF2PgIo {
                        a: 4,
                        b: 23,
                        ..Default::default()
                    },
                );
                #[cfg(feature = "testing")]
                unsafe {
                    sift_pend_del_reads += 1;
                }
                let mut probe = Box::new(PendingProbe {
                    rel,
                    part_id: e.part_id as u32,
                    rs: unsafe { sift_rs_pend_probe_new() }.cast(),
                    nresult: 0,
                    pair: [CPendDelRec {
                        tid: 0,
                        xmax: 0,
                        cmax: 0,
                    }; 2],
                });
                let mut reverse = false;
                let mut npages = 0u32;
                let mut blk = head;
                while blk != INVALID_BLOCK_NUMBER {
                    let mut buf = 0i32;
                    host_try(|eb| unsafe {
                        sift_f2_pg_pd_lock_page_try(rel, blk, probe.part_id, &mut buf, eb)
                    })?;
                    let page = unsafe { sift_f2_pg_buf_page(buf) };
                    let pd = unsafe { &*page.add(SIFT_PAGE_HDR_SIZE).cast::<PendDelPageHdr>() };
                    let used = usize::from(unsafe { page_used(page) });
                    let held =
                        used.saturating_sub(size_of::<PendDelPageHdr>()) / size_of::<CPendDelRec>();
                    let recs = unsafe {
                        page.add(SIFT_PAGE_HDR_SIZE + size_of::<PendDelPageHdr>())
                            .cast::<CPendDelRec>()
                    };
                    let why = unsafe {
                        sift_rs_pend_probe_page(probe.rs.cast(), blk, recs.cast(), held, pd.nrecs)
                    };
                    let flags = pd.flags;
                    let next = pd.next_blk;
                    let st = unsafe { stamp_of_page(page, blk) };
                    unsafe { sift_f2_pg_buf_unlock_release(buf) };
                    if !why.is_null() {
                        let msg = std::ffi::CString::new(format!(
                            "{} on block {}.",
                            unsafe { cstr_str(why) },
                            blk
                        ))
                        .unwrap_or_default();
                        cd_op(
                            2,
                            &mut CSiftF2PgIo {
                                p0: rel,
                                a: 6,
                                b: 0,
                                cp0: msg.as_ptr().cast(),
                                ..Default::default()
                            },
                        )?;
                    }
                    if npages == 0 {
                        reverse = (flags & SIFT_PEND_DEL_REV) != 0;
                    }
                    npages += 1;
                    if !reverse || npages == 1 {
                        stamp = st;
                    }
                    blk = next;
                }
                unsafe {
                    sift_rs_pend_probe_seal(probe.rs.cast(), reverse);
                    sift_f2_pg_point(c"sift-pend-del-loaded".as_ptr());
                }
                log.probe = Some(probe);
                stable = true;
            } else {
                let mut is_stable = false;
                for tr in 1..=4 {
                    host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
                    let mut n: c_int = 0;
                    let mut pgs: *mut u32 = ptr::null_mut();
                    let mut np: c_int = 0;
                    let mut recs: *mut CPendDelRec = ptr::null_mut();
                    host_try(|eb| unsafe {
                        sift_r3_pend_del_read_chain(
                            rel,
                            e.part_id,
                            head,
                            ptr::null_mut(),
                            &mut n,
                            &mut pgs,
                            &mut np,
                            ptr::null_mut(),
                            false,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            &mut recs,
                            eb,
                        )
                    })?;
                    let last_blk = if np > 0 && !pgs.is_null() {
                        unsafe { *pgs.add((np - 1) as usize) }
                    } else {
                        head
                    };
                    if !pgs.is_null() {
                        unsafe { crate::f2d_storage_ffi::abi::pg_free(pgs.cast()) };
                    }
                    let mut buf = 0i32;
                    let mut page = ptr::null_mut();
                    host_try(|eb| unsafe {
                        sift_f2_pg_blk_read_try(
                            rel,
                            last_blk,
                            BUFFER_LOCK_SHARE,
                            &mut buf,
                            &mut page,
                            eb,
                        )
                    })?;
                    stamp = unsafe { stamp_of_page(page, last_blk) };
                    unsafe { sift_f2_pg_buf_unlock_release(buf) };
                    unsafe { sift_f2_pg_point(c"sift-pend-del-loaded".as_ptr()) };
                    is_stable =
                        unsafe { sift_pend_del_stamp(rel, e.part_id, head, SIFT_PD_CHAIN_ALL) }
                            .count
                            == n as u64;
                    if is_stable || tr == 4 {
                        log.n = n;
                        if n > 0 && !recs.is_null() {
                            log.deletes =
                                unsafe { core::slice::from_raw_parts(recs, n as usize) }.to_vec();
                        }
                        if !recs.is_null() {
                            unsafe { crate::f2d_storage_ffi::abi::pg_free(recs.cast()) };
                        }
                        break;
                    }
                    if !recs.is_null() {
                        unsafe { crate::f2d_storage_ffi::abi::pg_free(recs.cast()) };
                    }
                }
                log.ix_rs = unsafe { sift_rs_f2_rowix_new() };
                for (i, rec) in log.deletes.iter().enumerate() {
                    let sk = (rec.tid & SIFT_PD_TID_SUCC) != 0;
                    unsafe {
                        sift_rs_f2_rowix_push(log.ix_rs, rec.tid & SIFT_PD_TID_MASK, i as c_int, sk)
                    };
                }
                stable = is_stable;
            }
            let is_probe = log.probe.is_some();
            let raw = crate::r3_tbl2_ffi::pg_leaf::register_mcxt_drop_box(cx, drop_pd_log_cb, log)?;
            Ok((raw, stamp, is_probe, stable))
        })();
        match res {
            Ok((raw, stamp, is_probe, stable)) => {
                unsafe {
                    *cx_out = cx;
                    *log_out = raw.cast();
                    *stamp_out = stamp;
                    *is_probe_out = is_probe;
                    *stable_out = stable;
                }
                Ok(())
            }
            Err(e) => {
                unsafe { pg_mcxt_delete(cx) };
                Err(e)
            }
        }
    })
}

pub(crate) unsafe fn cc_tv_info(tv: *const c_void, seq_out: *mut u64) {
    unsafe { *seq_out = (*tv.cast::<CSiftPartTailView>()).tail_seq };
}

pub(crate) unsafe fn cc_cd_watch_matches(
    log: *const c_void,
    entry: *const c_void,
    tv: *const c_void,
) -> bool {
    let l = unsafe { &*log.cast::<ColDeltaLogRs>() };
    let e = unsafe { &*entry.cast::<CSiftPartitionEntry>() };
    let t = unsafe { &*tv.cast::<CSiftPartTailView>() };
    let a: CSiftColDeltaAnchor = unsafe { core::ptr::read(ptr::from_ref(&t.col_delta).cast()) };
    let m = unsafe {
        sift_rs_col_delta_watch_matches_fields(
            &l.watch,
            e.manifest_blk,
            e.manifest_gen,
            partentry_disk_tail_blk(e),
            a.delta_head_blkno,
            c_int::from(a.npages),
        )
    };
    if m {
        unsafe { sift_f2_pg_gate(SIFT_F2_GATE_CD_LOG) };
    }
    m
}

unsafe extern "C" fn cc_cd_idx_pg_cb(
    arg: *mut c_void,
    _blk: u32,
    page: *const c_char,
    from: u32,
) -> bool {
    let l = unsafe { &mut *arg.cast::<ColDeltaLogRs>() };
    let p_bytes = page.cast::<u8>();
    let used = usize::from(unsafe { page_used(p_bytes) });
    let start = if from != 0 {
        unsafe { p_bytes.add(SIFT_PAGE_HDR_SIZE + from as usize) }
    } else {
        unsafe {
            p_bytes.add(
                SIFT_PAGE_HDR_SIZE
                    + size_of::<crate::r3_f2_fm_ffi::col_delta_core::CSiftColDeltaPageData>(),
            )
        }
    };
    let end = unsafe { p_bytes.add(SIFT_PAGE_HDR_SIZE + used) };
    let mut recs: CSiftColDeltaRecs = unsafe { zeroed() };
    let mut rec_ptr: *const u8 = ptr::null();
    let mut h: CSiftColDeltaEntryHdr = unsafe { zeroed() };
    unsafe { sift_col_delta_recs_init_hdrs(&mut recs, start, end) };
    if l.ix_rs.is_null() {
        l.ix_rs = unsafe { sift_rs_f2_rowix_new() };
    }
    while unsafe { sift_col_delta_recs_next(&mut recs, &mut rec_ptr, ptr::from_mut(&mut h).cast()) }
    {
        let tid = h.tid() & SIFT_PD_TID_MASK;
        let idx = l.n;
        l.headers.push(h);
        l.n += 1;
        unsafe { sift_rs_f2_rowix_push(l.ix_rs, tid, idx, false) };
    }
    CHAIN_CACHE_PAGES.fetch_add(1, Ordering::Relaxed);
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2_pg_check_interrupts_try(&mut eb) };
    if st != SiftStatus::Ok {
        l.err = Some(crate::guard::err_from_buf(st, &eb));
        return false;
    }
    true
}

pub(crate) unsafe fn cc_cd_follow_try(
    rel: *mut c_void,
    entry: *const c_void,
    tv: *const c_void,
    cx: *mut c_void,
    log: *mut c_void,
    ext_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let l = unsafe { &mut *log.cast::<ColDeltaLogRs>() };
        let e = unsafe { &*entry.cast::<CSiftPartitionEntry>() };
        let t = unsafe { &*tv.cast::<CSiftPartTailView>() };
        let a: CSiftColDeltaAnchor = unsafe { core::ptr::read(ptr::from_ref(&t.col_delta).cast()) };
        let mut dr = CSiftColDeltaDiskReader {
            rel,
            part_id: e.part_id as u32,
            snap_manifest_ver: 0,
            head_mask: ptr::null_mut(),
        };
        let reader = unsafe { sift_col_delta_disk_reader(&mut dr) };
        let mut r: CSiftColDeltaWatchRead = unsafe { zeroed() };
        let mut ext = false;
        let old = unsafe { sift_r3_mcxt_switch(cx) };
        let res = host_try(|eb| unsafe {
            sift_rs_watch_read_run(
                e.manifest_blk,
                e.manifest_gen,
                partentry_disk_tail_blk(e),
                ptr::from_ref(&a).cast(),
                t.cd_entries.cast(),
                &l.watch,
                ptr::null(),
                ptr::from_ref(&reader).cast(),
                sift_pg_cd_watch_read_page_try,
                sift_pg_cd_watch_visit_try,
                cc_cd_idx_pg_cb as *mut c_void,
                log,
                &mut r,
                &mut ext,
                eb,
            )
        });
        if res.is_ok() && l.err.is_none() && ext {
            unsafe {
                sift_rs_col_delta_watch_set(&mut l.watch, c_int::from(a.npages), &r);
                sift_col_delta_watch_release(&mut r);
            }
        }
        unsafe { sift_r3_mcxt_switch(old) };
        if let Some(e) = l.err.take() {
            return Err(e);
        }
        res?;
        if ext {
            unsafe { sift_cache_resync_context(cx) };
        }
        unsafe { *ext_out = ext };
        Ok(())
    })
}
