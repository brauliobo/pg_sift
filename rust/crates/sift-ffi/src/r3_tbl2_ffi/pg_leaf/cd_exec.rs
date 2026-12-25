//! Direct Rust replacement for `src/host_pg/table_f2_cd_exec_pg.c` (col_delta
//! point lookup, scan cache/attach, disk reader, ops, IO/plan/stage, writers_of).

#[path = "cd_exec_ops.rs"]
mod ops;
#[path = "cd_exec_stage.rs"]
mod stage;
pub(crate) use ops::*;
pub(crate) use stage::*;

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_PAGE_PAYLOAD};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;
use sift_shm::RelFileLocator;

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2_fsm_manifest_ffi::f2_rt_io_meta::sift_standby_recycled;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_manifest_read_col_delta;
use crate::f2_fsm_manifest_ffi::mf_rt_read::StructReadGuard;
use crate::f2_fsm_manifest_ffi::mf_rt_tail::{
    part_tail_read_captured_inner, part_tail_read_inner, sift_f2_cddir_handle_error,
    sift_part_tail_read_chain_at,
};
use crate::f2_fsm_manifest_ffi::pg_io::{
    sift_f2_pg_blk_read_try, sift_f2_pg_buf_unlock_release, sift_f2_pg_col_meta_read_try,
};
use crate::f2_storage::store::store_open_impl;
use crate::f2_storage::store::types::CSiftCell;
use crate::f2_storage::store::types_scan::{CSiftF2GranuleBuf, CSiftTblVis};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::compact_sink_ffi::sift_manifest_new_gen;
use crate::f2d_storage_ffi::f2_cache_ffi::CSiftPlanSnapshot;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::CSiftF2Loc;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    SIFT_PARTENTRY_TAIL_BACKED, partentry_disk_tail_blk,
};
use crate::f2d_storage_ffi::pg_prims::sift_r3_del_manifest_find_entry_try;
use crate::ffi_guard;
use crate::flip4_table_f2::cd_bridge::sift_rs_stage_plan_record_flags;
use crate::flip4_table_f2::cd_dir_cov::sift_cddir_cov_granule_dirty;
use crate::flip4_table_f2::cd_epq::CSiftColDeltaLast;
use crate::flip4_table_f2::cd_exec_ffi::{
    CVisitPageStats, sift_rs_cdi_admit_plan, sift_rs_cdp_visit_page, sift_rs_decode_head_mask_page,
    sift_rs_decode_head_page_stamp, sift_rs_point_tail_cache_hit, sift_rs_time_col_flags_for_att,
};
use crate::guard::host_try;
use crate::r3_aex_ffi::sift_host_mcxt_register_cb;
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_f2_fm_ffi::col_delta_core::chain::sift_col_delta_page_check;
use crate::r3_f2_fm_ffi::col_delta_core::sift_col_delta_encode;
use crate::r3_f2_fm_ffi::fm_entry_ffi::{
    sift_col_delta_apply_cells, sift_col_delta_build_part_map, sift_col_delta_chain_append,
    sift_col_delta_collect_record, sift_col_delta_judge, sift_col_delta_part_map_context,
    sift_col_delta_part_map_hold_in, sift_col_delta_part_map_share,
};
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_switch;
use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::sift_r3_stage_get;
use crate::r3_tbl2_ffi::cd_api::sift_cddir_chain_entries_cov;
use crate::r3_tbl2_ffi::cd_api_io::{
    CSiftColDeltaDiskReader, sift_col_delta_head_mask, sift_col_delta_load_map_pruned,
    sift_col_delta_mapcache_get, sift_tbl_cd_fresh_entry_into,
};
use crate::r3_tbl2_ffi::cd_compact::{
    CSiftColDeltaBatch, CSiftColDeltaChain, CSiftColDeltaEntryHdr,
};
use crate::r3_tbl2_ffi::cd_dir_cov::{
    CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftColDeltaPrune,
    sift_cddir_page_span,
};
use crate::r3_tbl2_ffi::cd_io::CHeadMaskInfo;
use crate::r3_tbl2_ffi::cd_orch::sift_tbl_cd_modify_verdict_into;
use crate::r3_tbl2_ffi::cd_point::{CPointTailView, CSiftColDeltaTarget};
use crate::r3_tbl2_ffi::cd_scan::{
    CScanMapKey, SiftColDeltaScanRs, sift_rs_col_delta_scan_granule_tv,
    sift_rs_col_delta_scan_release,
};
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;
use crate::r3_tbl2_ffi::pg_leaf::cache::{
    sift_col_delta_log_hdr, sift_col_delta_log_newest, sift_col_delta_log_prev,
};
use crate::r3_tbl2_ffi::pg_leaf::cd_disk::{
    CSiftColDeltaWriter, DiskChainRs, cd_anchor_has_chain, cd_anchor_none, cd_anchor_stamp,
    cd_chain_mask, cd_corrupt_err, sift_col_delta_disk_writer, sift_col_delta_load_chain_view,
    sift_col_delta_view_tail,
};
use crate::r3_tbl2_ffi::pg_leaf::cd_fold::sift_col_delta_foreign_writers;
use crate::r3_tbl2_ffi::pg_leaf::cd_maint::{cdf_flush_rs, cdf_stage_rs};
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, cd_op, d_op, sift_f2_pg_gate, sift_f2_pg_rel_info, sift_f2_pg_snap_info,
    sift_f2_pg_xid_flags, tbl_extra,
};
use crate::r3_tbl2_ffi::tbl_chain_cache::{sift_rs_col_delta_log, sift_rs_col_delta_log_fits};
use crate::r3_tbl2_ffi::tbl_mvcc::{sift_rs_tbl_f2_delta_visible, sift_rs_tbl_f2_vis_begin};
use crate::r3_tbl2_ffi::{
    INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR, SIFT_PARTENTRY_HAS_COL_DELTA, SNAPSHOT_ANY,
    SNAPSHOT_MVCC,
};

