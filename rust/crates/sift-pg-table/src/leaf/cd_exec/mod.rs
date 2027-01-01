use crate::host::sift_part_appends;
use sift_pg_base::guard::opt_slice;

mod ops;
mod stage;
use crate::cd::api_io::{
    CSiftColDeltaDiskReader, MapcacheGetReq, sift_col_delta_head_mask, sift_col_delta_mapcache_get,
};
use crate::cd::bridge::sift_rs_stage_plan_record_flags;
use crate::cd::compact::{CSiftColDeltaChain, CSiftColDeltaEntryHdr};
use crate::cd::decoded::{self, ChainDir, DecodedPage, PageCopy, PageKey};
use crate::cd::dir_cov::sift_cddir_cov_granule_dirty;
use crate::cd::dir_cov_pg::{CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftColDeltaPrune, sift_cddir_page_span};
use crate::cd::dir_io::sift_rs_cddir_read_dir_chain;
use crate::cd::epq::CSiftColDeltaLast;
use crate::cd::exec::{
    CdiAdmitPlanInput, page_point_recs, sift_rs_cdi_admit_plan, sift_rs_cdp_visit_page, sift_rs_decode_head_mask_page,
    sift_rs_decode_head_page_stamp, sift_rs_point_tail_cache_hit, sift_rs_time_col_flags_for_att,
};
use crate::cd::io::CHeadMaskInfo;
use crate::cd::point::{CPointTailView, CSiftColDeltaTarget};
use crate::cd::scan::CScanMapKey;
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::sift_col_delta_part_map_free;
use crate::common::{
    INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR, SIFT_PARTENTRY_HAS_COL_DELTA, SNAPSHOT_ANY, SNAPSHOT_MVCC,
};
use crate::f2::chain_cache::{col_delta_log_fits, with_delta_log};
use crate::host::{
    part_tail_read_captured_inner, part_tail_read_inner, partentry_disk_tail_blk, sift_col_delta_apply_cells,
    sift_col_delta_build_part_map, sift_col_delta_encode, sift_col_delta_judge, sift_col_delta_page_check,
    sift_col_delta_part_map_context, sift_col_delta_part_map_hold_in, sift_col_delta_part_map_share,
    sift_f2_cddir_handle_error, sift_f2_pg_blk_read_try, sift_f2_pg_buf_unlock_release, sift_f2_pg_col_meta_read_try,
    sift_manifest_read_col_delta, sift_part_tail_read_chain_at, sift_r3_del_manifest_find_entry_try, sift_r3_stage_get,
    sift_standby_recycled, store_open_impl,
};
use crate::leaf::cache::visit_col_delta;
use crate::leaf::cd_disk::{
    cd_anchor_has_chain, cd_anchor_stamp, cd_chain_mask, cd_corrupt_err, sift_col_delta_view_tail,
};
pub use crate::leaf::cd_exec::ops::*;
pub use crate::leaf::cd_exec::stage::*;
use crate::leaf::cd_fold::sift_col_delta_foreign_writers;
use crate::leaf::cd_maint::{cdf_flush_rs, cdf_stage_rs};
use crate::leaf::mvcc::delta_visible;
use crate::leaf::{att_datum_equal, sift_f2_pg_gate, sift_f2_pg_xid_flags, slot_get_all_attrs, tbl_extra};
use crate::types::{
    CSiftF2GranuleBuf, CSiftF2Loc, CSiftF2PartPin, CSiftPartTailView, CSiftPartitionEntry, CSiftPlanSnapshot,
    CSiftTblVis, SIFT_PARTENTRY_TAIL_BACKED, StructReadGuard,
};
use core::ffi::{c_char, c_int, c_void};

use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::HostRel;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::{CSiftCell, CSiftPartDesc};

use sift_pg_base::zero::FromZeros;

