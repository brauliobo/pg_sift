use crate::host::sift_part_appends;
use sift_pg_base::guard::opt_slice;
mod ops;
mod stage;
use crate::cd::api::sift_cddir_chain_entries_cov;
use crate::cd::api_io::{
    CSiftColDeltaDiskReader, SiftColDeltaMapcacheGetArgs, sift_col_delta_head_mask,
    sift_col_delta_load_map_pruned, sift_col_delta_mapcache_get,
};
use crate::cd::bridge::sift_rs_stage_plan_record_flags;
use crate::cd::compact::{CSiftColDeltaBatch, CSiftColDeltaChain, CSiftColDeltaEntryHdr};
use crate::cd::dir_cov::sift_cddir_cov_granule_dirty;
use crate::cd::dir_cov_pg::{
    CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftColDeltaPrune,
    sift_cddir_page_span,
};
use crate::cd::epq::CSiftColDeltaLast;
use crate::cd::exec::{
    SiftRsCdiAdmitPlanArgs, SiftRsCdpVisitPageArgs, SiftRsDecodeHeadMaskPageArgs,
    sift_rs_cdi_admit_plan, sift_rs_cdp_visit_page, sift_rs_decode_head_mask_page,
    sift_rs_decode_head_page_stamp, sift_rs_point_tail_cache_hit, sift_rs_time_col_flags_for_att,
};
use crate::cd::io::CHeadMaskInfo;
use crate::cd::point::{CPointTailView, CSiftColDeltaTarget};
use crate::cd::scan::{
    CScanMapKey, SiftColDeltaScanRs, sift_rs_col_delta_scan_granule_tv,
    sift_rs_col_delta_scan_release,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::{
    INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR, SIFT_PARTENTRY_HAS_COL_DELTA, SNAPSHOT_ANY,
    SNAPSHOT_MVCC,
};
use crate::f2::chain_cache::{sift_rs_col_delta_log, sift_rs_col_delta_log_fits};
use crate::f2::mvcc::{sift_rs_tbl_f2_delta_visible, sift_rs_tbl_f2_vis_begin};
use crate::host::{
    part_tail_read_captured_inner, part_tail_read_inner, partentry_disk_tail_blk,
    sift_col_delta_apply_cells, sift_col_delta_build_part_map, sift_col_delta_chain_append,
    sift_col_delta_collect_record, sift_col_delta_encode, sift_col_delta_judge,
    sift_col_delta_page_check, sift_col_delta_part_map_context, sift_col_delta_part_map_hold_in,
    sift_col_delta_part_map_share, sift_f2_cddir_handle_error, sift_f2_pg_blk_read_try,
    sift_f2_pg_buf_unlock_release, sift_f2_pg_col_meta_read_try, sift_manifest_read_col_delta,
    sift_part_tail_read_chain_at, sift_r3_del_manifest_find_entry_try, sift_r3_mcxt_switch,
    sift_r3_stage_get, sift_standby_recycled, store_open_impl,
};
use crate::leaf::CSiftF2PgIo;
use crate::leaf::cache::{
    sift_col_delta_log_hdr, sift_col_delta_log_newest, sift_col_delta_log_prev,
};
use crate::leaf::cd_disk::{
    CSiftColDeltaWriter, DiskChainRs, cd_anchor_has_chain, cd_anchor_none, cd_anchor_stamp,
    cd_chain_mask, cd_corrupt_err, sift_col_delta_disk_writer, sift_col_delta_load_chain_view,
    sift_col_delta_view_tail,
};
pub use crate::leaf::cd_exec::ops::*;
pub use crate::leaf::cd_exec::stage::*;
use crate::leaf::cd_fold::sift_col_delta_foreign_writers;
use crate::leaf::cd_maint::{cdf_flush_rs, cdf_stage_rs};
use crate::leaf::{
    cd_op, d_op, sift_f2_pg_gate, sift_f2_pg_rel_info, sift_f2_pg_snap_info, sift_f2_pg_xid_flags,
    tbl_extra,
};
use crate::types::{
    CSiftF2GranuleBuf, CSiftF2Loc, CSiftF2PartPin, CSiftF2Store, CSiftPartTailView,
    CSiftPartitionEntry, CSiftPlanSnapshot, CSiftTblVis, SIFT_PARTENTRY_TAIL_BACKED,
    StructReadGuard, sift_host_mcxt_register_cb,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::{CSiftCell, CSiftPartDesc};
use sift_pg_base::c::sift_host_alloc;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::externs::sift_col_delta_part_map_free;
use sift_pg_base::pg::externs::sift_manifest_new_gen;
use sift_pg_core::sys::common::CFullTransactionId;
#[inline]
pub fn cd_rec_is_of_row(h: &CSiftColDeltaEntryHdr, t: &CSiftColDeltaTarget) -> bool {
    h.part_gen == t.part_gen
        && h.granule_id == t.granule_id
        && h.row_ordinal == t.row_ordinal
        && h.tid() == t.tid
}
#[inline]
pub unsafe fn cd_writers_add(
    w: &mut CSiftColDeltaWriters,
    h: &CSiftColDeltaEntryHdr,
    ops: &CSiftColDeltaOps,
) -> bool {
    unsafe {
        let l = CSiftColDeltaLast {
            found: true,
            xid: h.xmin,
            cid: h.cid,
        };
        if (ops.is_aborted)(ops.ctx, h.xmin) {
            return false;
        }
        if !w.newest.found {
            w.newest = l;
        }
        if !ops.ctx.is_null() && (ops.visible)(ops.ctx, h.xmin, h.cid) {
            w.seen = l;
        }
        ops.ctx.is_null() || w.seen.found
    }
}
use crate::common::{SIFT_COL_DELTA_MAX_REC_BYTES, SIFT_COL_DELTA_PAGE_ROOM, SIFT_PAGE_HDR_SIZE};
use sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_COLS_PER_REC;
const SIFT_COL_DELTA_TBL_STAGE_BYTES: u64 = 81920;
use crate::common::{SIFT_CDDIR_CHAIN_MASK, SIFT_PT_COL_DELTA, SIFT_PT_COL_DELTA_DIR};
use sift_pg_base::abi::consts_shared::SIFT_F2_GATE_SCAN_VIEW;
const SIFT_F2_GATE_CD_FETCH: c_int = 31;
const SIFT_F2_GATE_CD_WRITERS: c_int = 36;
use crate::common::SIFT_CD_OK;
use sift_pg_base::abi::consts::BUFFER_LOCK_SHARE;
static CD_READS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
pub extern "C" fn sift_rs_test_f2_cd_reads() -> i64 {
    CD_READS.load(Ordering::Relaxed) as i64
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaOps {
    pub ctx: *mut c_void,
    pub visible: unsafe extern "C" fn(*mut c_void, u32, u32) -> bool,
    pub is_current: unsafe extern "C" fn(*mut c_void, u32) -> bool,
    pub in_progress: unsafe extern "C" fn(*mut c_void, u32) -> bool,
    pub is_aborted: unsafe extern "C" fn(*mut c_void, u32) -> bool,
}
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftColDeltaWriters {
    pub newest: CSiftColDeltaLast,
    pub seen: CSiftColDeltaLast,
}
pub use crate::types::CSiftColDeltaCol;
pub use crate::types::CSiftColDeltaVerdict;
#[repr(C)]
#[derive(Debug)]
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
    s: *mut sift_pg_base::abi::sift_types::CSiftStrCell,
    isnull: *mut bool,
    tagp: *mut *mut u8,
    nrows: u32,
    cx: *mut sift_abi::HostMemCtx,
}
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct CParViewHolder {
    view: CSiftPlanSnapshot,
    entry: CSiftPartitionEntry,
    tv: CSiftPartTailView,
}
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct CPointTailHolder {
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
/* ---- 1. Point lookup (`cd_point.rs`) ---- */
pub fn cdp_work_mem_kb() -> usize {
    let mut io = crate::leaf::CSiftF2PgIo::default();
    let _ = cd_op(1, &mut io);
    io.u0 as usize
}
pub use crate::leaf::rel_locator as cdp_rel_loc;
pub fn cdp_note_build_run() {
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 4,
            b: 12,
            ..Default::default()
        },
    );
}
pub fn cdp_note_matches() {
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 4,
            b: 13,
            ..Default::default()
        },
    );
}
pub fn cdp_inc_v2_neg() {
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 0,
            ..Default::default()
        },
    );
}
#[derive(Debug)]
pub struct CdpReadDataTryArgs<'a0, 'a1, 'a2> {
    pub rel: *mut HostRel,
    pub pid: u32,
    pub ver: u64,
    pub blk: u32,
    pub depth: u32,
    pub pg: *mut c_char,
    pub gen_out: &'a0 mut u64,
    pub prev_out: &'a1 mut u32,
    pub left_out: &'a2 mut u32,
}
pub unsafe fn cdp_read_data_try(
    CdpReadDataTryArgs {
        rel,
        pid,
        ver,
        blk,
        depth,
        pg,
        gen_out,
        prev_out,
        left_out,
    }: CdpReadDataTryArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut d = CSiftColDeltaDiskReader {
            rel,
            part_id: pid,
            snap_manifest_ver: ver,
            head_mask: ptr::null_mut(),
        };
        cdi_read_typed_rs(&mut d, SIFT_PT_COL_DELTA, blk, pg, true)?;
        let why = sift_col_delta_page_check(pg.cast());
        if !why.is_null() {
            let ws = core::ffi::CStr::from_ptr(why).to_string_lossy();
            return Err(cd_corrupt_err(rel, &format!("{ws} (block {blk}).")));
        }
        let h_prev = *pg.byte_add(SIFT_PAGE_HDR_SIZE + 12).cast::<u32>();
        let h_cp = *pg.byte_add(SIFT_PAGE_HDR_SIZE + 18).cast::<u16>();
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
        *gen_out = oio.u0;
        *prev_out = h_prev;
        *left_out = u32::from(h_cp - 1);
        Ok(())
    }
}
unsafe fn cdp_vis_try_cb(
    ops_p: *const c_void,
    x: u32,
    cid: u32,
    vis_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ops = unsafe { &*ops_p.cast::<CSiftColDeltaOps>() };
    unsafe {
        crate::leaf::cd_cb_bool_try(crate::leaf::CdCbBoolTryArgs {
            a: 1,
            fn_ptr: (ops.visible as *mut u8).cast(),
            ctx: ops.ctx,
            cp0: ptr::null(),
            b: x,
            c: cid,
            out: vis_out,
            err: &mut *err,
        })
    }
}
unsafe fn cdp_collect_try_cb(
    col: *mut crate::types::CSiftColDeltaCollector,
    rec: *const u8,
    h: *const sift_f2_manifest::col_delta::SiftColDeltaEntryHdr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            sift_col_delta_collect_record(col, rec, h);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn cdp_visit_page_try(
    pg: *const c_char,
    rev: bool,
    t: *mut CSiftColDeltaTarget,
    ops: *const c_void,
    col: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut stats = crate::cd::exec::CVisitPageStats::default();
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 4,
            b: 14,
            ..Default::default()
        },
    );
    let st = unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_cdp_visit_page(SiftRsCdpVisitPageArgs {
                pg,
                rev,
                t,
                ops,
                col: col.cast(),
                vis_try: cdp_vis_try_cb,
                collect_try: cdp_collect_try_cb,
                stats_out: &mut stats,
            })
        })
    };
    crate::leaf::cd_visit_n(15, u64::from(stats.records));
    crate::leaf::cd_visit_n(16, u64::from(stats.batches_skipped));
    crate::leaf::cd_visit_n(17, u64::from(stats.granule_records));
    st
}
pub unsafe fn cdp_read_dir_head_try(
    rel: *mut HostRel,
    pid: u32,
    ver: u64,
    tv_p: *const CSiftPartTailView,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let tv = &*tv_p.cast::<CSiftPartTailView>();
        let a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&tv.col_delta).cast());
        if (a.flags & SIFT_CDLA_INDEXED_DIR) == 0 {
            *out = a.delta_head_blkno;
        } else if !tv.cd_entries.is_null() {
            *out = (*tv
                .cd_entries
                .cast::<CSiftColDeltaDirEntry>()
                .add((a.npages - 1) as usize))
            .blkno;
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
            let why = sift_cddir_page_span(
                pg.as_ptr().cast(),
                c_int::from(a.npages),
                true,
                &mut lo,
                &mut hi,
            );
            if !why.is_null() {
                let ws = core::ffi::CStr::from_ptr(why).to_string_lossy();
                return Err(cd_corrupt_err(rel, &format!("{ws} (partition {pid}).")));
            }
            let ents = pg
                .as_ptr()
                .add(SIFT_PAGE_HDR_SIZE + 48)
                .cast::<CSiftColDeltaDirEntry>();
            *out = (*ents.add((hi - lo - 1) as usize)).blkno;
        }
        Ok(())
    }
}
pub unsafe fn cdp_tv_info(tv_p: *const CSiftPartTailView, out: &mut CPointTailView) {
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
#[derive(Debug)]
pub struct CdpLoadDirEntriesTryArgs<'a0, 'a1, 'a2, 'a3> {
    pub rel: *mut HostRel,
    pub pid: u32,
    pub ver: u64,
    pub a: *const CSiftColDeltaAnchor,
    pub e: &'a0 mut *mut CSiftColDeltaDirEntry,
    pub c: &'a1 mut *mut CSiftCdCoverage,
    pub nc: &'a2 mut u32,
    pub comp: &'a3 mut bool,
}
pub unsafe fn cdp_load_dir_entries_try(
    CdpLoadDirEntriesTryArgs {
        rel,
        pid,
        ver,
        a,
        e,
        c,
        nc,
        comp,
    }: CdpLoadDirEntriesTryArgs<'_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut d = CSiftColDeltaDiskReader {
            rel,
            part_id: pid,
            snap_manifest_ver: ver,
            head_mask: ptr::null_mut(),
        };
        let r = sift_col_delta_disk_reader(&mut d);
        let (mut db, mut nd) = (ptr::null_mut(), 0i32);
        let why = sift_cddir_chain_entries_cov(a, &r, e, c, nc, comp, &mut db, &mut nd);
        sift_f2_cddir_handle_error(rel, a.cast(), pid, ver, db, why);
        Ok(())
    }
}
/* ---- 2. Scan cache / attach (`cd_scan.rs`) ---- */
fn alloc_zero_holder<T>(cx: *mut HostMemCtx) -> Result<*mut T, SiftError> {
    let mut out = ptr::null_mut();
    call_host(|eb| {
        let p = unsafe { sift_host_alloc(cx, ptr::null_mut(), size_of::<T>(), 8, true, eb) };
        if p.is_null() {
            SiftStatus::ErrOom
        } else {
            out = p.cast();
            SiftStatus::Ok
        }
    })?;
    Ok(out)
}
pub unsafe fn cds_alloc_holders_try(
    cx: *mut HostMemCtx,
    ds: *mut c_void,
    ph: &mut *mut c_void,
    pth: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let p1 = alloc_zero_holder::<CParViewHolder>(cx)?;
            let p2 = alloc_zero_holder::<CPointTailHolder>(cx)?;
            *ph = p1.cast();
            *pth = p2.cast();
            sift_pg_base::host_result!(sift_host_mcxt_register_cb(
                cx,
                sift_rs_col_delta_scan_release,
                ds
            ))
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub fn cds_gate_scan_view() {
    unsafe { sift_f2_pg_gate(SIFT_F2_GATE_SCAN_VIEW) };
}
pub unsafe fn cds_set_par_tail(
    h_p: *mut CParViewHolder,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
) -> *const c_void {
    let h = unsafe { &mut *h_p.cast::<CParViewHolder>() };
    h.entry = unsafe { *e.cast::<CSiftPartitionEntry>() };
    h.tv = unsafe { *tv.cast::<CSiftPartTailView>() };
    h.view = unsafe { zeroed() };
    h.view.manifest_version = ver;
    h.view.npartitions = 1;
    h.view.partitions = &mut h.entry;
    h.view.tails = ptr::from_mut(&mut h.tv);
    ptr::from_ref(&h.view).cast()
}
pub unsafe fn cds_vis_info(vis_p: *mut CSiftTblVis, st: &mut c_int, ser: &mut bool) {
    let v = unsafe { &*vis_p.cast::<CSiftTblVis>() };
    unsafe {
        sift_f2_pg_snap_info(
            v.snap.cast(),
            st,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        *ser = v.serializable;
    }
}
#[derive(Debug)]
pub struct CdsEntryPinInfoArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub e_p: *const CSiftPartitionEntry,
    pub pin_p: *const CSiftF2PartPin,
    pub tv_p: *const CSiftPartTailView,
    pub pid: &'a0 mut u64,
    pub ef: &'a1 mut u32,
    pub pg: &'a2 mut u64,
    pub ng: &'a3 mut u32,
    pub thc: &'a4 mut bool,
    pub tcc: &'a5 mut bool,
    pub g: u32,
}
pub unsafe fn cds_entry_pin_info(
    CdsEntryPinInfoArgs {
        e_p,
        pin_p,
        tv_p,
        pid,
        ef,
        pg,
        ng,
        thc,
        tcc,
        g,
    }: CdsEntryPinInfoArgs<'_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        let e = &*e_p.cast::<CSiftPartitionEntry>();
        let (pgen, pgrans) = if !pin_p.is_null() {
            let pin = &*pin_p.cast::<CSiftF2PartPin>();
            (
                pin.part_gen,
                if !pin.part.is_null() {
                    (*pin.part).hdr.ngranules
                } else {
                    0
                },
            )
        } else {
            (0, 0)
        };
        let (has_cd, cov_clean) = if !tv_p.is_null() {
            let tv = &*tv_p.cast::<CSiftPartTailView>();
            (
                tv.has_col_delta,
                tv.cd_cov_complete
                    && pgen != 0
                    && !sift_cddir_cov_granule_dirty(
                        opt_slice(tv.cd_cov.cast(), tv.ncd_cov as usize),
                        pgen,
                        g,
                    ),
            )
        } else {
            (false, false)
        };
        *pid = e.part_id;
        *ef = e.flags;
        *pg = pgen;
        *ng = pgrans;
        *thc = has_cd;
        *tcc = cov_clean;
    }
}