unsafe extern "C" {
    fn sift_part_appends(loc: *const CRelFileLocator, part_id: u32) -> u64;
    fn sift_col_delta_part_map_free(m: *mut c_void);
}

#[inline]
pub(crate) fn cd_rec_is_of_row(h: &CSiftColDeltaEntryHdr, t: &CSiftColDeltaTarget) -> bool {
    h.part_gen == t.part_gen
        && h.granule_id == t.granule_id
        && h.row_ordinal == t.row_ordinal
        && h.tid() == t.tid
}

#[inline]
pub(crate) unsafe fn cd_writers_add(
    w: &mut CSiftColDeltaWriters,
    h: &CSiftColDeltaEntryHdr,
    ops: &CSiftColDeltaOps,
) -> bool {
    let l = CSiftColDeltaLast {
        found: true,
        xid: h.xmin,
        cid: h.cid,
    };
    if unsafe { (ops.is_aborted)(ops.ctx, h.xmin) } {
        return false;
    }
    if !w.newest.found {
        w.newest = l;
    }
    if !ops.ctx.is_null() && unsafe { (ops.visible)(ops.ctx, h.xmin, h.cid) } {
        w.seen = l;
    }
    ops.ctx.is_null() || w.seen.found
}

const SIFT_PAGE_HDR_SIZE: usize = 24;
const SIFT_COL_DELTA_PAGE_ROOM: u32 = 8088;
const SIFT_COL_DELTA_MAX_COLS_PER_REC: usize = 32;
const SIFT_COL_DELTA_MAX_REC_BYTES: usize = 4096;
const SIFT_COL_DELTA_TBL_STAGE_BYTES: u64 = 81920;
const SIFT_PT_COL_DELTA: u16 = 42;
const SIFT_PT_COL_DELTA_DIR: u16 = 47;
const SIFT_CDDIR_CHAIN_MASK: u16 = 1 << 0;
const SIFT_F2_GATE_SCAN_VIEW: c_int = 75;
const SIFT_F2_GATE_CD_FETCH: c_int = 39;
const SIFT_F2_GATE_CD_WRITERS: c_int = 40;
const BUFFER_LOCK_SHARE: c_int = 1;
const SIFT_CD_OK: c_int = 0;

