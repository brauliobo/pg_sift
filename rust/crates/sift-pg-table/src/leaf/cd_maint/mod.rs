use crate::common::{SyncCacheKind, sift_f2_invalidator_register};
use crate::host::{sift_f2_gbuf_unhold, sift_horizon, sift_part_appends};
use crate::leaf::cd_fold::{PageVisit, WatchVisitFn};
use crate::rows::row_key;
use crate::types::CTxnStage;
use sift_abi::xid::{xid_follows, xid_precedes};
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::borrow::PgRef;
mod flush;
use crate::cd::api::sift_col_delta_sorted_gens;
use crate::cd::api_io::sift_col_delta_stage_event;
use crate::cd::bridge::sift_rs_all_gens_present_sorted;
use crate::cd::compact::{CSiftColDeltaBatch, CSiftColDeltaEntryHdr};
use crate::cd::delta_events::sift_col_delta_watch_read;
use crate::cd::dir_cov_pg::CSiftColDeltaPrune;
use crate::cd::dir_io::sift_rs_col_delta_disk_append_in_place;
use crate::cd::flush::sift_rs_col_delta_flush_stage_loop;
use crate::cd::maint::{
    sift_rs_cdf_build_batch, sift_rs_cdf_release_run, sift_rs_cdf_run_fast_check, sift_rs_cdf_run_gens_in,
    sift_rs_cdf_split_fallback,
};
use crate::cd::mapcache::{
    CMapCacheReqInfo, CMapTailInfo, CSiftColDeltaWatch, sift_rs_mc_evict_all, sift_rs_mc_evict_one,
    sift_rs_mc_invalidate, sift_rs_mc_oldest, sift_rs_mc_xact_event,
};
use crate::cd::watch::CSiftColDeltaWatchRead;
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::{SIFT_PAGE_HDR_SIZE, SIFT_XSTAT_COMMITTED, SNAPSHOT_MVCC};
use crate::f2::slot_fetch::sift_rs_tbl_f2_store_locked_row;
use crate::host::{
    locate_checked_packed_res, part_tail_read_inner, partentry_disk_tail_blk, read_parts_vec, sift_cache_commit,
    sift_cache_limit_bytes, sift_cache_register, sift_cache_scan_bytes, sift_cdi_fallback, sift_cdi_locate_published,
    sift_col_delta_batch_free, sift_col_delta_chain_append, sift_col_delta_collected, sift_col_delta_decode_col,
    sift_col_delta_part_map_context, sift_col_delta_part_map_merge, sift_col_delta_part_map_share,
    sift_col_delta_stage_add, sift_col_delta_stage_book, sift_col_delta_stage_coalesce, sift_col_delta_stage_compact,
    sift_col_delta_stage_drop_sub, sift_col_delta_stage_free, sift_col_delta_stage_holds_in,
    sift_col_delta_stage_normalize_top, sift_col_delta_stage_promote_sub, sift_col_delta_stage_release,
    sift_f2_fold_due, sift_f2_gbuf_unref, sift_f2_maint_request_tier, sift_f2_store_pack_row, sift_f2d_read_next_fxid,
    sift_manifest_read_col_delta, sift_mem_release_os, sift_mem_trim_if_free, sift_r3_del_manifest_find_entry_try,
    sift_r3_mcxt_current, sift_r3_stage_conflict_in, sift_r3_stage_delete_update, sift_r3_stage_get,
    sift_stage_host_dropped, sift_stage_host_staged, sift_subxact_callback, sift_xact_callback, sift_xid_cache_status,
    store_open_impl,
};
use crate::leaf::cache::locate_cached;
use crate::leaf::cd_disk::{
    CSiftColDeltaPatch, DiskChainRs, cd_anchor_has_chain, cd_anchor_sane, part_change_held, sift_col_delta_disk_writer,
};
pub use crate::leaf::cd_maint::flush::*;
use crate::leaf::dml::TidAllocator;
use crate::leaf::{
    HostRelFacts, cell_of_datum, hold_location, rel_info, sift_f2_pg_gate, sift_f2_pg_top_xact_cx,
    sift_f2_pg_xid_flags, slot_get_all_attrs, slot_set_tid,
};
use crate::lock::row::sift_tbl_f2_record_update;
use crate::row::orch::row_state_at_inner;
use crate::types::{
    CCacheKind, CSiftColDeltaStage, CSiftF2GranuleBuf, CSiftF2Loc, CSiftPartTailView, CSiftPartitionEntry, CSiftTblVis,
    CStageBy, StructReadGuard,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_BOUND_COMPS};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_PAGES;
