//! Direct Rust replacement for `src/host_pg/table_f2_cd_maint_pg.c` (col_delta
//! mapcache host hooks, flush/relocate/fallback, and delta writer ops).

#[path = "cd_maint_flush.rs"]
mod flush;
pub(crate) use flush::*;

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_BOUND_COMPS};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2_fsm_manifest_ffi::col_delta_coalesce_ffi::sift_col_delta_stage_coalesce;
use crate::f2_fsm_manifest_ffi::col_delta_types::{CSiftColDeltaStage, CSiftStageColDelta};
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::{read_parts_vec, sift_manifest_read_col_delta};
use crate::f2_fsm_manifest_ffi::mf_rt_read::StructReadGuard;
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner;
use crate::f2_storage::col_delta::host_fb::sift_cdi_fallback;
use crate::f2_storage::col_delta::srv_stage::sift_cdi_locate_published;
use crate::f2_storage::store::sift_f2_store_pack_row;
use crate::f2_storage::store::store_open_impl;
use crate::f2_storage::store::types::CSiftCell;
use crate::f2_storage::store::types_scan::{CSiftF2GranuleBuf, CSiftTblVis};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2Store, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::compact_core_ffi::vac_req_plan_api::sift_f2_maint_request_tier;
use crate::f2d_storage_ffi::compact_core_ffi::vac_run_api::{
    sift_f2_fold_due, sift_part_lock_acquire,
};
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::CSiftF2Loc;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate_ops::locate_checked_packed_res;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::partentry_disk_tail_blk;
use crate::f2d_storage_ffi::pg_prims::{
    sift_f2_pg_check_interrupts_try, sift_r3_del_manifest_find_entry_try,
};
use crate::ffi_guard;
use crate::flip4_table_f2::cd_bridge::sift_rs_all_gens_present_sorted;
use crate::flip4_table_f2::cd_maint_ffi::{
    sift_rs_cdf_build_batch, sift_rs_cdf_release_run, sift_rs_cdf_run_fast_check,
    sift_rs_cdf_run_gens_in, sift_rs_cdf_split_fallback,
};
use crate::flip4_table_f2::cd_watch::CSiftColDeltaWatchRead;
use crate::guard::host_try;
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_core_ffi::cachebudget::CCacheKind;
use crate::r3_core_ffi::cachebudget_evict::{
    sift_cache_limit_bytes, sift_cache_register, sift_cache_scan_bytes,
};
use crate::r3_core_ffi::dispatch::{sift_subxact_callback, sift_xact_callback};
use crate::r3_core_ffi::memtrack::{sift_mem_release_os, sift_mem_trim_if_free};
use crate::r3_core_ffi::part_lock::sift_part_lock_release;
use crate::r3_core_ffi::xid_cache::sift_xid_cache_status;
use crate::r3_f2_fm_ffi::col_delta_core::chain::sift_col_delta_batch_free;
use crate::r3_f2_fm_ffi::col_delta_core::sift_col_delta_decode_col;
use crate::r3_f2_fm_ffi::col_delta_core::stage::{
    sift_col_delta_stage_free, sift_col_delta_stage_holds_in, sift_col_delta_stage_normalize_top,
    sift_col_delta_stage_promote_sub,
};
use crate::r3_f2_fm_ffi::col_delta_overlay::sift_col_delta_collected;
use crate::r3_f2_fm_ffi::fm_entry_ffi::{
    sift_col_delta_chain_append, sift_col_delta_collector_new, sift_col_delta_part_map_context,
    sift_col_delta_part_map_merge, sift_col_delta_part_map_share, sift_col_delta_stage_add,
    sift_col_delta_stage_book, sift_col_delta_stage_compact, sift_col_delta_stage_drop_sub,
    sift_col_delta_stage_release,
};
use crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_read_next_fxid;
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_unref;
use crate::r3_f2_gp_ffi::gbuf_ffi::sift_cache_commit;
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::CStageBy;
use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::tail::sift_r3_stage_delete_update;
use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::{
    sift_r3_stage_add, sift_r3_stage_get, sift_stage_has_pending, sift_stage_host_dropped,
};
use crate::r3_f2_gp_ffi::l0_ffi::stage_api::{sift_stage_conflict_in, sift_stage_host_staged};
use crate::r3_f2_gp_ffi::l0_ffi::stage_del::sift_stage_delete_sub;
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_r3_row_key;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset};
use crate::r3_tbl2_ffi::SNAPSHOT_MVCC;
use crate::r3_tbl2_ffi::cd_api::{sift_col_delta_disk_append_in_place, sift_col_delta_sorted_gens};
use crate::r3_tbl2_ffi::cd_api_ext::sift_col_delta_watch_read;
use crate::r3_tbl2_ffi::cd_api_io::sift_col_delta_stage_event;
use crate::r3_tbl2_ffi::cd_compact::{CSiftColDeltaBatch, CSiftColDeltaEntryHdr};
use crate::r3_tbl2_ffi::cd_dir_cov::{CSiftColDeltaDirEntry, CSiftColDeltaPrune};
use crate::r3_tbl2_ffi::cd_flush::sift_rs_col_delta_flush_stage_loop;
use crate::r3_tbl2_ffi::cd_mapcache::{
    CMapCacheReqInfo, CMapTailInfo, CSiftColDeltaWatch, sift_rs_mc_evict_all, sift_rs_mc_evict_one,
    sift_rs_mc_invalidate, sift_rs_mc_oldest, sift_rs_mc_xact_event,
};
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;
use crate::r3_tbl2_ffi::lock_row::sift_tbl_f2_record_update;
use crate::r3_tbl2_ffi::pg_leaf::cd_disk::{
    CSiftColDeltaPatch, DiskChainRs, cd_anchor_has_chain, cd_anchor_sane, cd_disk_release_and_free,
    sift_col_delta_disk_writer, sift_col_delta_watch_read_safe,
};
use crate::r3_tbl2_ffi::pg_leaf::cd_exec::{
    CSiftColDeltaOps, sift_col_delta_ops_init, sift_col_delta_ops_make,
};
use crate::r3_tbl2_ffi::pg_leaf::dml::dml_rel_ctx;
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, cd_op, d_op, hold_gbuf_try, lock_op, sift_f2_pg_gate, sift_f2_pg_rel_info,
    sift_f2_pg_snap_info, sift_f2_pg_top_xact_cx, sift_f2_pg_xid_flags,
};
use crate::r3_tbl2_ffi::tbl_dml::sift_rs_tbl_f2_tid_next;
use crate::r3_tbl2_ffi::tbl_f2_api_dml_scan::sift_tbl_f2_publish_staged;
use crate::r3_tbl2_ffi::tbl_f2_api_slot_vac::sift_tbl_f2_store_locked_row;
use crate::r3_tbl2_ffi::tbl_gcache_fb::sift_rs_f2_locate_cached_read;
use crate::r3_tbl2_ffi::tbl_mvcc::sift_rs_tbl_f2_delta_visible;
use crate::r3_tbl2_ffi::tbl_row_orch::row_state_at_inner;