use sift_table_f2::col_delta::page::{CdPageLink, decode_cd_page_link};
use std::rc::Rc;
#[inline]
pub fn cd_rec_is_of_row(h: &CSiftColDeltaEntryHdr, t: &CSiftColDeltaTarget) -> bool {
    h.part_gen == t.part_gen && h.granule_id == t.granule_id && h.row_ordinal == t.row_ordinal && h.tid() == t.tid
}
#[inline]
pub unsafe fn cd_writers_add(w: &mut CSiftColDeltaWriters, h: &CSiftColDeltaEntryHdr, ops: &CSiftColDeltaOps) -> bool {
    unsafe {
        let l = CSiftColDeltaLast { found: true, xid: h.xmin, cid: h.cid };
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
sift_pg_base::from_zeros!(CSiftColDeltaPlan);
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
#[derive(Debug)]
pub struct CParViewHolder {
    view: CSiftPlanSnapshot,
    entry: CSiftPartitionEntry,
    tv: CSiftPartTailView,
}
#[derive(Debug)]
pub struct CPointTailHolder {
    ver: u64,
    gen_id: u64,
    part_id: u64,
    appends: u64,
    view: CSiftPartTailView,
}
/* ---- 1. Point lookup (`cd_point.rs`) ---- */
pub fn cdp_work_mem_kb() -> usize {
    crate::leaf::cd_env_io().map_or(0, |io| io.u0 as usize)
}
pub use crate::leaf::rel_locator as cdp_rel_loc;
pub fn cdp_note_build_run() {
    crate::leaf::cd_visit_id(12);
}
pub fn cdp_note_matches() {
    crate::leaf::cd_visit_id(13);
}
pub fn cdp_inc_v2_neg() {
    crate::leaf::cd_test_cddir_v2_neg_hit();
}
pub fn cdp_read_page_try(rel: &HostRel, pid: u32, ver: u64, blk: u32, page: &mut PageCopy) -> Result<(), SiftError> {
    let mut d =
        CSiftColDeltaDiskReader { rel: rel.as_ptr(), part_id: pid, snap_manifest_ver: ver, head_mask: ptr::null_mut() };
    cdi_read_typed_rs(&mut d, SIFT_PT_COL_DELTA, blk, &mut page.0, true)
}
pub fn cdp_check_page_try(rel: &HostRel, blk: u32, page: &PageCopy) -> Result<(), SiftError> {
    // SAFETY: the check reads one page, and answers with a constant text or null.
    let why = unsafe { sift_col_delta_page_check(page.0.as_ptr().cast()).cast::<c_char>().as_ref() };
    match why {
        None => Ok(()),
        // SAFETY: as above.
        Some(why) => {
            let why = unsafe { core::ffi::CStr::from_ptr(why) }.to_string_lossy();
            Err(cd_corrupt_err(rel, &format!("{why} (block {blk}).")))
        }
    }
}
pub fn cdp_decode_page_try(rel: &HostRel, blk: u32, page: &PageCopy) -> Result<DecodedPage, SiftError> {
    cdp_check_page_try(rel, blk, page)?;
    // SAFETY: the page passed its check.
    let recs = unsafe { page_point_recs(&page.0) };
    crate::leaf::cd_visit_id(14);
    crate::leaf::cd_visit_n(15, recs.len() as u64);
    Ok(DecodedPage::new(recs))
}
/// Where the page at `depth` of its chain stands. A depth of 0 is not known.
pub fn cdp_page_link_try(rel: &HostRel, blk: u32, depth: u32, page: &PageCopy) -> Result<CdPageLink, SiftError> {
    let link = decode_cd_page_link(&page.0);
    let first = link.prev_blk == INVALID_BLOCK_NUMBER;
    if (depth != 0 && u32::from(link.chain_pages) != depth) || (link.chain_pages == 1) != first {
        return Err(cd_corrupt_err(rel, &format!("Invalid column delta link at block {blk}.")));
    }
    Ok(link)
}
pub(crate) unsafe fn cdp_visible_try(ops: &CSiftColDeltaOps, xmin: u32, cid: u32) -> Result<bool, SiftError> {
    let p1 = ops.visible as *mut c_void;
    let mut io = crate::leaf::CSiftF2PgIo { a: 1, p1, p2: ops.ctx, b: xmin, c: cid, ..Default::default() };
    crate::leaf::cd_callback_op(&mut io)?;
    Ok(io.b0)
}
pub(crate) unsafe fn cdp_visit_page_try(
    page: &PageCopy,
    rev: bool,
    target: &mut CSiftColDeltaTarget,
    ops: &CSiftColDeltaOps,
    collector: &mut crate::types::CSiftColDeltaCollector,
) -> Result<(), SiftError> {
    crate::leaf::cd_visit_id(14);
    let res = unsafe { sift_rs_cdp_visit_page(page, rev, target, collector, |x, cid| cdp_visible_try(ops, x, cid)) };
    if let Ok(stats) = &res {
        crate::leaf::cd_visit_n(15, u64::from(stats.records));
        crate::leaf::cd_visit_n(16, u64::from(stats.batches_skipped));
        crate::leaf::cd_visit_n(17, u64::from(stats.granule_records));
    }
    res.map(|_| ())
}
pub unsafe fn cdp_read_dir_head_try(
    rel: &HostRel,
    pid: u32,
    ver: u64,
    tv: &CPointTailView<'_>,
) -> Result<u32, SiftError> {
    unsafe {
        let a = tv.anchor;
        if (a.flags & SIFT_CDLA_INDEXED_DIR) == 0 {
            Ok(a.delta_head_blkno)
        } else if let Some(entries) = tv.cd_entries {
            entries
                .last()
                .map(|e| e.blkno)
                .ok_or_else(|| cd_corrupt_err(rel, &format!("Incomplete column delta directory (partition {pid}).")))
        } else {
            let mut disk = CSiftColDeltaDiskReader {
                rel: rel.as_ptr(),
                part_id: pid,
                snap_manifest_ver: ver,
                head_mask: ptr::null_mut(),
            };
            let mut pg = PageCopy::ZERO;
            cdi_read_typed_rs(&mut disk, SIFT_PT_COL_DELTA_DIR, a.delta_head_blkno, &mut pg.0, false)?;
            let (mut lo, mut hi) = (0i32, 0i32);
            let why = sift_cddir_page_span(pg.0.as_ptr().cast(), c_int::from(a.npages), true, &mut lo, &mut hi);
            if !why.is_null() {
                let ws = core::ffi::CStr::from_ptr(why).to_string_lossy();
                return Err(cd_corrupt_err(rel, &format!("{ws} (partition {pid}).")));
            }
            use sift_table_f2::col_delta::dir_cov::{DIR_ENTRY_SIZE, DIR_HDR_SIZE, PAGE_DATA_OFF};
            let offset = PAGE_DATA_OFF + DIR_HDR_SIZE + (hi - lo - 1) as usize * DIR_ENTRY_SIZE;
            Ok(sift_table_f2::col_delta::disk::DirEntryItem::decode_le(&pg.0[offset..offset + DIR_ENTRY_SIZE]).blkno)
        }
    }
}
pub unsafe fn cdp_tv_info<'a>(
    rel: &HostRel,
    pid: u32,
    tv: &'a CSiftPartTailView,
) -> Result<CPointTailView<'a>, SiftError> {
    let anchor: CSiftColDeltaAnchor = unsafe { ptr::read(ptr::from_ref(&tv.col_delta).cast()) };
    let cd_entries = if tv.cd_entries.is_null() {
        None
    } else {
        if tv.ncd_entries < i32::from(anchor.npages) {
            return Err(cd_corrupt_err(rel, &format!("Incomplete column delta directory (partition {pid}).")));
        }
        let entries: *const CSiftColDeltaDirEntry = tv.cd_entries.cast();
        Some(unsafe { opt_slice(entries, usize::from(anchor.npages)) })
    };
    Ok(CPointTailView { anchor, cd_entries })
}
/// The directory of the chain at `a`, decoded again only after its newest page changed.
pub unsafe fn cdp_chain_dir_try(
    rel: &HostRel,
    pid: u32,
    ver: u64,
    a: &CSiftColDeltaAnchor,
) -> Result<Rc<ChainDir>, SiftError> {
    let mut disk =
        CSiftColDeltaDiskReader { rel: rel.as_ptr(), part_id: pid, snap_manifest_ver: ver, head_mask: ptr::null_mut() };
    let mut head = PageCopy::ZERO;
    cdi_read_typed_rs(&mut disk, SIFT_PT_COL_DELTA_DIR, a.delta_head_blkno, &mut head.0, false)?;
    let key = PageKey::new(cdp_rel_loc(rel), a.delta_head_blkno, &head);
    if let Some(dir) = decoded::cached::<ChainDir>(&key).filter(|dir| dir.entries.len() == usize::from(a.npages)) {
        return Ok(dir);
    }
    unsafe {
        let reader = sift_col_delta_disk_reader(&mut disk);
        let read = sift_rs_cddir_read_dir_chain(a, &reader, true)?;
        sift_f2_cddir_handle_error(rel, ptr::from_ref(a).cast(), pid, ver, read.dir_blks, read.why);
        let dir = Rc::new(ChainDir {
            entries: opt_slice(read.entries, usize::from(a.npages)).to_vec(),
            cov: opt_slice(read.cov, read.ncov as usize).to_vec(),
            cov_complete: read.cov_complete,
        });
        crate::c::sift_host_free(read.entries);
        crate::c::sift_host_free(read.cov);
        decoded::keep(key, &dir);
        Ok(dir)
    }
}
/* ---- 2. Scan cache / attach (`cd_scan.rs`) ---- */
pub fn cds_gate_scan_view() {
    unsafe { sift_f2_pg_gate(SIFT_F2_GATE_SCAN_VIEW) };
}
impl CParViewHolder {
    pub fn set(
        holder: &mut Option<Box<Self>>,
        entry: CSiftPartitionEntry,
        tv: CSiftPartTailView,
        ver: u64,
    ) -> &CSiftPlanSnapshot {
        let h = holder.get_or_insert_with(|| Box::new(Self { view: FromZeros::new_zeroed(), entry, tv }));
        h.entry = entry;
        h.tv = tv;
        h.view = FromZeros::new_zeroed();
        h.view.manifest_version = ver;
        unsafe {
            h.view.set_partitions(core::slice::from_ref(&h.entry));
            h.view.set_tails(Some(core::slice::from_ref(&h.tv)));
        }
        &h.view
    }
}
pub unsafe fn cds_vis_info(v: &CSiftTblVis) -> (c_int, bool) {
    (unsafe { crate::leaf::snap_type_of(&*v.snap) }, v.serializable)
}
#[derive(Copy, Clone, Debug)]
pub struct CdsEntryPinInfo {
    pub part_id: u64,
    pub entry_flags: u32,
    pub part_gen: u64,
    pub ngranules: u32,
    pub tv_has_cd: bool,
    pub tv_cov_clean: bool,
}
pub unsafe fn cds_entry_pin_info(
    e: &CSiftPartitionEntry,
    pin_p: Option<&CSiftF2PartPin>,
    tv_p: Option<&CSiftPartTailView>,
    g: u32,
) -> CdsEntryPinInfo {
    let (pgen, pgrans) = if let Some(pin) = pin_p {
        (pin.part_gen, unsafe { pin.part.as_ref() }.map_or(0, |part| part.hdr().ngranules))
    } else {
        (0, 0)
    };
    let (has_cd, cov_clean) = if let Some(tv) = tv_p {
        (
            tv.has_col_delta,
            tv.cd_cov_complete
                && pgen != 0
                && !sift_cddir_cov_granule_dirty(unsafe { opt_slice(tv.cd_cov.cast(), tv.ncd_cov as usize) }, pgen, g),
        )
    } else {
        (false, false)
    };
    CdsEntryPinInfo {
        part_id: e.part_id,
        entry_flags: e.flags,
        part_gen: pgen,
        ngranules: pgrans,
        tv_has_cd: has_cd,
        tv_cov_clean: cov_clean,
    }
}