static CD_READS: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_test_f2_cd_reads() -> i64 {
    CD_READS.load(Ordering::Relaxed) as i64
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftColDeltaOps {
    pub ctx: *mut c_void,
    pub visible: unsafe extern "C" fn(*mut c_void, u32, u32) -> bool,
    pub is_current: unsafe extern "C" fn(*mut c_void, u32) -> bool,
    pub in_progress: unsafe extern "C" fn(*mut c_void, u32) -> bool,
    pub is_aborted: unsafe extern "C" fn(*mut c_void, u32) -> bool,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CSiftColDeltaWriters {
    pub newest: CSiftColDeltaLast,
    pub seen: CSiftColDeltaLast,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CSiftColDeltaVerdict {
    pub result: c_int,
    pub xmax: u32,
    pub cmax: u32,
    pub acked: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftColDeltaCol {
    pub attnum: i16,
    pub kind: c_int,
    pub cell: CSiftCell,
    pub key_absent: bool,
    pub group_replace: bool,
}

#[repr(C)]
pub struct CSiftColDeltaPlan {
    pub reason: c_int,
    pub target: CSiftColDeltaTarget,
    pub part_id: u64,
    pub manifest_gen: u64,
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub nchanged: c_int,
    pub summarizing: bool,
    pub flags: u8,
    pub cols: [CSiftColDeltaCol; SIFT_COL_DELTA_MAX_COLS_PER_REC],
}

#[repr(C)]
struct CSiftColDeltaCells {
    kind: c_int,
    i: *mut i64,
    f: *mut f64,
    s: *mut crate::f2_storage::store::types_scan::CSiftStrCell,
    isnull: *mut bool,
    tagp: *mut *mut u8,
    nrows: u32,
    cx: *mut c_void,
}

#[repr(C)]
struct CParViewHolder {
    view: CSiftPlanSnapshot,
    entry: CSiftPartitionEntry,
    tv: CSiftPartTailView,
}

#[repr(C)]
struct CPointTailHolder {
    ver: u64,
    gen_id: u64,
    part_id: u64,
    appends: u64,
    view: CSiftPartTailView,
}

#[repr(C)]
struct CStagePrefix {
    _pad: [u8; 24],
    bytes: u64,
}

#[repr(C)]
struct CTxnStagePrefix {
    _pad0: [u8; 0],
}

/* ---- 1. Point lookup (`cd_point.rs`) ---- */

pub(crate) fn cdp_work_mem_kb() -> usize {
    let mut io = CSiftF2PgIo::default();
    let _ = cd_op(1, &mut io);
    io.u0 as usize
}

pub(crate) unsafe fn cdp_rel_loc(rel: *mut c_void) -> RelFileLocator {
    crate::r3_tbl2_ffi::pg_leaf::rel_locator(rel)
}

pub(crate) fn cdp_note_build_run() {
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 4,
            b: 12,
            ..Default::default()
        },
    );
}
pub(crate) fn cdp_note_matches() {
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 4,
            b: 13,
            ..Default::default()
        },
    );
}
pub(crate) fn cdp_inc_v2_neg() {
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 0,
            ..Default::default()
        },
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cdp_read_data_try(
    rel: *mut c_void,
    pid: u32,
    ver: u64,
    blk: u32,
    depth: u32,
    pg: *mut c_char,
    gen_out: *mut u64,
    prev_out: *mut u32,
    left_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut d = CSiftColDeltaDiskReader {
            rel,
            part_id: pid,
            snap_manifest_ver: ver,
            head_mask: ptr::null_mut(),
        };
        cdi_read_typed_rs(&mut d, SIFT_PT_COL_DELTA, blk, pg, true)?;
        let why = unsafe { sift_col_delta_page_check(pg.cast()) };
        if !why.is_null() {
            let ws = unsafe { core::ffi::CStr::from_ptr(why).to_string_lossy() };
            return Err(cd_corrupt_err(rel, &format!("{ws} (block {blk}).")));
        }
        let h_prev = unsafe { *pg.cast::<u8>().add(SIFT_PAGE_HDR_SIZE + 12).cast::<u32>() };
        let h_cp = unsafe { *pg.cast::<u8>().add(SIFT_PAGE_HDR_SIZE + 18).cast::<u16>() };
        if (depth != 0 && u32::from(h_cp) != depth)
            || ((h_cp == 1) != (h_prev == INVALID_BLOCK_NUMBER))
        {
            return Err(cd_corrupt_err(
                rel,
                &format!("Invalid column delta link at block {blk}."),
            ));
        }
        let mut oio = CSiftF2PgIo {
            a: 13,
            cp0: pg.cast(),
            ..Default::default()
        };
        cd_op(7, &mut oio)?;
        unsafe {
            *gen_out = oio.u0;
            *prev_out = h_prev;
            *left_out = u32::from(h_cp - 1);
        }
        Ok(())
    })
}