const SIFT_PAGE_HDR_SIZE: usize = 24;
const SIFT_XSTAT_COMMITTED: c_int = 1;
const SIFT_COL_DELTA_MAX_PAGES: u32 = 60000;
const SIFT_COL_DELTA_FOLD_MAX_PAGES: u16 = 16;
const SIFT_F2_GATE_COL_DELTA: c_int = 34;
const SIFT_F2_GATE_COL_DELTA_RUN: c_int = 35;
const SIFT_PART_CHANGE: c_int = 20986;
const SHARE_LOCK: c_int = 5;
const EXCLUSIVE_LOCK: c_int = 7;
const SIFT_RETRY_TRIES: usize = 64;
const SIFT_CDCOL_IS_NULL: u8 = 1;
const SIFT_CDCOL_KIND_MASK: u8 = 6;
const SIFT_MK_COMPACT_PART: c_int = 3;
const SIFT_MK_COMPACT_L2: c_int = 11;
const SIFT_TIER_P1: c_int = 1;
const SIFT_TIER_P2: c_int = 2;

#[repr(C)]
struct McNewsPrefix {
    vis: *mut CSiftTblVis,
    _sk_ctx: *mut c_void,
    _sk_fn: *mut c_void,
    settled_through: u32,
}

unsafe extern "C" {
    fn sift_f2_invalidator_register(cb: unsafe extern "C" fn(u32));
    fn sift_f2_gbuf_unhold(gb: *mut c_void);

    fn sift_part_appends(loc: *const CRelFileLocator, part_id: u32) -> u64;
    fn sift_horizon(rel: *mut c_void) -> u64;
}

