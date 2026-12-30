use crate::common::SyncCacheKind;
use crate::host::sift_part_appends;
use sift_pg_base::zero::FromZeros;
mod gcache;
mod row_index;
use self::row_index::{PgRowIndex, cx_resize_array};
use crate::cd::api_io::CSiftColDeltaDiskReader;
use crate::cd::compact::{CSiftColDeltaBatch, CSiftColDeltaEntryHdr};
use crate::cd::watch::{
    CSiftColDeltaWatchRead, WatchReadRunReq, sift_col_delta_watch_release,
    sift_rs_col_delta_watch_matches_fields, sift_rs_col_delta_watch_set, sift_rs_walk_reverse_run,
    sift_rs_watch_read_run,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::col_delta_abi::CSiftColDeltaWatch;
use crate::common::{INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR};
use crate::f2::chain_cache::{
    CPageStamp, sift_rs_cc_evict_one, sift_rs_cc_invalidate, sift_rs_cc_oldest,
    sift_rs_cc_uncached_gone,
};
use crate::f2::gcache::{
    BKey, FKey, GKey, SIFT_CELL_F8, sift_rs_gc_b_evict_all, sift_rs_gc_b_evict_one,
    sift_rs_gc_b_oldest, sift_rs_gc_f_evict_all, sift_rs_gc_f_evict_one, sift_rs_gc_f_oldest,
    sift_rs_gc_f_unkept_gone, sift_rs_gc_g_evict_one, sift_rs_gc_g_oldest,
    sift_rs_gc_invalidate_all,
};
use crate::host::{
    locate_checked_packed_res, part_tail_read_captured_inner, part_tail_read_inner,
    partentry_disk_tail_blk, pg_mcxt_delete, sift_cache_adopt_in_raw, sift_cache_free,
    sift_cache_limit_bytes, sift_cache_register, sift_cache_resync_context, sift_cache_tick,
    sift_col_delta_recs_init_hdrs, sift_col_delta_recs_next, sift_f2_gbuf_bytes, sift_f2_gbuf_ref,
    sift_f2_gbuf_unref, sift_f2_pg_blk_read_try, sift_f2_pg_buf_page,
    sift_f2_pg_buf_unlock_release, sift_f2_pg_check_interrupts_try, sift_f2s3_chk_mcxt_create_try,
    sift_mem_trim_if_free, sift_pend_del_stamp, sift_r3_pend_del_read_chain,
    sift_rs_col_delta_page_summary, sift_rs_granule_frame_f8, sift_rs_granule_frame_ref,
    sift_rs_granule_frame_str, sift_rs_r3_cache_create_context,
};
pub use crate::leaf::cache::gcache::*;
use crate::leaf::{
    CSiftF2PgIo, SIFT_PD_TID_SUCC, pd_lock_page, sift_f2_pg_gate, sift_f2_pg_point,
    sift_f2_pg_rel_info, sift_f2_pg_top_xact_cx,
};
use crate::row::orch::row_pack_read_block_rs;
use crate::types::{
    CCacheKind, CPendDelRec, CSiftColDeltaRecs, CSiftF2GranuleBuf, CSiftF2Loc, CSiftF2PartPin,
    CSiftPartTailView, CSiftPartitionEntry, SIFT_PARTENTRY_TAIL_BACKED, SIFT_PD_CHAIN_ALL,
    sift_host_mcxt_register_cb,
};
use core::cell::{Cell, RefCell};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::c::{sift_host_alloc, sift_host_free};
use sift_shm::RelFileLocator;
use sift_table_f2::pending_probe::{PageFault, PendDelRec, PendingProbe};
use sift_table_f2::row_index::{Delete, probe_delete};
const SIFT_F2_GATE_CD_LOG: c_int = 38;
use crate::common::SIFT_PAGE_HDR_SIZE;
use sift_pg_base::abi::consts_shared::SIFT_PEND_DEL_REV;
const SIFT_PAGE_CRC_OFF: usize = 8;
const SIFT_FRAME_ROWS: usize = 256;
const SIFT_PAGE_OPAQUE_SIZE: usize = 32;
use sift_pg_base::abi::consts::BUFFER_LOCK_SHARE;
#[cfg(feature = "testing")]
unsafe extern "C" {
    static mut sift_pend_del_reads: u64;
}
static CHAIN_CACHE_PAGES: AtomicU64 = AtomicU64::new(0);
pub fn bump_chain_cache_pages() {
    CHAIN_CACHE_PAGES.fetch_add(1, Ordering::Relaxed);
}
#[cfg(feature = "testing")]
pub extern "C" fn sift_rs_test_chain_cache_pages() -> i64 {
    CHAIN_CACHE_PAGES.load(Ordering::Relaxed) as i64
}
use crate::common::sift_f2_invalidator_register;
use crate::leaf::cd_disk::sift_col_delta_safe_cddir_entries;
use crate::leaf::cd_exec::sift_col_delta_disk_reader;
use crate::leaf::cd_fold::{
    cd_walk_rev_read_try as sift_pg_cd_walk_rev_read_try,
    cd_walk_rev_visit_try as sift_pg_cd_walk_rev_visit_try,
    cd_watch_read_page_try as sift_pg_cd_watch_read_page_try,
    cd_watch_visit_try as sift_pg_cd_watch_visit_try,
};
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
    let pd_lower = unsafe { page.add(12).cast::<u16>().read_unaligned() };
    pd_lower.saturating_sub(SIFT_PAGE_HDR_SIZE as u16)
}
#[inline]
unsafe fn stamp_of_page(page: *const u8, blk: u32) -> CPageStamp {
    unsafe {
        let (lsn_hi, lsn_lo) = (
            page.cast::<u32>().read_unaligned(),
            page.add(4).cast::<u32>().read_unaligned(),
        );
        let lsn = (u64::from(lsn_hi) << 32) | u64::from(lsn_lo);
        let pd_special = page.add(16).cast::<u16>().read_unaligned() as usize;
        let opaque = &*page.add(pd_special).cast::<SiftPageOpaquePrefix>();
        let used = page_used(page);
        let crc = page
            .add(SIFT_PAGE_HDR_SIZE + SIFT_PAGE_CRC_OFF)
            .cast::<u32>()
            .read_unaligned();
        CPageStamp {
            blk,
            page_gen: opaque.page_gen,
            lsn,
            used,
            crc,
        }
    }
}
struct PgProbe {
    rel: *mut HostRel,
    part_id: u32,
    probe: PendingProbe,
}
struct PendDelLogRs {
    probe: Option<Box<PgProbe>>,
    n: c_int,
    ix: PgRowIndex,
    deletes: *mut CPendDelRec,
}
struct ColDeltaLogRs {
    cx: *mut HostMemCtx,
    watch: CSiftColDeltaWatch,
    n: c_int,
    room: c_int,
    ix: PgRowIndex,
    headers: *mut CSiftColDeltaEntryHdr,
    err: Option<SiftError>,
}
impl PendDelLogRs {
    unsafe fn chains(&self) -> sift_table_f2::row_index::RowChains<'_, CPendDelRec> {
        let records = unsafe { sift_pg_base::guard::opt_slice(self.deletes, self.n as usize) };
        unsafe { self.ix.chains(records, |d| d.tid) }
    }
}
impl ColDeltaLogRs {
    unsafe fn chains(&self) -> sift_table_f2::row_index::RowChains<'_, CSiftColDeltaEntryHdr> {
        let records = unsafe { sift_pg_base::guard::opt_slice(self.headers, self.n as usize) };
        unsafe { self.ix.chains(records, CSiftColDeltaEntryHdr::tid) }
    }
}
fn report_chain_corruption(
    rel: *mut HostRel,
    message: &core::ffi::CStr,
) -> Result<(), sift_host::SiftError> {
    crate::leaf::cd_report_err(rel, 0, message.as_ptr())
}
pub(crate) unsafe fn find_pending_delete(
    log: *const u8,
    tid: u64,
    mut accept: impl FnMut(u32, u32) -> Result<bool, SiftError>,
) -> Result<Option<Delete>, SiftError> {
    let Some(log) = (unsafe { log.cast::<PendDelLogRs>().cast_mut().as_mut() }) else {
        return Ok(None);
    };
    if let Some(p) = log.probe.as_deref_mut() {
        crate::leaf::cd_visit_id(24);
        return probe_delete(
            &mut p.probe,
            tid,
            |probe, blk, held| {
                let Ok(buf) = pd_lock_page(p.rel, blk, p.part_id) else {
                    return false;
                };
                unsafe {
                    let page = sift_f2_pg_buf_page(buf);
                    let recs = page
                        .add(SIFT_PAGE_HDR_SIZE + size_of::<PendDelPageHdr>())
                        .cast::<PendDelRec>();
                    probe.load(sift_pg_base::guard::opt_slice(recs, held));
                    sift_f2_pg_buf_unlock_release(buf);
                }
                true
            },
            |xmax, cmax| {
                let found = accept(xmax, cmax)?;
                if !found {
                    crate::leaf::cd_visit_id(24);
                }
                Ok(found)
            },
        );
    }
    let chains = unsafe { log.chains() };
    for (i, rec) in chains.matching(tid) {
        if accept(rec.xmax, rec.cmax)? {
            let next = chains.records.get(i + 1).map(|r| r.tid);
            return Ok(Some(Delete::new(rec.tid, rec.xmax, rec.cmax, next)));
        }
    }
    Ok(None)
}
pub(crate) unsafe fn visit_col_delta(
    log: *const u8,
    tid: u64,
    mut visit: impl FnMut(&CSiftColDeltaEntryHdr) -> bool,
) {
    let log = unsafe { &*log.cast::<ColDeltaLogRs>() };
    let chains = unsafe { log.chains() };
    for (_, header) in chains.matching(tid) {
        if visit(header) {
            break;
        }
    }
}
/* ---- Chain Cache host hooks ---- */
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
    cc_cx: *mut HostMemCtx,
    gc_inval_reg: bool,
    gc_g_cx: *mut HostMemCtx,
    gc_f_cx: *mut HostMemCtx,
    gc_fu_cx: *mut HostMemCtx,
    gc_b_cx: *mut HostMemCtx,
    gc_bu_cx: *mut HostMemCtx,
    gc_bu_blk: *mut u8,
}
sift_pg_base::pg_backend_local! {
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
fn init_cache_kind(name: &core::ffi::CStr, kind: &CCacheKind, with_inval: bool) -> *mut u8 {
    unsafe {
        let mut cx = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let _ = sift_rs_r3_cache_create_context(name.as_ptr(), &mut cx, &mut eb);
        sift_cache_register(kind);
        if with_inval {
            ensure_gc_inval();
        }
        cx.cast()
    }
}
unsafe fn make_unkept_cx(
    name: &core::ffi::CStr,
    cb: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut c_void, SiftError> {
    let cx = crate::leaf::alloc_mcxt(unsafe { sift_f2_pg_top_xact_cx().cast() }, name)?;
    unsafe {
        sift_pg_base::host_result!(sift_host_mcxt_register_cb(
            cx.cast::<HostMemCtx>(),
            cb,
            ptr::null_mut()
        ))
    }?;
    Ok(cx)
}
unsafe fn pin_key_base(
    rel: *mut HostRel,
    pin: *mut u8,
    uc: &mut bool,
    rh: *mut u32,
) -> (RelFileLocator, u64, u32) {
    unsafe {
        let mut cloc = CRelFileLocator::default();
        sift_f2_pg_rel_info(rel, &mut cloc, ptr::null_mut(), rh, ptr::null_mut());
        let p = &*pin.cast::<CSiftF2PartPin>();
        *uc = p.uncached;
        let loc = RelFileLocator {
            spc_oid: cloc.spc_oid,
            db_oid: cloc.db_oid,
            rel_number: cloc.rel_number,
        };
        (loc, p.part_gen, p.desc.header_blk)
    }
}
pub unsafe fn cc_init_host() {
    let cx = init_cache_kind(c"sift cache f2 table chains", &CC_KIND.0, false);
    let mut s = CACHE_CX.get();
    s.cc_cx = cx.cast();
    CACHE_CX.set(s);
    unsafe { sift_f2_invalidator_register(sift_rs_cc_invalidate) };
}
pub unsafe fn cc_adopt_uncached(cx: *mut HostMemCtx, is_cd: bool) {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let cb: unsafe extern "C" fn(*mut c_void) =
            if is_cd { cc_uc_cd_gone } else { cc_uc_pd_gone };
        let _ = sift_host_mcxt_register_cb(cx, cb, ptr::null_mut(), &mut eb);
        sift_cache_adopt_in_raw(cx, sift_f2_pg_top_xact_cx().cast());
    }
}
pub unsafe fn cc_adopt_cached(cx: *mut HostMemCtx) {
    let parent = CACHE_CX.get().cc_cx;
    unsafe {
        sift_cache_adopt_in_raw(cx, parent);
        sift_cache_resync_context(cx);
    }
}
#[derive(Copy, Clone, Debug)]
pub struct CcRawRelInfo {
    pub loc: RelFileLocator,
    pub relhash: u32,
    pub part_id: u64,
    pub mgen: u64,
    pub recovery: bool,
    pub tail_backed: bool,
    pub tail_or_pd: u32,
    pub appends: u64,
}
pub unsafe fn cc_rel_info(rel: *mut HostRel, entry: *const u8) -> CcRawRelInfo {
    unsafe {
        let (mut cloc, mut relhash, mut flags) = (CRelFileLocator::default(), 0u32, 0u8);
        sift_f2_pg_rel_info(rel, &mut cloc, ptr::null_mut(), &mut relhash, &mut flags);
        let e = &*entry.cast::<CSiftPartitionEntry>();
        let recovery = (flags & (1 << 1)) != 0;
        let tail_backed = (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0;
        CcRawRelInfo {
            loc: RelFileLocator {
                spc_oid: cloc.spc_oid,
                db_oid: cloc.db_oid,
                rel_number: cloc.rel_number,
            },
            relhash,
            part_id: e.part_id,
            mgen: e.manifest_gen,
            recovery,
            tail_backed,
            tail_or_pd: if tail_backed {
                partentry_disk_tail_blk(e)
            } else {
                e.pend_del_blk
            },
            appends: if recovery {
                0
            } else {
                sift_part_appends(&cloc, e.part_id as u32)
            },
        }
    }
}
pub unsafe fn cc_read_pd_head_try(
    rel: *mut HostRel,
    entry: *const u8,
    ver: u64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        let ent = &*entry.cast::<SiftPartitionEntry>();
        if ver != 0 {
            part_tail_read_captured_inner(rel, ent, ver, &mut *ptr::from_mut(&mut tv))?;
        } else {
            part_tail_read_inner(rel, ent, &mut *ptr::from_mut(&mut tv))?;
        }
        *out = tv.pd_head;
        Ok(())
    }
}
pub unsafe fn cc_stamp_read_try(
    rel: *mut HostRel,
    blk: u32,
    out: &mut CPageStamp,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut buf, mut page) = (0i32, ptr::null_mut());
        (sift_f2_pg_blk_read_try(rel, blk, BUFFER_LOCK_SHARE, &mut buf, &mut page))?;
        let stamp = stamp_of_page(page, blk);
        sift_f2_pg_buf_unlock_release(buf);
        *out = stamp;
        Ok(())
    }
}
pub unsafe fn cc_pd_set_probe_rel(log: *mut u8, rel: *mut HostRel) {
    let l = unsafe { &mut *log.cast::<PendDelLogRs>() };
    if let Some(p) = l.probe.as_mut() {
        p.rel = rel;
    }
}
#[derive(Copy, Clone, Debug)]
pub struct CcPdLoaded {
    pub cx: *mut HostMemCtx,
    pub log: *mut u8,
    pub stamp: CPageStamp,
    pub is_probe: bool,
    pub stable: bool,
}
pub unsafe fn cc_pd_load_try(
    rel: *mut HostRel,
    entry: *const u8,
    head: u32,
) -> Result<CcPdLoaded, sift_host::SiftError> {
    unsafe {
        let e = &*entry.cast::<CSiftPartitionEntry>();
        let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_f2s3_chk_mcxt_create_try(c"sift cache f2 chain log".as_ptr(), output, eb)
        })?;
        let res = (|| -> Result<(*mut PendDelLogRs, CPageStamp, bool, bool), SiftError> {
            let per = size_of::<CPendDelRec>()
                + size_of::<i32>()
                + 4 * (size_of::<u64>() + size_of::<i32>());
            let lim = sift_cache_limit_bytes() / per;
            let count = sift_pend_del_stamp(rel, e.part_id, head, SIFT_PD_CHAIN_ALL).count as usize;
            let mut log = Box::new(PendDelLogRs {
                probe: None,
                n: 0,
                ix: PgRowIndex::empty(),
                deletes: ptr::null_mut(),
            });
            let mut stamp = crate::f2::chain_cache::CPageStamp::default();
            let stable;
            if lim == 0 || count > lim {
                crate::leaf::cd_visit_id(23);
                #[cfg(feature = "testing")]
                {
                    sift_pend_del_reads += 1;
                }
                let mut probe = Box::new(PgProbe {
                    rel,
                    part_id: e.part_id as u32,
                    probe: PendingProbe::default(),
                });
                let mut reverse = false;
                let mut npages = 0u32;
                let mut blk = head;
                while blk != INVALID_BLOCK_NUMBER {
                    let buf = pd_lock_page(rel, blk, probe.part_id)?;
                    let page = sift_f2_pg_buf_page(buf);
                    let pd = &*page.add(SIFT_PAGE_HDR_SIZE).cast::<PendDelPageHdr>();
                    let used = usize::from(page_used(page));
                    let held =
                        used.saturating_sub(size_of::<PendDelPageHdr>()) / size_of::<CPendDelRec>();
                    let recs = page
                        .add(SIFT_PAGE_HDR_SIZE + size_of::<PendDelPageHdr>())
                        .cast::<CPendDelRec>();
                    let records = sift_pg_base::guard::opt_slice(recs.cast::<PendDelRec>(), held);
                    let result = probe.probe.push_page(blk, records, pd.nrecs);
                    let flags = pd.flags;
                    let next = pd.next_blk;
                    let st = stamp_of_page(page, blk);
                    sift_f2_pg_buf_unlock_release(buf);
                    if let Err(fault) = result {
                        let why = match fault {
                            PageFault::Pair => "Invalid pending delete pair",
                            PageFault::Run => "Invalid pending delete run",
                            PageFault::Count => "Invalid pending delete count",
                        };
                        let msg = std::ffi::CString::new(format!("{why} on block {blk}."))
                            .unwrap_or_default();
                        report_chain_corruption(rel, &msg)?;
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
                probe.probe.seal(reverse);
                sift_f2_pg_point(c"sift-pend-del-loaded".as_ptr());
                log.probe = Some(probe);
                stable = true;
            } else {
                let mut is_stable = false;
                let _mcxt_guard = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                for tr in 1..=4 {
                    crate::leaf::check_interrupts()?;
                    let mut n: c_int = 0;
                    let mut pgs = ptr::null_mut();
                    let mut np: c_int = 0;
                    let mut recs = ptr::null_mut();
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
                    )?;
                    let last_blk = if np > 0 && !pgs.is_null() {
                        *pgs.add((np - 1) as usize)
                    } else {
                        head
                    };
                    if !pgs.is_null() {
                        crate::host::pg_free(pgs.cast());
                    }
                    let mut buf = 0i32;
                    let mut page = ptr::null_mut();
                    sift_f2_pg_blk_read_try(rel, last_blk, BUFFER_LOCK_SHARE, &mut buf, &mut page)?;
                    stamp = stamp_of_page(page, last_blk);
                    sift_f2_pg_buf_unlock_release(buf);
                    sift_f2_pg_point(c"sift-pend-del-loaded".as_ptr());
                    is_stable = sift_pend_del_stamp(rel, e.part_id, head, SIFT_PD_CHAIN_ALL).count
                        == n as u64;
                    if is_stable || tr == 4 {
                        log.n = n;
                        log.deletes = recs;
                        break;
                    }
                    if !recs.is_null() {
                        crate::host::pg_free(recs.cast());
                    }
                }
                let count = log.n.max(0) as usize;
                let deletes = sift_pg_base::guard::opt_slice(log.deletes, count);
                let tids = deletes
                    .iter()
                    .map(|d| (d.tid & SIFT_PD_TID_SUCC == 0).then_some(d.tid));
                log.ix.reserve(cx, count, tids)?;
                stable = is_stable;
            }
            let is_probe = log.probe.is_some();
            let (raw, _) = sift_pg_base::pg::mcxt::pg_own_box(cx, *log)?;
            Ok((raw, stamp, is_probe, stable))
        })();
        match res {
            Ok((raw, stamp, is_probe, stable)) => Ok(CcPdLoaded {
                cx,
                log: raw.cast(),
                stamp,
                is_probe,
                stable,
            }),
            Err(e) => {
                pg_mcxt_delete(cx);
                Err(e)
            }
        }
    }
}
pub unsafe fn cc_tv_info(tv: *const u8, seq_out: &mut u64) {
    unsafe { *seq_out = (*tv.cast::<CSiftPartTailView>()).tail_seq };
}
pub unsafe fn cc_cd_watch_matches(log: *const u8, entry: *const u8, tv: *const u8) -> bool {
    unsafe {
        let (l, e, t) = (
            &*log.cast::<ColDeltaLogRs>(),
            &*entry.cast::<CSiftPartitionEntry>(),
            &*tv.cast::<CSiftPartTailView>(),
        );
        let a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&t.col_delta).cast());
        let m = sift_rs_col_delta_watch_matches_fields(
            &l.watch,
            e.manifest_blk,
            e.manifest_gen,
            partentry_disk_tail_blk(e),
            a.delta_head_blkno,
            c_int::from(a.npages),
        );
        if m {
            sift_f2_pg_gate(SIFT_F2_GATE_CD_LOG);
        }
        m
    }
}
unsafe extern "C" fn cc_cd_idx_pg_cb(
    arg: *mut c_void,
    _blk: u32,
    page: *const c_char,
    from: u32,
) -> bool {
    unsafe {
        let l = &mut *arg.cast::<ColDeltaLogRs>();
        let p_bytes = page.cast::<u8>();
        let used = usize::from(page_used(p_bytes));
        let start = if from != 0 {
            p_bytes.add(SIFT_PAGE_HDR_SIZE + from as usize)
        } else {
            p_bytes.add(SIFT_PAGE_HDR_SIZE + size_of::<crate::types::CSiftColDeltaPageData>())
        };
        let end = p_bytes.add(SIFT_PAGE_HDR_SIZE + used);
        let mut recs: CSiftColDeltaRecs = FromZeros::new_zeroed();
        let mut rec_ptr = ptr::null();
        let mut h: CSiftColDeltaEntryHdr = FromZeros::new_zeroed();
        sift_col_delta_recs_init_hdrs(&mut recs, start, end);
        while sift_col_delta_recs_next(&mut recs, &mut rec_ptr, ptr::from_mut(&mut h).cast()) {
            if l.n == l.room {
                let next_room = (l.room.max(0) as usize).saturating_mul(2).max(16);
                let n_cur = l.n.max(0) as usize;
                match cx_resize_array(l.cx, l.headers, n_cur, next_room) {
                    Ok(p) => l.headers = p,
                    Err(e) => {
                        l.err = Some(e);
                        return false;
                    }
                }
                let headers = sift_pg_base::guard::opt_slice(l.headers, n_cur);
                if let Err(e) =
                    l.ix.reserve(l.cx, next_room, headers.iter().map(|h| Some(h.tid())))
                {
                    l.err = Some(e);
                    return false;
                }
                l.room = next_room as i32;
            }
            let tid = h.tid();
            let idx = l.n;
            *l.headers.add(idx as usize) = h;
            l.n += 1;
            l.ix.add(tid, idx);
        }
        CHAIN_CACHE_PAGES.fetch_add(1, Ordering::Relaxed);
        let mut eb = SiftErrBuf::default();
        let st = sift_f2_pg_check_interrupts_try(&mut eb);
        if st != SiftStatus::Ok {
            l.err = Some(crate::guard::err_from_buf(st, &eb));
            return false;
        }
        true
    }
}
pub unsafe fn cc_cd_follow_try(
    rel: *mut HostRel,
    entry: *const u8,
    tv: *const u8,
    cx: *mut HostMemCtx,
    log: *mut u8,
    ext_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (l, e, t) = (
            &mut *log.cast::<ColDeltaLogRs>(),
            &*entry.cast::<CSiftPartitionEntry>(),
            &*tv.cast::<CSiftPartTailView>(),
        );
        let a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&t.col_delta).cast());
        let mut dr = CSiftColDeltaDiskReader {
            rel,
            part_id: e.part_id as u32,
            snap_manifest_ver: 0,
            head_mask: ptr::null_mut(),
        };
        let reader = sift_col_delta_disk_reader(&mut dr);
        let mut r: CSiftColDeltaWatchRead = FromZeros::new_zeroed();
        let mut ext = false;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let res = run_cd_watch_read(e, &a, t, &reader, log.cast(), &mut r, &mut ext);
        if res.is_ok() && l.err.is_none() && ext {
            sift_rs_col_delta_watch_set(&mut l.watch, c_int::from(a.npages), &r);
            sift_col_delta_watch_release(&mut r);
        }
        drop(_old_mcxt);
        if let Some(e) = l.err.take() {
            return Err(e);
        }
        res?;
        if ext {
            sift_cache_resync_context(cx);
        }
        *ext_out = ext;
        Ok(())
    }
}
fn run_cd_watch_read(
    e: &CSiftPartitionEntry,
    a: &CSiftColDeltaAnchor,
    t: &CSiftPartTailView,
    reader: &crate::cd::dir_cov_pg::CSiftColDeltaPageReader,
    log: *mut ColDeltaLogRs,
    r: &mut CSiftColDeltaWatchRead,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let l = &*log;
        sift_rs_watch_read_run(WatchReadRunReq {
            manifest_blk: e.manifest_blk,
            manifest_gen: e.manifest_gen,
            tail_blk: partentry_disk_tail_blk(e),
            anchor: ptr::from_ref(a),
            entries: t.cd_entries.cast(),
            w: &l.watch,
            prune: ptr::null(),
            reader: ptr::from_ref(reader),
            read_page_try: sift_pg_cd_watch_read_page_try,
            visit_try: sift_pg_cd_watch_visit_try,
            visit_fn: (cc_cd_idx_pg_cb as *mut u8).cast(),
            visit_arg: log.cast(),
            r,
            ok_out,
        })
    }
}