unsafe extern "C" fn cdp_vis_try_cb(
    ops_p: *const c_void,
    x: u32,
    cid: u32,
    vis_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ops = unsafe { &*ops_p.cast::<CSiftColDeltaOps>() };
    unsafe {
        crate::r3_tbl2_ffi::pg_leaf::cd_cb_bool_try(
            1,
            ops.visible as *mut c_void,
            ops.ctx,
            ptr::null(),
            x,
            cid,
            vis_out,
            err,
        )
    }
}

unsafe extern "C" fn cdp_collect_try_cb(
    col: *mut crate::r3_f2_fm_ffi::col_delta_overlay::CSiftColDeltaCollector,
    rec: *const u8,
    h: *const sift_f2_manifest::col_delta::SiftColDeltaEntryHdr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { sift_col_delta_collect_record(col, rec, h.cast()) };
        Ok(())
    })
}

pub(crate) unsafe fn cdp_visit_page_try(
    pg: *const c_char,
    rev: bool,
    t: *mut CSiftColDeltaTarget,
    ops: *const c_void,
    col: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut stats = CVisitPageStats::default();
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 4,
            b: 14,
            ..Default::default()
        },
    );
    let st = unsafe {
        sift_rs_cdp_visit_page(
            pg,
            rev,
            t.cast(),
            ops,
            col.cast(),
            cdp_vis_try_cb,
            cdp_collect_try_cb,
            &mut stats,
            err,
        )
    };
    crate::r3_tbl2_ffi::pg_leaf::cd_visit_n(15, u64::from(stats.records));
    crate::r3_tbl2_ffi::pg_leaf::cd_visit_n(16, u64::from(stats.batches_skipped));
    crate::r3_tbl2_ffi::pg_leaf::cd_visit_n(17, u64::from(stats.granule_records));
    st
}

pub(crate) unsafe fn cdp_read_dir_head_try(
    rel: *mut c_void,
    pid: u32,
    ver: u64,
    tv_p: *const c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let tv = unsafe { &*tv_p.cast::<CSiftPartTailView>() };
        let a: CSiftColDeltaAnchor =
            unsafe { core::ptr::read(ptr::from_ref(&tv.col_delta).cast()) };
        if (a.flags & SIFT_CDLA_INDEXED_DIR) == 0 {
            unsafe { *out = a.delta_head_blkno };
        } else if !tv.cd_entries.is_null() {
            unsafe {
                *out = (*tv
                    .cd_entries
                    .cast::<CSiftColDeltaDirEntry>()
                    .add((a.npages - 1) as usize))
                .blkno
            };
        } else {
            let mut disk = CSiftColDeltaDiskReader {
                rel,
                part_id: pid,
                snap_manifest_ver: ver,
                head_mask: ptr::null_mut(),
            };
            let mut pg = [0u8; 8192];
            cdi_read_typed_rs(
                &mut disk,
                SIFT_PT_COL_DELTA_DIR,
                a.delta_head_blkno,
                pg.as_mut_ptr().cast(),
                false,
            )?;
            let (mut lo, mut hi) = (0i32, 0i32);
            let why = unsafe {
                sift_cddir_page_span(
                    pg.as_ptr().cast(),
                    c_int::from(a.npages),
                    true,
                    &mut lo,
                    &mut hi,
                )
            };
            if !why.is_null() {
                let ws = unsafe { core::ffi::CStr::from_ptr(why).to_string_lossy() };
                return Err(cd_corrupt_err(rel, &format!("{ws} (partition {pid}).")));
            }
            let ents = unsafe {
                pg.as_ptr()
                    .add(SIFT_PAGE_HDR_SIZE + 48)
                    .cast::<CSiftColDeltaDirEntry>()
            };
            unsafe { *out = (*ents.add((hi - lo - 1) as usize)).blkno };
        }
        Ok(())
    })
}

pub(crate) unsafe fn cdp_tv_info(tv_p: *const c_void, out: *mut CPointTailView) {
    let tv = unsafe { &*tv_p.cast::<CSiftPartTailView>() };
    unsafe {
        *out = CPointTailView {
            anchor: core::ptr::read(ptr::from_ref(&tv.col_delta).cast()),
            cd_entries: tv.cd_entries.cast(),
            cd_cov: tv.cd_cov.cast(),
            ncd_cov: tv.ncd_cov,
            cd_cov_complete: tv.cd_cov_complete,
        };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cdp_load_dir_entries_try(
    rel: *mut c_void,
    pid: u32,
    ver: u64,
    a: *const CSiftColDeltaAnchor,
    e: *mut *mut CSiftColDeltaDirEntry,
    c: *mut *mut CSiftCdCoverage,
    nc: *mut u32,
    comp: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut d = CSiftColDeltaDiskReader {
            rel,
            part_id: pid,
            snap_manifest_ver: ver,
            head_mask: ptr::null_mut(),
        };
        let r = unsafe { sift_col_delta_disk_reader(&mut d) };
        let (mut db, mut nd) = (ptr::null_mut(), 0i32);
        let why = unsafe { sift_cddir_chain_entries_cov(a, &r, e, c, nc, comp, &mut db, &mut nd) };
        unsafe { sift_f2_cddir_handle_error(rel, a.cast(), pid, ver, db, why) };
        Ok(())
    })
}