#[inline]
fn cd_index_max_pages(part_bytes: u64, limit: u32) -> u32 {
    let share = part_bytes / (8192 * 16);
    let cap = (2 * u64::from(SIFT_COL_DELTA_FOLD_MAX_PAGES)).max(share);
    cap.min(u64::from(limit)) as u32
}

struct SyncCacheKind(CCacheKind);
unsafe impl Sync for SyncCacheKind {}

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
    unsafe { sift_rs_mc_xact_event(ev, false) };
}

unsafe extern "C" fn mc_subxact_cb(ev: c_int, _s: u32, _p: u32, _arg: *mut c_void) {
    unsafe { sift_rs_mc_xact_event(ev, true) };
}

/* ---- Mapcache hooks (`cd_mapcache.rs`, `cd_maint_orch.rs`) ---- */

pub(crate) unsafe fn mc_register_hooks() {
    unsafe {
        sift_cache_register(&MC_KIND.0);
        sift_f2_invalidator_register(sift_rs_mc_invalidate);
        sift_xact_callback(Some(mc_xact_cb), ptr::null_mut());
        sift_subxact_callback(Some(mc_subxact_cb), ptr::null_mut());
    }
}

pub(crate) fn mc_cache_commit() -> bool {
    unsafe { sift_cache_commit() }
}

pub(crate) unsafe fn mc_xid_in_snap(x: u32, v_p: *mut c_void) -> bool {
    let v = unsafe { &*v_p.cast::<CSiftTblVis>() };
    let mut io = CSiftF2PgIo {
        a: 1,
        p1: v.snap,
        b: x,
        ..Default::default()
    };
    let _ = cd_op(8, &mut io);
    io.b0
}

pub(crate) unsafe fn mc_xid_settled_status(
    v_p: *mut c_void,
    x: u32,
    cur: *mut bool,
    ip: *mut bool,
    xs: *mut c_int,
    ab: *mut bool,
) {
    let v = unsafe { &mut *v_p.cast::<CSiftTblVis>() };
    let fl = unsafe { sift_f2_pg_xid_flags(x) };
    let is_cur = (fl & 1) != 0;
    unsafe { *cur = is_cur };
    if v.xc.is_mvcc {
        let st = unsafe { sift_xid_cache_status(ptr::from_mut(&mut v.xc).cast(), x) };
        let did_abort = if st != SIFT_XSTAT_COMMITTED {
            let mut aio = CSiftF2PgIo {
                a: 2,
                b: x,
                ..Default::default()
            };
            let _ = cd_op(8, &mut aio);
            aio.b0
        } else {
            false
        };
        unsafe {
            *ip = false;
            *xs = st;
            *ab = did_abort;
        }
    } else {
        unsafe {
            *ip = if is_cur { false } else { (fl & 2) != 0 };
            *xs = 0;
            *ab = false;
        }
    }
}

pub(crate) unsafe fn mc_map_ref_checked(pm: *mut c_void, ng: u32, o: *mut *mut c_void) -> bool {
    if !pm.is_null() {
        let mut p_ng = 0u32;
        let mut _b = 0usize;
        unsafe { cd_pm_info(pm, &mut p_ng, &mut _b) };
        if p_ng > ng {
            return false;
        }
    }
    unsafe { *o = crate::r3_tbl2_ffi::pg_leaf::col_delta_part_map_ref(pm) };
    true
}

pub(crate) unsafe fn mc_map_ref(pm: *mut c_void) -> *mut c_void {
    unsafe { crate::r3_tbl2_ffi::pg_leaf::col_delta_part_map_ref(pm) }
}

