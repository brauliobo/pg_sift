use crate::common::SyncCacheKind;
use crate::host::sift_part_appends;
use sift_pg_base::zero::FromZeros;
mod gcache;
mod row_index;
use self::row_index::{PgRowIndex, cx_resize_array};
use crate::cd::api_io::CSiftColDeltaDiskReader;
use crate::cd::compact::{CSiftColDeltaBatch, CSiftColDeltaEntryHdr};
use crate::cd::watch::{
    CSiftColDeltaWatchRead, SiftRsWatchReadRunArgs, sift_col_delta_watch_release,
    sift_rs_col_delta_watch_matches_fields, sift_rs_col_delta_watch_set, sift_rs_walk_reverse_run,
    sift_rs_watch_read_run,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::col_delta_abi::CSiftColDeltaWatch;
use crate::common::{INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR, SIFT_PD_TID_MASK, cstr_str};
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
use crate::f2::pend_probe::{
    sift_rs_pend_probe_free, sift_rs_pend_probe_load, sift_rs_pend_probe_new,
    sift_rs_pend_probe_page, sift_rs_pend_probe_seal, sift_rs_pend_probe_start,
    sift_rs_pend_probe_step,
};
use crate::host::{
    locate_checked_packed_res, part_tail_read_captured_inner, part_tail_read_inner,
    partentry_disk_tail_blk, pg_mcxt_delete, sift_cache_adopt_in_raw, sift_cache_free,
    sift_cache_limit_bytes, sift_cache_register, sift_cache_resync_context, sift_cache_tick,
    sift_col_delta_recs_init_hdrs, sift_col_delta_recs_next, sift_f2_gbuf_bytes, sift_f2_gbuf_ref,
    sift_f2_gbuf_unref, sift_f2_pg_blk_read_try, sift_f2_pg_buf_page,
    sift_f2_pg_buf_unlock_release, sift_f2_pg_check_interrupts_try, sift_f2s3_chk_mcxt_create_try,
    sift_mem_trim_if_free, sift_pend_del_stamp, sift_r3_mcxt_switch, sift_r3_pend_del_read_chain,
    sift_rs_col_delta_page_summary, sift_rs_granule_frame_f8, sift_rs_granule_frame_ref,
    sift_rs_granule_frame_str, sift_rs_r3_cache_create_context,
};
pub use crate::leaf::cache::gcache::*;
use crate::leaf::{
    CSiftF2PgIo, SIFT_PD_TID_SUCC, cd_op, sift_f2_pg_gate, sift_f2_pg_pd_lock_page_try,
    sift_f2_pg_point, sift_f2_pg_rel_info, sift_f2_pg_top_xact_cx,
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
const SIFT_F2_GATE_CD_LOG: c_int = 38;
const PD_PROBE_LOAD: c_int = -2;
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
    let pd_lower = unsafe { *page.add(12).cast::<u16>() };
    pd_lower.saturating_sub(SIFT_PAGE_HDR_SIZE as u16)
}
#[inline]
unsafe fn stamp_of_page(page: *const u8, blk: u32) -> CPageStamp {
    unsafe {
        let (lsn_hi, lsn_lo) = (*page.cast::<u32>(), *page.add(4).cast::<u32>());
        let lsn = (u64::from(lsn_hi) << 32) | u64::from(lsn_lo);
        let pd_special = (*page.add(16).cast::<u16>()) as usize;
        let opaque = &*page.add(pd_special).cast::<SiftPageOpaquePrefix>();
        let used = page_used(page);
        let crc = *page
            .add(SIFT_PAGE_HDR_SIZE + SIFT_PAGE_CRC_OFF)
            .cast::<u32>();
        CPageStamp {
            blk,
            page_gen: opaque.page_gen,
            lsn,
            used,
            crc,
        }
    }
}
struct PendingProbe {
    rel: *mut HostRel,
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
fn report_chain_corruption(
    rel: *mut HostRel,
    message: &core::ffi::CStr,
) -> Result<(), sift_host::SiftError> {
    cd_op(
        2,
        &mut CSiftF2PgIo {
            p0: rel.cast(),
            a: 6,
            cp0: message.as_ptr().cast(),
            ..Default::default()
        },
    )
}
fn pd_next_impl(p: &mut PendingProbe) -> c_int {
    unsafe {
        let _ = cd_op(
            2,
            &mut CSiftF2PgIo {
                a: 4,
                b: 24,
                ..Default::default()
            },
        );
        let (mut blk, mut held) = (0u32, 0usize);
        loop {
            let step = sift_rs_pend_probe_step(
                p.rs.cast(),
                p.pair.as_mut_ptr().cast(),
                &mut p.nresult,
                &mut blk,
                &mut held,
            );
            if step != PD_PROBE_LOAD {
                return step;
            }
            let mut buf = 0i32;
            let mut eb = SiftErrBuf::default();
            if sift_f2_pg_pd_lock_page_try(p.rel, blk, p.part_id, &mut buf, &mut eb)
                != SiftStatus::Ok
            {
                return -1;
            }
            let page = sift_f2_pg_buf_page(buf);
            let recs = page
                .add(SIFT_PAGE_HDR_SIZE + size_of::<PendDelPageHdr>())
                .cast::<CPendDelRec>();
            sift_rs_pend_probe_load(p.rs.cast(), recs.cast(), held);
            sift_f2_pg_buf_unlock_release(buf);
        }
    }
}
pub unsafe fn sift_pend_del_log_newest(l: *const c_void, tid: u64) -> c_int {
    unsafe {
        let log = &mut *l.cast_mut().cast::<PendDelLogRs>();
        if let Some(p) = log.probe.as_mut() {
            sift_rs_pend_probe_start(p.rs.cast(), tid);
            return pd_next_impl(p);
        }
        log.ix.newest_pd(log.deletes, tid & SIFT_PD_TID_MASK)
    }
}
pub unsafe fn sift_pend_del_log_prev(l: *const c_void, i: c_int) -> c_int {
    unsafe {
        let log = &mut *l.cast_mut().cast::<PendDelLogRs>();
        if let Some(p) = log.probe.as_mut() {
            return pd_next_impl(p);
        }
        log.ix.prev_pd(log.deletes, i)
    }
}
pub unsafe fn sift_pend_del_log_count(l: *const c_void) -> c_int {
    let log = unsafe { &*l.cast::<PendDelLogRs>() };
    if let Some(p) = log.probe.as_ref() {
        return p.nresult;
    }
    log.n
}
pub unsafe fn sift_pend_del_log_rec(l: *const c_void, i: c_int) -> *const CPendDelRec {
    unsafe {
        let log = &*l.cast::<PendDelLogRs>();
        if let Some(p) = log.probe.as_ref() {
            return p.pair.as_ptr().add(i as usize);
        }
        log.deletes.add(i as usize)
    }
}
pub unsafe fn sift_col_delta_log_newest(l: *const c_void, tid: u64) -> c_int {
    unsafe {
        let log = &*l.cast::<ColDeltaLogRs>();
        if log.n == 0 {
            -1
        } else {
            log.ix.newest_cd(log.headers, tid & SIFT_PD_TID_MASK)
        }
    }
}
pub unsafe fn sift_col_delta_log_prev(l: *const c_void, i: c_int) -> c_int {
    unsafe {
        let log = &*l.cast::<ColDeltaLogRs>();
        log.ix.prev_cd(log.headers, i)
    }
}
pub unsafe fn sift_col_delta_log_hdr(l: *const c_void, i: c_int) -> *const CSiftColDeltaEntryHdr {
    unsafe {
        let log = &*l.cast::<ColDeltaLogRs>();
        log.headers.add(i as usize)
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
    gc_bu_blk: *mut c_void,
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
fn init_cache_kind(name: &core::ffi::CStr, kind: &CCacheKind, with_inval: bool) -> *mut c_void {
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
    pin: *mut c_void,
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
#[derive(Debug)]
pub struct CcRelInfoArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub rel: *mut HostRel,
    pub entry: *const c_void,
    pub loc_out: &'a0 mut RelFileLocator,
    pub rh_out: &'a1 mut u32,
    pub pid_out: &'a2 mut u64,
    pub mg_out: &'a3 mut u64,
    pub rec_out: &'a4 mut bool,
    pub tb_out: &'a5 mut bool,
    pub blk_out: &'a6 mut u32,
    pub app_out: &'a7 mut u64,
}
pub unsafe fn cc_rel_info(
    CcRelInfoArgs {
        rel,
        entry,
        loc_out,
        rh_out,
        pid_out,
        mg_out,
        rec_out,
        tb_out,
        blk_out,
        app_out,
    }: CcRelInfoArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        let (mut cloc, mut flags) = (CRelFileLocator::default(), 0u8);
        sift_f2_pg_rel_info(rel, &mut cloc, ptr::null_mut(), rh_out, &mut flags);
        let e = &*entry.cast::<CSiftPartitionEntry>();
        let rec = (flags & (1 << 1)) != 0;
        let tb = (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0;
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
pub unsafe fn cc_read_pd_head_try(
    rel: *mut HostRel,
    entry: *const c_void,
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
pub unsafe fn cc_pd_set_probe_rel(log: *mut c_void, rel: *mut HostRel) {
    let l = unsafe { &mut *log.cast::<PendDelLogRs>() };
    if let Some(p) = l.probe.as_mut() {
        p.rel = rel;
    }
}
#[derive(Debug)]
pub struct CcPdLoadTryArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub rel: *mut HostRel,
    pub entry: *const c_void,
    pub head: u32,
    pub cx_out: &'a0 mut *mut HostMemCtx,
    pub log_out: &'a1 mut *mut c_void,
    pub stamp_out: &'a2 mut CPageStamp,
    pub is_probe_out: &'a3 mut bool,
    pub stable_out: &'a4 mut bool,
}
pub unsafe fn cc_pd_load_try(
    CcPdLoadTryArgs {
        rel,
        entry,
        head,
        cx_out,
        log_out,
        stamp_out,
        is_probe_out,
        stable_out,
    }: CcPdLoadTryArgs<'_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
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
                let _ = cd_op(
                    2,
                    &mut CSiftF2PgIo {
                        a: 4,
                        b: 23,
                        ..Default::default()
                    },
                );
                #[cfg(feature = "testing")]
                {
                    sift_pend_del_reads += 1;
                }
                let probe = Box::new(PendingProbe {
                    rel,
                    part_id: e.part_id as u32,
                    rs: sift_rs_pend_probe_new().cast(),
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
                    let buf = sift_pg_base::guard::host_out(0i32, |output, eb| {
                        sift_f2_pg_pd_lock_page_try(rel, blk, probe.part_id, output, eb)
                    })?;
                    let page = sift_f2_pg_buf_page(buf);
                    let pd = &*page.add(SIFT_PAGE_HDR_SIZE).cast::<PendDelPageHdr>();
                    let used = usize::from(page_used(page));
                    let held =
                        used.saturating_sub(size_of::<PendDelPageHdr>()) / size_of::<CPendDelRec>();
                    let recs = page
                        .add(SIFT_PAGE_HDR_SIZE + size_of::<PendDelPageHdr>())
                        .cast::<CPendDelRec>();
                    let why =
                        sift_rs_pend_probe_page(probe.rs.cast(), blk, recs.cast(), held, pd.nrecs);
                    let flags = pd.flags;
                    let next = pd.next_blk;
                    let st = stamp_of_page(page, blk);
                    sift_f2_pg_buf_unlock_release(buf);
                    if !why.is_null() {
                        let msg =
                            std::ffi::CString::new(format!("{} on block {}.", cstr_str(why), blk))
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
                sift_rs_pend_probe_seal(probe.rs.cast(), reverse);
                sift_f2_pg_point(c"sift-pend-del-loaded".as_ptr());
                log.probe = Some(probe);
                stable = true;
            } else {
                let mut is_stable = false;
                struct McxtGuard(*mut HostMemCtx);
                impl Drop for McxtGuard {
                    fn drop(&mut self) {
                        unsafe {
                            let _ = sift_r3_mcxt_switch(self.0);
                        }
                    }
                }
                let _mcxt_guard = McxtGuard(sift_r3_mcxt_switch(cx));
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
                log.ix.reserve_pd(cx, count)?;
                for i in 0..count {
                    let rec = *log.deletes.add(i);
                    if (rec.tid & SIFT_PD_TID_SUCC) != 0 {
                        log.ix.set_skipped(i as i32);
                    } else {
                        log.ix.add(rec.tid & SIFT_PD_TID_MASK, i as i32);
                    }
                }
                stable = is_stable;
            }
            let is_probe = log.probe.is_some();
            let raw = crate::leaf::register_mcxt_drop_box(cx, drop_pd_log_cb, log)?;
            Ok((raw, stamp, is_probe, stable))
        })();
        match res {
            Ok((raw, stamp, is_probe, stable)) => {
                *cx_out = cx;
                *log_out = raw.cast();
                *stamp_out = stamp;
                *is_probe_out = is_probe;
                *stable_out = stable;
                Ok(())
            }
            Err(e) => {
                pg_mcxt_delete(cx);
                Err(e)
            }
        }
    }
}
pub unsafe fn cc_tv_info(tv: *const c_void, seq_out: &mut u64) {
    unsafe { *seq_out = (*tv.cast::<CSiftPartTailView>()).tail_seq };
}
pub unsafe fn cc_cd_watch_matches(
    log: *const c_void,
    entry: *const c_void,
    tv: *const c_void,
) -> bool {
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
                if let Err(e) = l.ix.reserve_cd(l.cx, l.headers, n_cur, next_room) {
                    l.err = Some(e);
                    return false;
                }
                l.room = next_room as i32;
            }
            let tid = h.tid() & SIFT_PD_TID_MASK;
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
    entry: *const c_void,
    tv: *const c_void,
    cx: *mut HostMemCtx,
    log: *mut c_void,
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
        let old = sift_r3_mcxt_switch(cx);
        let res = sift_rs_watch_read_run(SiftRsWatchReadRunArgs {
            manifest_blk: e.manifest_blk,
            manifest_gen: e.manifest_gen,
            tail_blk: partentry_disk_tail_blk(e),
            anchor: ptr::from_ref(&a),
            entries: t.cd_entries.cast(),
            w: &l.watch,
            prune: ptr::null(),
            reader: ptr::from_ref(&reader),
            read_page_try: sift_pg_cd_watch_read_page_try,
            visit_try: sift_pg_cd_watch_visit_try,
            visit_fn: cc_cd_idx_pg_cb as *mut c_void,
            visit_arg: log,
            r: &mut r,
            ok_out: &mut ext,
        });
        if res.is_ok() && l.err.is_none() && ext {
            sift_rs_col_delta_watch_set(&mut l.watch, c_int::from(a.npages), &r);
            sift_col_delta_watch_release(&mut r);
        }
        sift_r3_mcxt_switch(old);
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
