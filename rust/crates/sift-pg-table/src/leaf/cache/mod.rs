use crate::common::SyncCacheKind;
use crate::host::sift_part_appends;
use sift_f2_wire::page::{PgPageHeader, SIFT_PAGE_CRC_OFF, SIFT_PAGE_DATA_OFFSET, SiftPageOpaque, page_used};
use sift_pg_base::zero::FromZeros;
use sift_table_f2::col_delta::watch::WatchFields;
use sift_table_f2::col_delta::watch_exec::run_walk_reverse;
mod gcache;
mod row_index;
use self::row_index::{ChainArray, PgRowIndex};
use crate::cd::api_io::CSiftColDeltaDiskReader;
use crate::cd::compact::{CSiftColDeltaBatch, CSiftColDeltaEntryHdr};
use crate::cd::watch::{
    CSiftColDeltaWatchRead, PgWalkReverseHost, WatchReadRunReq, sift_rs_col_delta_watch_set, sift_rs_watch_read_run,
    to_walk_anchor, watch_matches,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::col_delta_abi::CSiftColDeltaWatch;
use crate::common::{INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR};
use crate::f2::chain_cache::{
    CPageStamp, sift_rs_cc_evict_one, sift_rs_cc_invalidate, sift_rs_cc_oldest, sift_rs_cc_uncached_gone,
};
use crate::f2::gcache::{
    BKey, FKey, GKey, SIFT_CELL_F8, sift_rs_gc_b_evict_all, sift_rs_gc_b_evict_one, sift_rs_gc_b_oldest,
    sift_rs_gc_f_evict_all, sift_rs_gc_f_evict_one, sift_rs_gc_f_oldest, sift_rs_gc_f_unkept_gone,
    sift_rs_gc_g_evict_one, sift_rs_gc_g_oldest, sift_rs_gc_invalidate_all,
};
use crate::host::{
    locate_checked_packed_res, part_tail_read_captured_inner, part_tail_read_inner, partentry_disk_tail_blk,
    pg_mcxt_delete, sift_cache_adopt_in_raw, sift_cache_free, sift_cache_limit_bytes, sift_cache_register,
    sift_cache_resync_context, sift_cache_tick, sift_col_delta_recs_init_hdrs, sift_col_delta_recs_next,
    sift_f2_gbuf_bytes, sift_f2_gbuf_ref, sift_f2_gbuf_unref, sift_f2_pg_blk_read_try, sift_f2_pg_buf_page,
    sift_f2_pg_buf_unlock_release, sift_f2_pg_check_interrupts_try, sift_f2s3_chk_mcxt_create_try,
    sift_mem_trim_if_free, sift_pend_del_stamp, sift_r3_pend_del_read_chain, sift_rs_col_delta_page_summary,
    sift_rs_granule_frame_f8, sift_rs_granule_frame_ref, sift_rs_granule_frame_str, sift_rs_r3_cache_create_context,
};
pub use crate::leaf::cache::gcache::*;
use crate::leaf::{
    CSiftF2PgIo, SIFT_PD_TID_SUCC, pd_lock_page, sift_f2_pg_gate, sift_f2_pg_point, sift_f2_pg_rel_info,
    sift_f2_pg_top_xact_cx,
};
use crate::row::orch::row_pack_read_block_rs;
use crate::types::{
    CCacheKind, CPendDelRec, CSiftColDeltaRecs, CSiftF2GranuleBuf, CSiftF2Loc, CSiftF2PartPin, CSiftPartTailView,
    CSiftPartitionEntry, SIFT_PARTENTRY_TAIL_BACKED, SIFT_PD_CHAIN_ALL, sift_host_mcxt_register_cb,
};
use core::cell::Cell;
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
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_shm::RelFileLocator;
use sift_table_f2::pending_probe::{PageFault, PendDelRec, PendingProbe};
use sift_table_f2::row_index::{Delete, probe_delete};
const SIFT_F2_GATE_CD_LOG: c_int = 38;
use crate::common::SIFT_PAGE_HDR_SIZE;
use sift_pg_base::abi::consts_shared::SIFT_PEND_DEL_REV;

const SIFT_FRAME_ROWS: usize = 256;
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
    cd_walk_rev_read_try as sift_pg_cd_walk_rev_read_try, cd_walk_rev_visit_try as sift_pg_cd_walk_rev_visit_try,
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
fn stamp_of_page(page: &[u8; BLCKSZ], blk: u32) -> CPageStamp {
    CPageStamp {
        blk,
        page_gen: SiftPageOpaque::decode(page).generation,
        lsn: PgPageHeader::decode(page).lsn(),
        used: page_used(page) as u16,
        crc: sift_abi::bytes::u32_at(page, SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_OFF),
    }
}
struct PgProbe {
    rel: *mut HostRel,
    part_id: u32,
    probe: PendingProbe,
}
pub(crate) struct PendDelLogRs {
    probe: Option<Box<PgProbe>>,
    n: c_int,
    ix: PgRowIndex,
    deletes: *mut CPendDelRec,
}
pub(crate) struct ColDeltaLogRs {
    cx: *mut HostMemCtx,
    watch: CSiftColDeltaWatch,
    n: usize,
    ix: PgRowIndex,
    headers: ChainArray<CSiftColDeltaEntryHdr>,
    err: Option<SiftError>,
}
impl PendDelLogRs {
    unsafe fn chains(&self) -> sift_table_f2::row_index::RowChains<'_, CPendDelRec> {
        let records = unsafe { sift_pg_base::guard::opt_slice(self.deletes, self.n as usize) };
        unsafe { self.ix.chains(records, |d| d.tid) }
    }
}
impl ColDeltaLogRs {
    fn append(&mut self, header: CSiftColDeltaEntryHdr) -> Result<(), SiftError> {
        let index = i32::try_from(self.n).map_err(|_| SiftError::oom("chain row index overflow", String::new()))?;
        if self.n == self.headers.capacity() {
            let room = (self.n * 2).max(16);
            unsafe {
                let cx = &*self.cx;
                self.headers.reserve(cx, self.n, room)?;
                let headers = self.headers.prefix(self.n);
                self.ix.reserve(cx, room, headers.iter().map(|h| Some(h.tid())))?;
            }
        }
        self.headers.slots()[self.n].write(header);
        unsafe { self.ix.add(header.tid(), index) };
        self.n += 1;
        Ok(())
    }