pub(crate) unsafe fn mc_req_info_try(
    rel: *mut c_void,
    e_p: *const c_void,
    v_p: *mut c_void,
    o_p: *mut CMapCacheReqInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let e = unsafe { &*e_p.cast::<CSiftPartitionEntry>() };
        let v = unsafe { &*v_p.cast::<CSiftTblVis>() };
        let mut loc = CRelFileLocator::default();
        let (mut rh, mut rfl) = (0u32, 0u8);
        unsafe { sift_f2_pg_rel_info(rel, &mut loc, ptr::null_mut(), &mut rh, &mut rfl) };
        let mut snap_ty = 0i32;
        let (mut xmin, mut xmax) = (0u32, 0u32);
        unsafe {
            sift_f2_pg_snap_info(
                v.snap,
                &mut snap_ty,
                ptr::null_mut(),
                &mut xmin,
                &mut xmax,
                ptr::null_mut(),
            )
        };
        let is_mvcc = snap_ty == SNAPSHOT_MVCC;
        let mut sio = CSiftF2PgIo {
            a: 0,
            p1: v.snap,
            ..Default::default()
        };
        cd_op(8, &mut sio)?;
        unsafe {
            *o_p = CMapCacheReqInfo {
                loc: sift_shm::RelFileLocator {
                    spc_oid: loc.spc_oid,
                    db_oid: loc.db_oid,
                    rel_number: loc.rel_number,
                },
                relhash: rh,
                part_id: e.part_id,
                entry_flags: e.flags,
                manifest_blk: e.manifest_blk,
                manifest_gen: e.manifest_gen,
                disk_tail_blk: partentry_disk_tail_blk(e),
                appends: sift_part_appends(&loc, e.part_id as u32),
                recovery: (rfl & (1 << 1)) != 0,
                snap_type: snap_ty,
                serializable: v.serializable,
                snap_xmin: if is_mvcc { xmin } else { 0 },
                snap_xmax: if is_mvcc { xmax } else { 0 },
                suboverflowed: is_mvcc && sio.b0,
                xcnt: if is_mvcc { sio.b } else { 0 },
                subxcnt: if is_mvcc { sio.c as i32 } else { 0 },
                xip: if is_mvcc { sio.p2.cast() } else { ptr::null() },
                subxip: if is_mvcc { sio.p3.cast() } else { ptr::null() },
                cache_limit: sift_cache_limit_bytes() as usize,
                scan_bytes: sift_cache_scan_bytes() as usize,
            };
        }
        Ok(())
    })
}

pub(crate) unsafe fn mc_tail_info_try(
    rel: *mut c_void,
    e_p: *const c_void,
    vt_p: *const c_void,
    o_p: *mut CMapTailInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut tv: CSiftPartTailView = unsafe { zeroed() };
        if !vt_p.is_null() {
            tv = unsafe { *vt_p.cast::<CSiftPartTailView>() };
        } else {
            part_tail_read_inner(rel, unsafe { &*e_p.cast::<SiftPartitionEntry>() }, unsafe {
                &mut *ptr::from_mut(&mut tv).cast()
            })?;
        }
        let anc: CSiftColDeltaAnchor =
            unsafe { core::ptr::read(ptr::from_ref(&tv.col_delta).cast()) };
        let ok = cd_anchor_sane(&anc) && cd_anchor_has_chain(&anc);
        unsafe {
            *o_p = CMapTailInfo {
                has_col_delta: tv.has_col_delta,
                anchor_ok: ok,
                anchor: anc,
                tail_blk: tv.tail_blk,
                tail_seq: tv.tail_seq,
            };
        }
        Ok(())
    })
}

pub(crate) fn cd_is_serializable() -> bool {
    let mut env = CSiftF2PgIo::default();
    let _ = cd_op(1, &mut env);
    env.b0
}

pub(crate) fn cd_mem_trim(b: usize) {
    unsafe { sift_mem_trim_if_free(b) };
}

pub(crate) fn cd_mem_release_os(b: usize) {
    unsafe { sift_mem_release_os(b) };
}

pub(crate) fn cd_collector_new() -> *mut c_void {
    unsafe { sift_col_delta_collector_new() }.cast()
}