use sift_pg_base::abi::sift_types::{CSiftCell, CSiftPartDesc};

use sift_pg_base::zero::FromZeros;
const SIFT_COL_DELTA_FOLD_MAX_PAGES: u16 = 16;
const SIFT_F2_GATE_COL_DELTA: c_int = 14;
const SIFT_F2_GATE_COL_DELTA_RUN: c_int = 16;
use crate::common::SIFT_CDCOL_KIND_MASK;
use crate::leaf::cd_exec::CdVisible;
use sift_pg_base::abi::consts::{SIFT_CDCOL_IS_NULL, SIFT_MK_COMPACT_PART, SIFT_TIER_P1, SIFT_TIER_P2};
use sift_pg_base::abi::consts_shared::{SIFT_MK_COMPACT_L2, SIFT_RETRY_TRIES};
/// What the visibility of a map build reads and keeps.
#[derive(Debug)]
pub struct McSeen {
    pub vis: *mut CSiftTblVis,
    pub settled_through: u32,
}
use sift_table_f2::col_delta::chain::index_max_pages;
static MC_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"table_f2_col_delta_map_cache".as_ptr(),
    oldest: Some(sift_rs_mc_oldest),
    evict_one: Some(sift_rs_mc_evict_one),
    evict_all: Some(sift_rs_mc_evict_all),
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
});
unsafe extern "C" fn mc_xact_cb(ev: c_int, _arg: *mut c_void) {
    sift_rs_mc_xact_event(ev, false);
}
unsafe extern "C" fn mc_subxact_cb(ev: c_int, _s: u32, _p: u32, _arg: *mut c_void) {
    sift_rs_mc_xact_event(ev, true);
}
/* ---- Mapcache hooks (`cd_mapcache.rs`, `cd_maint_orch.rs`) ---- */
pub unsafe fn mc_register_hooks() {
    unsafe {
        sift_cache_register(&MC_KIND.0);
        sift_f2_invalidator_register(sift_rs_mc_invalidate);
        sift_xact_callback(Some(mc_xact_cb), ptr::null_mut());
        sift_subxact_callback(Some(mc_subxact_cb), ptr::null_mut());
    }
}
pub fn mc_cache_commit() -> bool {
    unsafe { sift_cache_commit() }
}
pub unsafe fn mc_xid_in_snap(x: u32, v: &CSiftTblVis) -> Result<bool, SiftError> {
    unsafe { crate::leaf::cd_snap_xid_in(&*v.snap, x) }
}
pub unsafe fn mc_xid_settled_status(
    v: &mut CSiftTblVis,
    x: u32,
    cur: &mut bool,
    ip: &mut bool,
    xs: &mut c_int,
    ab: &mut bool,
) -> Result<(), SiftError> {
    let fl = sift_f2_pg_xid_flags(x);
    let is_cur = (fl & 1) != 0;
    *cur = is_cur;
    if v.xc.is_mvcc {
        let st = unsafe { sift_xid_cache_status(ptr::from_mut(&mut v.xc), x) };
        let did_abort = if st != SIFT_XSTAT_COMMITTED { crate::leaf::cd_xid_did_abort(x)? } else { false };
        *ip = false;
        *xs = st;
        *ab = did_abort;
    } else {
        *ip = if is_cur { false } else { (fl & 2) != 0 };
        *xs = 0;
        *ab = false;
    }
    Ok(())
}
use crate::types::{CSiftColDeltaCollector, CSiftColDeltaPartMap};
use sift_abi::pg::BLCKSZ;
pub fn mc_map_ref_checked(map: Option<PgRef<'_, CSiftColDeltaPartMap>>, ng: u32) -> bool {
    if map.is_some_and(|m| unsafe { (*m.as_ptr()).ngranules } > ng) {
        return false;
    }
    mc_map_ref(map);
    true
}
pub use crate::leaf::col_delta_part_map_ref as mc_map_ref;
pub unsafe fn mc_req_info_try(rel: &HostRel, e: &CSiftPartitionEntry, v: &CSiftTblVis) -> CMapCacheReqInfo {
    let HostRelFacts { loc, relhash: rh, flags: rfl, .. } = rel_info(rel);
    let sio = crate::leaf::snap_details(unsafe { &*v.snap }, false);
    unsafe {
        CMapCacheReqInfo {
            loc: sift_shm::RelFileLocator { spc_oid: loc.spc_oid, db_oid: loc.db_oid, rel_number: loc.rel_number },
            relhash: rh,
            part_id: e.part_id,
            entry_flags: e.flags,
            manifest_blk: e.manifest_blk,
            manifest_gen: e.manifest_gen,
            disk_tail_blk: partentry_disk_tail_blk(e),
            appends: sift_part_appends(&loc, e.part_id as u32),
            recovery: (rfl & (1 << 1)) != 0,
            snap_type: sio.snap_type as c_int,
            serializable: v.serializable,
            snap_xmin: sio.xmin,
            snap_xmax: sio.xmax,
            suboverflowed: sio.suboverflowed,
            xcnt: sio.xcnt,
            subxcnt: sio.subxcnt,
            xip: sio.xip.cast(),
            subxip: sio.subxip.cast(),
            cache_limit: sift_cache_limit_bytes(),
            scan_bytes: sift_cache_scan_bytes(),
        }
    }
}
pub fn mc_tail_info_try(
    rel: &HostRel,
    e: &SiftPartitionEntry,
    vt_p: Option<&CSiftPartTailView>,
) -> Result<CMapTailInfo, SiftError> {
    let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
    if let Some(vt_p) = vt_p {
        tv = *vt_p;
    } else {
        part_tail_read_inner(rel, e, &mut tv)?;
    }
    let anc: CSiftColDeltaAnchor = unsafe { core::ptr::read(ptr::from_ref(&tv.col_delta).cast()) };
    let ok = cd_anchor_sane(&anc) && cd_anchor_has_chain(&anc);
    Ok(CMapTailInfo {
        has_col_delta: tv.has_col_delta,
        anchor_ok: ok,
        anchor: anc,
        tail_blk: tv.tail_blk,
        tail_seq: tv.tail_seq,
    })
}
pub fn cd_is_serializable() -> bool {
    crate::leaf::cd_env_io().is_ok_and(|env| env.serializable)
}
pub fn cd_mem_trim(b: usize) {
    sift_mem_trim_if_free(b);
}
pub unsafe fn cd_mc_map_with_try<'a>(
    base: Option<PgRef<'a, CSiftColDeltaPartMap>>,
    goes: bool,
    c: PgRef<'_, CSiftColDeltaCollector>,
    pg: u64,
    ng: u32,
) -> Result<Option<PgRef<'a, CSiftColDeltaPartMap>>, sift_host::SiftError> {
    if unsafe { sift_col_delta_collected(c.as_ptr()) } == 0 {
        mc_map_ref(base);
        return Ok(base);
    }
    let cur = unsafe { sift_r3_mcxt_current() };
    let mcx = unsafe { sift_col_delta_part_map_context(cur) };
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(mcx) };
    let base = base.map_or(ptr::null_mut(), |m| m.as_ptr());
    let m = unsafe { sift_col_delta_part_map_merge(base.cast(), goes, c.as_ptr().cast(), pg, ng) };
    drop(_mcxt);
    Ok(unsafe { PgRef::from_raw(sift_col_delta_part_map_share(mcx, m).cast()) })
}
impl CdVisible for McSeen {
    fn visible(&mut self, x: u32, cid: u32) -> bool {
        unsafe {
            if !(*self.vis).visible(x, cid) {
                return false;
            }
            if x >= 3 {
                let snap = &*(*self.vis).snap;
                if crate::leaf::snap_type_of(snap) != SNAPSHOT_MVCC || xid_precedes(x, crate::leaf::snap_xmin(snap)) {
                    if self.settled_through == 0 || xid_follows(x, self.settled_through) {
                        self.settled_through = x;
                    }
                }
            }
            true
        }
    }
}
#[derive(Debug)]
pub struct CdMcWatchReadReq<'a> {
    pub rel: &'a HostRel,
    pub entry: &'a CSiftPartitionEntry,
    pub vt: Option<&'a CSiftPartTailView>,
    pub ver: u64,
    pub anchor: &'a CSiftColDeltaAnchor,
    pub watch: &'a CSiftColDeltaWatch,
    pub prune: &'a CSiftColDeltaPrune,
    pub visit: PageVisit<'a, WatchVisitFn>,
}
pub unsafe fn cd_mc_watch_read_try(
    CdMcWatchReadReq { rel, entry, vt, ver, anchor, watch, prune, visit }: CdMcWatchReadReq<'_>,
    result: &mut CSiftColDeltaWatchRead,
) -> Result<bool, SiftError> {
    let direct = vt.filter(|v| ver == 0 || !v.cd_entries.is_null());
    let guarded = direct.is_none()
        && anchor.flags & crate::common::SIFT_CDLA_INDEXED_DIR != 0
        && !part_change_held(rel, entry.part_id);
    let _guard = guarded.then(|| crate::types::StructReadGuard::begin(rel)).transpose()?;
    unsafe {
        if guarded {
            let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
            if !crate::host::sift_part_tail_read_chain(rel, ptr::from_ref(entry).cast(), 0, prune.part_gen, &mut tv)
                || !tv.has_col_delta
                || tv.col_delta.delta_head_blkno != anchor.delta_head_blkno
                || tv.col_delta.npages < anchor.npages
            {
                return Ok(false);
            }
        }
        let entries = direct.and_then(|v| {
            (!v.cd_entries.is_null())
                .then(|| sift_pg_base::guard::opt_slice(v.cd_entries.cast(), v.ncd_entries as usize))
        });
        let read = sift_col_delta_watch_read(
            rel,
            entry,
            (anchor, entries),
            (if direct.is_some() { ver } else { 0 }, watch),
            Some(prune),
            |blk, page, used| visit.visit(blk, page, used),
        );
        *result = read.unwrap_or_default();
        Ok(read.is_some())
    }
}
pub fn cd_page_chain_pages(page: &[u8; BLCKSZ]) -> c_int {
    c_int::from(u16::from_ne_bytes([page[SIFT_PAGE_HDR_SIZE + 18], page[SIFT_PAGE_HDR_SIZE + 19]]))
}
pub fn cdf_stage_rs(
    txn: &mut CTxnStage,
    part_id: u64,
    key: &[u8; SIFT_BOUND_BYTES],
    manifest_gen: u64,
    record: &[u8],
    anchor_tid: u64,
) -> Result<(), SiftError> {
    let Some(header) = record.first_chunk::<{ size_of::<CSiftColDeltaEntryHdr>() }>() else {
        return Err(SiftError::invariant("short staged column delta header"));
    };
    let bytes = unsafe { header.as_ptr().cast::<CSiftColDeltaEntryHdr>().read_unaligned() }.rec_bytes;
    if usize::from(bytes) != record.len() {
        return Err(SiftError::invariant("staged column delta length mismatch"));
    }
    crate::leaf::cd_visit_id(19);
    let mut cd_p = txn.host_stage.cast::<CSiftColDeltaStage>();
    if cd_p.is_null() {
        let top = sift_f2_pg_top_xact_cx()?;
        cd_p = ptr::from_mut(top.zeroed::<CSiftColDeltaStage>()?.leak());
        txn.host_stage = cd_p.cast();
        txn.host_event = Some(sift_col_delta_stage_event);
        txn.host_holds_in = Some(sift_col_delta_stage_holds_in);
    }
    let env = crate::leaf::cd_env_io()?;
    let it = unsafe { &mut *sift_col_delta_stage_add(cd_p, part_id, key.as_ptr(), env.subxid, record.as_ptr()) };
    it.manifest_gen = manifest_gen;
    it.anchor_tid = anchor_tid;
    txn.host_pending += 1;
    let bytes = unsafe { (*cd_p).bytes };
    unsafe { sift_stage_host_staged(txn, bytes) };
    Ok(())
}
pub fn cdf_subxact_rs(txn: &mut CTxnStage, sub: u32, par: u32, commit: bool) -> Result<(), SiftError> {
    crate::leaf::cd_visit_n(20, 1);
    let cd_p = txn.host_stage.cast::<CSiftColDeltaStage>();
    if commit {
        unsafe {
            sift_col_delta_stage_promote_sub(&mut *cd_p, sub, par);
            let half_moved = &mut (*cd_p).half_moved;
            *half_moved = if *half_moved == sub { par } else { *half_moved };
        }
    } else {
        let bytes = unsafe {
            sift_col_delta_stage_drop_sub(cd_p, sub);
            let half_moved = &mut (*cd_p).half_moved;
            *half_moved = if *half_moved >= sub { 0 } else { *half_moved };
            (*cd_p).bytes
        };
        if bytes == 0 {
            txn.host_pending = 0;
        }
        unsafe { sift_stage_host_dropped(txn, bytes) };
    }
    Ok(())
}
pub fn cdf_finish_rs(txn: &mut CTxnStage) -> Result<(), SiftError> {
    unsafe {
        let host = core::mem::take(&mut txn.host_stage);
        sift_col_delta_stage_free(host.cast());
    }
    sift_mem_trim_if_free(128 * 1024);
    Ok(())
}
fn half_moved_error(name: &str) -> SiftError {
    crate::common::raise_pg_err(
        crate::common::TABLE_ERR_SERIALIZATION_FAILURE,
        &format!("sift: a statement failed while it moved changed rows of \"{name}\" to new versions"),
        None,
        Some("Roll back to a savepoint from before those rows were changed, or run the transaction again."),
    )
}
pub fn cdf_flush_rs(rel: &HostRel, txn: PgRef<'_, CTxnStage>, pr: bool, at_end: bool) -> Result<(), SiftError> {
    crate::leaf::cd_visit_n(21, 1);
    let stage = unsafe { (*txn.as_ptr()).host_stage.cast::<CSiftColDeltaStage>() };
    if unsafe { (*stage).flushing } {
        return Ok(());
    }
    if unsafe { (*stage).half_moved } != 0 {
        let name = unsafe { crate::common::cstr_str(sift_pg_base::pg::externs::sift_r3_host_rel_name(rel.as_ptr())) };
        return Err(half_moved_error(name));
    }
    if at_end {
        let top_xid = crate::leaf::lock_top_xid()? as u32;
        unsafe {
            sift_col_delta_stage_normalize_top(&mut *stage, top_xid);
            sift_col_delta_stage_coalesce(stage)?;
        }
    }
    let top = sift_f2_pg_top_xact_cx()?;
    let sc = crate::leaf::alloc_mcxt(top, c"sift column delta flush")?;
    let _cal_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(sc.as_ptr().cast()) };
    unsafe { (*stage).flushing = true };
    let res = unsafe {
        sift_pg_base::pg::pg_try_call(|| -> Result<(), SiftError> {
            let st = store_open_impl(rel)?.as_ptr();
            let next = sift_f2d_read_next_fxid();
            sift_rs_col_delta_flush_stage_loop(
                sift_pg_base::pg::held(rel.as_ptr()),
                st,
                txn.as_ptr(),
                &mut *stage,
                pr,
                next,
            )
        })
    };
    unsafe { (*stage).flushing = false };
    drop(_cal_mcxt);
    unsafe { crate::host::sift_mem_delete_release(sc.as_ptr().cast()) };
    res.flatten()?;
    unsafe {
        (*txn.as_ptr()).host_pending = (*stage).n as u32;
        sift_stage_host_dropped(&mut *txn.as_ptr(), (*stage).bytes)
    };
    Ok(())
}
pub unsafe fn cdf_stage_event_try(
    rel: Option<&HostRel>,
    st: PgRef<'_, CTxnStage>,
    ev: c_int,
    sub: u32,
    par: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        match ev {
            0 | 1 | 2 => {
                let Some(rel) = rel else {
                    return Err(sift_host::SiftError::invariant("column delta flush event without relation"));
                };
                cdf_flush_rs(rel, st, ev == 0, ev == 2)
            }
            3 | 4 => cdf_subxact_rs(&mut *st.as_ptr(), sub, par, ev == 4),
            5 => cdf_finish_rs(&mut *st.as_ptr()),
            _ => Ok(()),
        }
    }
}
/* ---- C-ABI trampolines for `sift_delta_writer` ops table ---- */
pub extern "C" fn sift_rs_cdf_stage_cb(
    txn: Option<&mut crate::types::CTxnStage>,
    p: u64,
    k: Option<&u8>,
    mg: u64,
    r: Option<&CSiftColDeltaEntryHdr>,
    a: u64,
) {
    let (Some(txn), Some(k), Some(r)) = (txn, k, r) else {
        return;
    };
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            let r_ptr = ptr::from_ref(r).cast::<u8>();
            let size = ptr::from_ref(r).read_unaligned().rec_bytes;
            let record = sift_pg_base::guard::opt_slice(r_ptr, usize::from(size));
            cdf_stage_rs(txn, p, &*ptr::from_ref(k).cast(), mg, record, a)
        })
    };
}
pub extern "C" fn sift_rs_cdf_flush_cb(
    rel: Option<&mut HostRel>,
    txn: Option<&mut crate::types::CTxnStage>,
    pr: bool,
    at_end: bool,
) {
    let Some(rel) = rel else {
        return;
    };
    let rel_ptr = ptr::from_mut(rel);
    let txn_ptr = txn.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        crate::common::tbl_pg_void(rel_ptr, || {
            cdf_flush_rs(
                rel,
                PgRef::from_raw(txn_ptr).ok_or_else(|| SiftError::invariant("missing column delta stage"))?,
                pr,
                at_end,
            )
        })
    };
}
pub extern "C" fn sift_rs_cdf_subxact_cb(txn: Option<&mut crate::types::CTxnStage>, sub: u32, par: u32, commit: bool) {
    let Some(txn) = txn else {
        return;
    };
    unsafe { crate::common::tbl_pg_void(ptr::null_mut(), || cdf_subxact_rs(txn, sub, par, commit)) };
}
pub extern "C" fn sift_rs_cdf_finish_cb(txn: Option<&mut crate::types::CTxnStage>) {
    let Some(txn) = txn else {
        return;
    };
    unsafe { crate::common::tbl_pg_void(ptr::null_mut(), || cdf_finish_rs(txn)) };
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftDeltaWriterOps {
    stage: extern "C" fn(Option<&mut CTxnStage>, u64, Option<&u8>, u64, Option<&CSiftColDeltaEntryHdr>, u64),
    flush: extern "C" fn(Option<&mut HostRel>, Option<&mut CTxnStage>, bool, bool),
    subxact: extern "C" fn(Option<&mut CTxnStage>, u32, u32, bool),
    finish: extern "C" fn(Option<&mut CTxnStage>),
}
#[unsafe(no_mangle)]
pub static sift_delta_writer: CSiftDeltaWriterOps = CSiftDeltaWriterOps {
    stage: sift_rs_cdf_stage_cb,
    flush: sift_rs_cdf_flush_cb,
    subxact: sift_rs_cdf_subxact_cb,
    finish: sift_rs_cdf_finish_cb,
};