    unsafe fn chains(&self) -> sift_table_f2::row_index::RowChains<'_, CSiftColDeltaEntryHdr> {
        let records = unsafe { self.headers.prefix(self.n) };
        unsafe { self.ix.chains(records, CSiftColDeltaEntryHdr::tid) }
    }
}
fn report_chain_corruption(rel: &HostRel, message: &core::ffi::CStr) -> Result<(), sift_host::SiftError> {
    crate::leaf::cd_report_err(crate::leaf::CdError::Corrupt(rel), message)
}
pub(crate) unsafe fn find_pending_delete(
    log: Option<&mut PendDelLogRs>,
    tid: u64,
    mut accept: impl FnMut(u32, u32) -> Result<bool, SiftError>,
) -> Result<Option<Delete>, SiftError> {
    let Some(log) = log else {
        return Ok(None);
    };
    if let Some(p) = log.probe.as_deref_mut() {
        crate::leaf::cd_visit_id(24);
        return probe_delete(
            &mut p.probe,
            tid,
            |probe, blk, held| {
                let buf = pd_lock_page(unsafe { &*p.rel }, blk, p.part_id)?;
                unsafe {
                    let page = sift_f2_pg_buf_page(buf);
                    let recs = page.add(SIFT_PAGE_HDR_SIZE + size_of::<PendDelPageHdr>()).cast::<PendDelRec>();
                    probe.load(sift_pg_base::guard::opt_slice(recs, held));
                    sift_f2_pg_buf_unlock_release(buf);
                }
                Ok(())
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
    log: &ColDeltaLogRs,
    tid: u64,
    mut visit: impl FnMut(&CSiftColDeltaEntryHdr) -> bool,
) {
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
pub(crate) enum CacheKind {
    Chains,
    Granules,
    Frames,
    Blocks,
}
impl CacheKind {
    pub(crate) fn init(self) -> Result<(), SiftError> {
        let (name, kind) = match self {
            Self::Chains => (c"sift cache f2 table chains", &CC_KIND.0),
            Self::Granules => (c"sift cache f2 table granules", &GC_G_KIND.0),
            Self::Frames => (c"sift cache f2 table frames", &GC_F_KIND.0),
            Self::Blocks => (c"sift cache f2 table row pack blocks", &GC_B_KIND.0),
        };
        let cx = unsafe {
            sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| {
                sift_rs_r3_cache_create_context(name.as_ptr(), out, eb)
            })
        }?;
        unsafe { sift_cache_register(kind) };
        if matches!(self, Self::Chains) {
            unsafe { sift_f2_invalidator_register(sift_rs_cc_invalidate) };
        } else {
            ensure_gc_inval();
        }
        let mut state = CACHE_CX.get();
        match self {
            Self::Chains => state.cc_cx = cx,
            Self::Granules => state.gc_g_cx = cx,
            Self::Frames => state.gc_f_cx = cx,
            Self::Blocks => state.gc_b_cx = cx,
        }
        CACHE_CX.set(state);
        Ok(())
    }
}
unsafe fn make_unkept_cx(
    name: &'static core::ffi::CStr,
    cb: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut c_void, SiftError> {
    let cx = crate::leaf::alloc_mcxt(unsafe { &*sift_f2_pg_top_xact_cx().cast() }, name)?;
    unsafe { sift_pg_base::host_result!(sift_host_mcxt_register_cb(cx.cast::<HostMemCtx>(), cb, ptr::null_mut())) }?;
    Ok(cx)
}
fn cache_relation(rel: &HostRel) -> (RelFileLocator, u32) {
    let mut loc = CRelFileLocator::default();
    let mut hash = 0;
    unsafe { sift_f2_pg_rel_info(rel.as_ptr(), &mut loc, ptr::null_mut(), &mut hash, ptr::null_mut()) };
    (RelFileLocator { spc_oid: loc.spc_oid, db_oid: loc.db_oid, rel_number: loc.rel_number }, hash)
}
/// Without the callback the chain cache would keep a context that is gone.
pub unsafe fn cc_adopt_uncached(cx: McxtRef<'_>, is_cd: bool) -> Result<(), SiftError> {
    unsafe {
        let cb: unsafe extern "C" fn(*mut c_void) = if is_cd { cc_uc_cd_gone } else { cc_uc_pd_gone };
        cx.on_reset(cb, ptr::null_mut())?;
        sift_cache_adopt_in_raw(cx.as_ptr(), sift_f2_pg_top_xact_cx().cast());
        Ok(())
    }
}
pub unsafe fn cc_adopt_cached(cx: McxtRef<'_>) {
    let parent = CACHE_CX.get().cc_cx;
    unsafe {
        sift_cache_adopt_in_raw(cx.as_ptr(), parent);
        sift_cache_resync_context(cx.as_ptr());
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
pub(crate) unsafe fn cc_rel_info(rel: &HostRel, e: &CSiftPartitionEntry) -> CcRawRelInfo {
    unsafe {
        let (mut cloc, mut relhash, mut flags) = (CRelFileLocator::default(), 0u32, 0u8);
        sift_f2_pg_rel_info(rel.as_ptr(), &mut cloc, ptr::null_mut(), &mut relhash, &mut flags);
        let recovery = (flags & (1 << 1)) != 0;
        let tail_backed = (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0;
        CcRawRelInfo {
            loc: RelFileLocator { spc_oid: cloc.spc_oid, db_oid: cloc.db_oid, rel_number: cloc.rel_number },
            relhash,
            part_id: e.part_id,
            mgen: e.manifest_gen,
            recovery,
            tail_backed,
            tail_or_pd: if tail_backed { partentry_disk_tail_blk(e) } else { e.pend_del_blk },
            appends: if recovery { 0 } else { sift_part_appends(&cloc, e.part_id as u32) },
        }
    }
}
pub(crate) unsafe fn cc_read_pd_head_try(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    ver: u64,
) -> Result<u32, SiftError> {
    let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
    let ent = unsafe { &*ptr::from_ref(entry).cast::<SiftPartitionEntry>() };
    if ver != 0 {
        part_tail_read_captured_inner(rel, ent, ver, &mut tv)?;
    } else {
        part_tail_read_inner(rel, ent, &mut tv)?;
    }
    Ok(tv.pd_head)
}
pub(crate) unsafe fn cc_stamp_read_try(rel: &HostRel, blk: u32) -> Result<CPageStamp, SiftError> {
    unsafe {
        let (mut buf, mut page) = (0i32, ptr::null_mut());
        sift_f2_pg_blk_read_try(rel.as_ptr(), blk, BUFFER_LOCK_SHARE, &mut buf, &mut page)?;
        let stamp = stamp_of_page(&*page.cast(), blk);
        sift_f2_pg_buf_unlock_release(buf);
        Ok(stamp)
    }
}
pub(crate) fn cc_pd_set_probe_rel(l: &mut PendDelLogRs, rel: &HostRel) {
    if let Some(p) = l.probe.as_mut() {
        p.rel = rel.as_ptr();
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
pub(crate) unsafe fn cc_pd_load_try(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    head: u32,
) -> Result<CcPdLoaded, sift_host::SiftError> {
    unsafe {
        let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_f2s3_chk_mcxt_create_try(c"sift cache f2 chain log".as_ptr(), output, eb)
        })?;
        let res = (|| -> Result<(*mut PendDelLogRs, CPageStamp, bool, bool), SiftError> {
            let per = size_of::<CPendDelRec>() + size_of::<i32>() + 4 * (size_of::<u64>() + size_of::<i32>());
            let lim = sift_cache_limit_bytes() / per;
            let count = sift_pend_del_stamp(rel.as_ptr(), e.part_id, head, SIFT_PD_CHAIN_ALL).count as usize;
            let mut log =
                Box::new(PendDelLogRs { probe: None, n: 0, ix: PgRowIndex::empty(), deletes: ptr::null_mut() });
            let mut stamp = crate::f2::chain_cache::CPageStamp::default();
            let stable;
            if lim == 0 || count > lim {
                crate::leaf::cd_visit_id(23);
                #[cfg(feature = "testing")]
                {
                    sift_pend_del_reads += 1;
                }
                let mut probe =
                    Box::new(PgProbe { rel: rel.as_ptr(), part_id: e.part_id as u32, probe: PendingProbe::default() });
                let mut reverse = false;
                let mut npages = 0u32;
                let mut blk = head;
                while blk != INVALID_BLOCK_NUMBER {
                    let buf = pd_lock_page(rel, blk, probe.part_id)?;
                    let page = sift_f2_pg_buf_page(buf);
                    let pd = &*page.add(SIFT_PAGE_HDR_SIZE).cast::<PendDelPageHdr>();
                    let used = page_used(&*page.cast::<[u8; BLCKSZ]>());
                    let held = used.saturating_sub(size_of::<PendDelPageHdr>()) / size_of::<CPendDelRec>();
                    let recs = page.add(SIFT_PAGE_HDR_SIZE + size_of::<PendDelPageHdr>()).cast::<PendDelRec>();
                    let records = sift_pg_base::guard::opt_slice(recs, held);
                    let result = probe.probe.push_page(blk, records, pd.nrecs);
                    let flags = pd.flags;
                    let next = pd.next_blk;
                    let st = stamp_of_page(&*page.cast(), blk);
                    sift_f2_pg_buf_unlock_release(buf);
                    if let Err(fault) = result {
                        let why = match fault {
                            PageFault::Pair => "Invalid pending delete pair",
                            PageFault::Run => "Invalid pending delete run",
                            PageFault::Count => "Invalid pending delete count",
                        };
                        let msg = std::ffi::CString::new(format!("{why} on block {blk}.")).unwrap_or_default();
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
                sift_f2_pg_point(c"sift-pend-del-loaded");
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
                        rel.as_ptr(),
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
                    let last_blk = if np > 0 && !pgs.is_null() { *pgs.add((np - 1) as usize) } else { head };
                    if !pgs.is_null() {
                        crate::host::pg_free(pgs.cast());
                    }
                    let mut buf = 0i32;
                    let mut page = ptr::null_mut();
                    sift_f2_pg_blk_read_try(rel.as_ptr(), last_blk, BUFFER_LOCK_SHARE, &mut buf, &mut page)?;
                    stamp = stamp_of_page(&*page.cast(), last_blk);
                    sift_f2_pg_buf_unlock_release(buf);
                    sift_f2_pg_point(c"sift-pend-del-loaded");
                    is_stable = sift_pend_del_stamp(rel.as_ptr(), e.part_id, head, SIFT_PD_CHAIN_ALL).count == n as u64;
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
                let tids = deletes.iter().map(|d| (d.tid & SIFT_PD_TID_SUCC == 0).then_some(d.tid));
                log.ix.reserve(&*cx, count, tids)?;
                stable = is_stable;
            }
            let is_probe = log.probe.is_some();
            let (raw, _) = sift_pg_base::pg::mcxt::pg_own_box(cx, *log)?;
            Ok((raw, stamp, is_probe, stable))
        })();
        match res {
            Ok((raw, stamp, is_probe, stable)) => Ok(CcPdLoaded { cx, log: raw.cast(), stamp, is_probe, stable }),
            Err(e) => {
                pg_mcxt_delete(cx);
                Err(e)
            }
        }
    }
}
pub(crate) unsafe fn cc_cd_watch_matches(l: &ColDeltaLogRs, e: &CSiftPartitionEntry, t: &CSiftPartTailView) -> bool {
    unsafe {
        let a = &t.col_delta;
        let m = watch_matches(
            &l.watch,
            WatchFields {
                npages: c_int::from(a.npages),
                manifest_blk: e.manifest_blk,
                manifest_gen: e.manifest_gen,
                tail_blk: partentry_disk_tail_blk(e),
                delta_head_blkno: a.delta_head_blkno,
            },
        );
        if m {
            sift_f2_pg_gate(SIFT_F2_GATE_CD_LOG);
        }
        m
    }
}
unsafe extern "C" fn cc_cd_idx_pg_cb(arg: *mut c_void, _blk: u32, page: *const c_char, from: u32) -> bool {
    unsafe {
        let l = &mut *arg.cast::<ColDeltaLogRs>();
        let p_bytes = page.cast::<u8>();
        let used = page_used(&*p_bytes.cast::<[u8; BLCKSZ]>());
        let start = if from != 0 {
            p_bytes.add(SIFT_PAGE_HDR_SIZE + from as usize)
        } else {
            p_bytes.add(SIFT_PAGE_HDR_SIZE + size_of::<crate::types::CSiftColDeltaPageData>())
        };
        let end = p_bytes.add(SIFT_PAGE_HDR_SIZE + used);
        let mut recs: CSiftColDeltaRecs = FromZeros::new_zeroed();
        let mut rec_ptr = ptr::null();
        let mut h = CSiftColDeltaEntryHdr::default();
        sift_col_delta_recs_init_hdrs(&mut recs, start, end);
        while sift_col_delta_recs_next(&mut recs, &mut rec_ptr, ptr::from_mut(&mut h).cast()) {
            if let Err(error) = l.append(h) {
                l.err = Some(error);
                return false;
            }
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
pub(crate) unsafe fn cc_cd_follow_try(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    t: &CSiftPartTailView,
    l: &mut ColDeltaLogRs,
) -> Result<bool, SiftError> {
    unsafe {
        let cx = l.cx;
        let a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&t.col_delta).cast());
        let mut dr = CSiftColDeltaDiskReader {
            rel: rel.as_ptr(),
            part_id: e.part_id as u32,
            snap_manifest_ver: 0,
            head_mask: ptr::null_mut(),
        };
        let reader = sift_col_delta_disk_reader(&mut dr);
        let mut r = CSiftColDeltaWatchRead::default();
        let mut ext = false;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let res = run_cd_watch_read(e, &a, t, &reader, l, &mut r, &mut ext);
        if res.is_ok() && l.err.is_none() && ext {
            sift_rs_col_delta_watch_set(&mut l.watch, c_int::from(a.npages), &r);
        }
        drop(_old_mcxt);
        if let Some(e) = l.err.take() {
            return Err(e);
        }
        res?;
        if ext {
            sift_cache_resync_context(l.cx);
        }
        Ok(ext)
    }
}
fn run_cd_watch_read(
    e: &CSiftPartitionEntry,
    a: &CSiftColDeltaAnchor,
    t: &CSiftPartTailView,
    reader: &crate::cd::dir_cov_pg::CSiftColDeltaPageReader,
    log: &mut ColDeltaLogRs,
    r: &mut CSiftColDeltaWatchRead,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let result = sift_rs_watch_read_run(
            WatchReadRunReq {
                manifest_blk: e.manifest_blk,
                manifest_gen: e.manifest_gen,
                tail_blk: partentry_disk_tail_blk(e),
                anchor: a,
                entries: (!t.cd_entries.is_null())
                    .then(|| sift_pg_base::guard::opt_slice(t.cd_entries.cast(), a.npages as usize)),
                w: log.watch,
                prune: None,
                reader,
            },
            |blk, page, used| {
                sift_pg_cd_watch_visit_try(
                    (cc_cd_idx_pg_cb as *mut u8).cast(),
                    ptr::from_mut(log).cast(),
                    blk,
                    page.as_ptr().cast(),
                    used,
                )
            },
        )?;
        *ok_out = result.is_some();
        *r = result.unwrap_or_default();
        Ok(())
    }
}