pub(crate) unsafe fn cd_mc_map_with_try(
    base: *mut c_void,
    goes: bool,
    c: *mut c_void,
    pg: u64,
    ng: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if unsafe { sift_col_delta_collected(c.cast()) } == 0 {
            unsafe { *out = crate::r3_tbl2_ffi::pg_leaf::col_delta_part_map_ref(base) };
            return Ok(());
        }
        let cur = unsafe { sift_r3_mcxt_current() };
        let mcx = unsafe { sift_col_delta_part_map_context(cur.cast()) };
        let old = unsafe { sift_r3_mcxt_switch(mcx.cast()) };
        let m = unsafe { sift_col_delta_part_map_merge(base.cast(), goes, c.cast(), pg, ng) };
        unsafe { sift_r3_mcxt_switch(old) };
        unsafe { *out = sift_col_delta_part_map_share(mcx, m).cast() };
        Ok(())
    })
}

unsafe extern "C" fn mc_s_vis_cb(ctx: *mut c_void, x: u32, cid: u32) -> bool {
    let n = unsafe { &mut *ctx.cast::<McNewsPrefix>() };
    if !unsafe { sift_rs_tbl_f2_delta_visible(n.vis.cast(), x, cid) } {
        return false;
    }
    if x >= 3 {
        let mut snap_ty = 0i32;
        let mut xmin = 0u32;
        unsafe {
            sift_f2_pg_snap_info(
                (*n.vis).snap,
                &mut snap_ty,
                ptr::null_mut(),
                &mut xmin,
                ptr::null_mut(),
                ptr::null_mut(),
            );
        }
        if snap_ty != SNAPSHOT_MVCC || (x.wrapping_sub(xmin) as i32) < 0 {
            if n.settled_through == 0 || (x.wrapping_sub(n.settled_through) as i32) > 0 {
                n.settled_through = x;
            }
        }
    }
    true
}

pub(crate) unsafe fn cd_mc_vis_init(
    ops: *mut c_void,
    tail_ops: *mut c_void,
    news: *mut c_void,
    vis: *mut c_void,
) {
    unsafe {
        sift_col_delta_ops_make(ops.cast::<CSiftColDeltaOps>(), news, mc_s_vis_cb);
        sift_col_delta_ops_init(tail_ops.cast::<CSiftColDeltaOps>(), vis);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cd_mc_watch_read_try(
    rel: *mut c_void,
    e: *const c_void,
    vt: *const c_void,
    ver: u64,
    a: *const CSiftColDeltaAnchor,
    w: *const CSiftColDeltaWatch,
    pr: *const CSiftColDeltaPrune,
    v: unsafe extern "C" fn(*mut c_void, u32, *const c_char, u32) -> bool,
    arg: *mut c_void,
    r: *mut CSiftColDeltaWatchRead,
    out_adv: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let use_direct = !vt.is_null()
            && (ver == 0 || !unsafe { (*vt.cast::<CSiftPartTailView>()).cd_entries }.is_null());
        let adv = if use_direct {
            let ents = unsafe { (*vt.cast::<CSiftPartTailView>()).cd_entries };
            unsafe {
                sift_col_delta_watch_read(
                    rel,
                    e,
                    a,
                    ents.cast(),
                    ver,
                    w,
                    pr,
                    v as *mut c_void,
                    arg,
                    r,
                )
            }
        } else {
            unsafe {
                sift_col_delta_watch_read_safe(rel, e.cast(), a, w, pr, v as *mut c_void, arg, r)
            }
        };
        unsafe { *out_adv = adv };
        Ok(())
    })
}

pub(crate) unsafe fn cd_page_chain_pages(pg: *const c_char) -> c_int {
    c_int::from(unsafe { *pg.cast::<u8>().add(SIFT_PAGE_HDR_SIZE + 18).cast::<u16>() })
}

pub(crate) unsafe fn cd_pm_info(pm: *const c_void, ng: *mut u32, bytes: *mut usize) {
    let mut io = CSiftF2PgIo {
        a: 14,
        cp0: pm,
        ..Default::default()
    };
    let _ = cd_op(7, &mut io);
    unsafe {
        *ng = io.b;
        *bytes = io.u1 as usize;
    }
}