/* ---- 2. Scan cache / attach (`cd_scan.rs`) ---- */

fn alloc_zero_holder<T>(cx: *mut c_void) -> Result<*mut T, SiftError> {
    let mut out = ptr::null_mut();
    host_try(|eb| {
        let p = unsafe { sift_host_alloc(cx.cast(), ptr::null_mut(), size_of::<T>(), 8, true, eb) };
        if p.is_null() {
            SiftStatus::ErrOom
        } else {
            out = p.cast();
            SiftStatus::Ok
        }
    })?;
    Ok(out)
}

pub(crate) unsafe fn cds_alloc_holders_try(
    cx: *mut c_void,
    ds: *mut c_void,
    ph: *mut *mut c_void,
    pth: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let p1 = alloc_zero_holder::<CParViewHolder>(cx)?;
        let p2 = alloc_zero_holder::<CPointTailHolder>(cx)?;
        unsafe {
            *ph = p1.cast();
            *pth = p2.cast();
        }
        host_try(|eb| unsafe {
            sift_host_mcxt_register_cb(
                cx.cast::<HostMemCtx>(),
                sift_rs_col_delta_scan_release,
                ds,
                eb,
            )
        })
    })
}

pub(crate) fn cds_gate_scan_view() {
    unsafe { sift_f2_pg_gate(SIFT_F2_GATE_SCAN_VIEW) };
}

pub(crate) unsafe fn cds_set_par_tail(
    h_p: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    ver: u64,
) -> *const c_void {
    let h = unsafe { &mut *h_p.cast::<CParViewHolder>() };
    h.entry = unsafe { *e.cast::<CSiftPartitionEntry>() };
    h.tv = unsafe { *tv.cast::<CSiftPartTailView>() };
    h.view = unsafe { zeroed() };
    h.view.manifest_version = ver;
    h.view.npartitions = 1;
    h.view.partitions = &mut h.entry;
    h.view.tails = ptr::from_mut(&mut h.tv).cast();
    ptr::from_ref(&h.view).cast()
}

pub(crate) unsafe fn cds_vis_info(vis_p: *mut c_void, st: *mut c_int, ser: *mut bool) {
    let v = unsafe { &*vis_p.cast::<CSiftTblVis>() };
    unsafe {
        sift_f2_pg_snap_info(
            v.snap,
            st,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        *ser = v.serializable;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cds_entry_pin_info(
    e_p: *const c_void,
    pin_p: *const c_void,
    tv_p: *const c_void,
    pid: *mut u64,
    ef: *mut u32,
    pg: *mut u64,
    ng: *mut u32,
    thc: *mut bool,
    tcc: *mut bool,
    g: u32,
) {
    let e = unsafe { &*e_p.cast::<CSiftPartitionEntry>() };
    let (pgen, pgrans) = if !pin_p.is_null() {
        let pin = unsafe { &*pin_p.cast::<CSiftF2PartPin>() };
        (
            pin.part_gen,
            if !pin.part.is_null() {
                unsafe { (*pin.part).hdr.ngranules }
            } else {
                0
            },
        )
    } else {
        (0, 0)
    };
    let (has_cd, cov_clean) = if !tv_p.is_null() {
        let tv = unsafe { &*tv_p.cast::<CSiftPartTailView>() };
        (
            tv.has_col_delta,
            tv.cd_cov_complete
                && pgen != 0
                && !unsafe { sift_cddir_cov_granule_dirty(tv.cd_cov.cast(), tv.ncd_cov, pgen, g) },
        )
    } else {
        (false, false)
    };
    unsafe {
        *pid = e.part_id;
        *ef = e.flags;
        *pg = pgen;
        *ng = pgrans;
        *thc = has_cd;
        *tcc = cov_clean;
    }
}