pub(crate) unsafe fn cd_vt_entries(vt: *const c_void) -> *const CSiftColDeltaDirEntry {
    if vt.is_null() {
        ptr::null()
    } else {
        unsafe { (*vt.cast::<CSiftPartTailView>()).cd_entries.cast() }
    }
}

pub(crate) unsafe fn cdf_stage_rs(
    txn: *mut c_void,
    p: u64,
    k: *const u8,
    mg: u64,
    r: *const u8,
    a: u64,
) -> Result<(), SiftError> {
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 4,
            b: 19,
            ..Default::default()
        },
    );
    let mut cd_p = crate::r3_tbl2_ffi::pg_leaf::cd_stage_get_cd(txn)?;
    if cd_p.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        let top = unsafe { sift_f2_pg_top_xact_cx() };
        cd_p = unsafe {
            sift_host_alloc(
                top.cast(),
                ptr::null_mut(),
                size_of::<CSiftColDeltaStage>(),
                8,
                true,
                &mut eb,
            )
        }
        .cast();
        if cd_p.is_null() {
            return Err(SiftError::oom("col_delta stage", ""));
        }
        cd_op(
            7,
            &mut CSiftF2PgIo {
                a: 16,
                p1: txn,
                p2: cd_p,
                p3: sift_col_delta_stage_event as *mut c_void,
                cp0: sift_col_delta_stage_holds_in as *const c_void,
                ..Default::default()
            },
        )?;
    }
    let mut env = CSiftF2PgIo::default();
    cd_op(1, &mut env)?;
    let it = unsafe { &mut *sift_col_delta_stage_add(cd_p.cast(), p, k, env.b, r) };
    it.manifest_gen = mg;
    it.anchor_tid = a;
    cd_op(
        7,
        &mut CSiftF2PgIo {
            a: 17,
            p1: txn,
            b: 1,
            ..Default::default()
        },
    )?;
    let bytes = unsafe { (*cd_p.cast::<CSiftColDeltaStage>()).bytes };
    unsafe { sift_stage_host_staged(txn.cast(), bytes) };
    Ok(())
}

pub(crate) unsafe fn cdf_subxact_rs(
    txn: *mut c_void,
    sub: u32,
    par: u32,
    commit: bool,
) -> Result<(), SiftError> {
    crate::r3_tbl2_ffi::pg_leaf::cd_visit_n(20, 1);
    let cd_p = crate::r3_tbl2_ffi::pg_leaf::cd_stage_get_cd(txn)?.cast::<CSiftColDeltaStage>();
    if commit {
        unsafe { sift_col_delta_stage_promote_sub(cd_p, sub, par) };
    } else {
        unsafe { sift_col_delta_stage_drop_sub(cd_p, sub) };
        let bytes = unsafe { (*cd_p).bytes };
        if bytes == 0 {
            cd_op(
                7,
                &mut CSiftF2PgIo {
                    a: 17,
                    p1: txn,
                    b: 0,
                    ..Default::default()
                },
            )?;
        }
        unsafe { sift_stage_host_dropped(txn.cast(), bytes) };
    }
    Ok(())
}

pub(crate) unsafe fn cdf_finish_rs(txn: *mut c_void) -> Result<(), SiftError> {
    let mut sio = CSiftF2PgIo {
        a: 15,
        p1: txn,
        ..Default::default()
    };
    cd_op(7, &mut sio)?;
    unsafe { sift_col_delta_stage_free(sio.p2.cast()) };
    cd_op(
        7,
        &mut CSiftF2PgIo {
            a: 16,
            p1: txn,
            p2: ptr::null_mut(),
            b0: true,
            ..Default::default()
        },
    )?;
    unsafe { sift_mem_trim_if_free(128 * 1024) };
    Ok(())
}

pub(crate) unsafe fn cdf_flush_rs(
    rel: *mut c_void,
    txn: *mut c_void,
    pr: bool,
    at_end: bool,
) -> Result<(), SiftError> {
    crate::r3_tbl2_ffi::pg_leaf::cd_visit_n(21, 1);
    let cd = unsafe {
        &mut *crate::r3_tbl2_ffi::pg_leaf::cd_stage_get_cd(txn)?.cast::<CSiftColDeltaStage>()
    };
    if cd.flushing {
        return Ok(());
    }
    if at_end {
        let mut xio = CSiftF2PgIo {
            a: 1,
            ..Default::default()
        };
        let _ = lock_op(8, &mut xio);
        unsafe {
            sift_col_delta_stage_normalize_top(cd, xio.u0 as u32);
            sift_col_delta_stage_coalesce(cd);
        }
    }
    let top = unsafe { sift_f2_pg_top_xact_cx() };
    let sc = crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt(top, c"sift column delta flush")?;
    let cal = unsafe { sift_r3_mcxt_switch(sc) };
    cd.flushing = true;
    let res = (|| -> Result<(), SiftError> {
        let st = store_open_impl(rel)?;
        let next = unsafe { sift_f2d_read_next_fxid() };
        host_try(|eb| unsafe {
            sift_rs_col_delta_flush_stage_loop(
                rel,
                st.cast(),
                txn,
                ptr::from_mut(cd).cast(),
                pr,
                next,
                eb,
            )
        })
    })();
    cd.flushing = false;
    unsafe { sift_r3_mcxt_switch(cal) };
    let _ = cd_op(
        8,
        &mut CSiftF2PgIo {
            a: 5,
            p1: sc,
            ..Default::default()
        },
    );
    res?;
    cd_op(
        7,
        &mut CSiftF2PgIo {
            a: 17,
            p1: txn,
            b: 2,
            c: cd.n as u32,
            ..Default::default()
        },
    )?;
    unsafe { sift_stage_host_dropped(txn.cast(), cd.bytes) };
    Ok(())
}

pub(crate) unsafe fn cdf_stage_event_try(
    rel: *mut c_void,
    st: *mut c_void,
    ev: c_int,
    sub: u32,
    par: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        match ev {
            0 | 1 | 2 => unsafe { cdf_flush_rs(rel, st, ev == 0, ev == 2) },
            3 | 4 => unsafe { cdf_subxact_rs(st, sub, par, ev == 4) },
            5 => unsafe { cdf_finish_rs(st) },
            _ => Ok(()),
        }
    })
}

/* ---- C-ABI trampolines for `sift_delta_writer` ops table ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdf_stage_cb(
    txn: *mut c_void,
    p: u64,
    k: *const u8,
    mg: u64,
    r: *const u8,
    a: u64,
) {
    unsafe {
        crate::r3_tbl2_ffi::tbl_pg_void(ptr::null_mut(), || cdf_stage_rs(txn, p, k, mg, r, a))
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdf_flush_cb(
    rel: *mut c_void,
    txn: *mut c_void,
    pr: bool,
    at_end: bool,
) {
    unsafe { crate::r3_tbl2_ffi::tbl_pg_void(rel, || cdf_flush_rs(rel, txn, pr, at_end)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdf_subxact_cb(
    txn: *mut c_void,
    sub: u32,
    par: u32,
    commit: bool,
) {
    unsafe {
        crate::r3_tbl2_ffi::tbl_pg_void(ptr::null_mut(), || cdf_subxact_rs(txn, sub, par, commit))
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdf_finish_cb(txn: *mut c_void) {
    unsafe { crate::r3_tbl2_ffi::tbl_pg_void(ptr::null_mut(), || cdf_finish_rs(txn)) };
}

#[repr(C)]
pub struct CSiftDeltaWriterOps {
    stage: *const c_void,
    flush: *const c_void,
    subxact: *const c_void,
    finish: *const c_void,
}
unsafe impl Sync for CSiftDeltaWriterOps {}

#[unsafe(no_mangle)]
pub static sift_delta_writer: CSiftDeltaWriterOps = CSiftDeltaWriterOps {
    stage: sift_rs_cdf_stage_cb as *const c_void,
    flush: sift_rs_cdf_flush_cb as *const c_void,
    subxact: sift_rs_cdf_subxact_cb as *const c_void,
    finish: sift_rs_cdf_finish_cb as *const c_void,
};
