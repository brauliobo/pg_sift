use crate::cd::dir_io::{DirChainRead, sift_rs_cddir_read_dir_chain};
pub use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
use sift_pg_base::pg::{LockMode, PartLock};
mod cb;
mod writer;
use crate::cd::api::{
    sift_cddir_cov_page_append, sift_cddir_cov_page_init, sift_cddir_xlog_append, sift_col_delta_xlog_append,
};
use crate::cd::api_io::{CSiftColDeltaDiskReader, sift_col_delta_load_chain};
use crate::cd::bridge::{sift_rs_cd_page_append_room, sift_rs_disk_new_page_data_alloc};
use crate::cd::compact::{CSiftColDeltaBatch, CSiftColDeltaChain, CSiftColDeltaEntryHdr, CSiftColDeltaPageSource};
pub(crate) use writer::DiskDirCtx;
pub(crate) use writer::set_dir_prefix;

use crate::cd::dir_cov::sift_rs_cddir_cov_can_widen_last;
use crate::cd::dir_cov_pg::{
    CSiftCdCoverage, CSiftColDeltaDirEntry, sift_cddir_cov_extract_page, sift_cddir_page_append_batch,
    sift_cddir_page_check, sift_cddir_page_init,
};
use crate::cd::disk::{
    CSiftXlCddirAppend, CSiftXlCddirNewHdr, DiskDirAddReq, sift_rs_cddir_promote_fits_v2, sift_rs_disk_dir_add,
};
use crate::cd::exec::sift_rs_cdc_page_recs_extract;

use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::{
    INVALID_BLOCK_NUMBER, SIFT_CDDIR_CHAIN_MASK, SIFT_CDLA_INDEXED_DIR, SIFT_CDPG_CHAIN_MASK, SIFT_COL_DELTA_PAGE_ROOM,
    SIFT_PAGE_HDR_SIZE, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PT_COL_DELTA, SIFT_PT_COL_DELTA_DIR,
};
use crate::host::{
    part_tail_read_inner, partentry_disk_tail_blk, sift_col_delta_batch_add, sift_col_delta_batch_free,
    sift_col_delta_batch_split, sift_col_delta_chain_free, sift_col_delta_decode_move, sift_col_delta_page_append,
    sift_col_delta_page_init, sift_col_delta_run_feed, sift_col_delta_run_init, sift_f2_pg_blk_read_try,
    sift_f2_pg_buf_unlock_release, sift_f2_pg_page_expect_try, sift_f2d_read_next_fxid, sift_fsm_alloc,
    sift_fsm_alloc_meta_page, sift_fsm_meta_has_spare, sift_fsm_note_orphans, sift_fsm_release_quiet,
    sift_manifest_read_col_delta, sift_mem_budget_bytes, sift_part_tail_commit_heads, sift_part_tail_page_check,
    sift_part_tail_read_current, sift_xid_horizon_status,
};
use crate::leaf::CSiftF2PgIo;
pub use crate::leaf::cd_disk::cb::*;
pub use crate::leaf::cd_disk::writer::*;
use crate::leaf::cd_exec::sift_col_delta_disk_reader;
use crate::leaf::sift_f2_pg_rel_info;
use crate::rows::FoldRows;
use crate::types::{
    CSiftColDeltaMove, CSiftColDeltaRun, CSiftPartTailView, CSiftPartitionEntry, CSiftPlanSnapshot, CXidHorizonCache,
    SIFT_PARTENTRY_TAIL_BACKED,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_abi::ffi::{CRelFileLocator, CSiftExtent};
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_l0::rows::{Cell, Kind, Value};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, MAX_ALLOC_SIZE, SIFT_BUDGET_MAINT_MEM, SIFT_CDCOL_IS_NULL,
};
use sift_pg_base::abi::consts_shared::SIFT_CDCOL_HAS_TAG;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::externs::{sift_manifest_new_gen, sift_pg_raise_status};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::common::CFullTransactionId;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaWriter {
    pub ctx: *mut c_void,
    pub append_head: unsafe extern "C" fn(*mut c_void, u32, u32, *mut CSiftColDeltaBatch, CFullTransactionId) -> bool,
    pub dir_data_head: unsafe extern "C" fn(*mut c_void, u32) -> u32,
    pub dir_promote: unsafe extern "C" fn(*mut c_void, u32, c_int) -> u32,
    pub dir_add: unsafe extern "C" fn(*mut c_void, u32, *const u32, *const CSiftColDeltaBatch, c_int) -> u32,
    pub reserve_gens: unsafe extern "C" fn(*mut c_void, u32) -> u64,
    pub new_page: unsafe extern "C" fn(*mut c_void, *const CSiftColDeltaBatch, u32, u16, u64) -> u32,
    pub commit_anchor: unsafe extern "C" fn(*mut c_void, *const CSiftColDeltaAnchor),
}
#[repr(C)]
#[derive(Debug)]
pub struct DiskChainRs {
    pub rel: *mut HostRel,
    pub entry: *const CSiftPartitionEntry,
    pub capture: *mut CSiftColDeltaAnchor,
    pub tail_blk: u32,
    pub tail_committed: bool,
    pub chain_mask: u32,
    pub gen_next: u64,
    pub gen_left: u32,
    pub new_pages: crate::types::CSiftNewPageLog,
    pub alloc_blks: Vec<u32>,
    pub replace_blks: Vec<u32>,
    pub committed: bool,
}
impl DiskChainRs {
    pub fn new(rel: &HostRel, entry: &CSiftPartitionEntry, capture: Option<&mut CSiftColDeltaAnchor>) -> Self {
        Self {
            rel: rel.as_ptr(),
            entry,
            capture: capture.map_or(ptr::null_mut(), ptr::from_mut),
            tail_blk: INVALID_BLOCK_NUMBER,
            tail_committed: false,
            chain_mask: 0,
            gen_next: 0,
            gen_left: 0,
            new_pages: crate::types::CSiftNewPageLog { index: rel.as_ptr(), x: Default::default() },
            alloc_blks: Vec::new(),
            replace_blks: Vec::new(),
            committed: false,
        }
    }
}
#[inline]
pub fn cd_chain_mask(attnum_bloom: u64) -> u32 {
    let folded = (attnum_bloom as u32) | ((attnum_bloom >> 32) as u32);
    if folded == 0 && attnum_bloom != 0 { 1 } else { folded }
}
#[inline]
pub const fn cd_anchor_none() -> CSiftColDeltaAnchor {
    CSiftColDeltaAnchor {
        magic: 0x4344_4C41,
        version: 1,
        npages: 0,
        delta_head_blkno: INVALID_BLOCK_NUMBER,
        flags: 0,
        pad: 0,
        min_xid: 0,
        max_xid: 0,
    }
}
#[inline]
pub const fn cd_anchor_has_chain(a: &CSiftColDeltaAnchor) -> bool {
    a.delta_head_blkno != INVALID_BLOCK_NUMBER
}
#[inline]
pub const fn cd_anchor_sane(a: &CSiftColDeltaAnchor) -> bool {
    a.magic == 0x4344_4C41
        && a.version == 1
        && a.pad == 0
        && (a.flags & !0x1F) == 0
        && if cd_anchor_has_chain(a) { a.npages >= 1 } else { a.npages == 0 }
}
#[inline]
pub fn cd_anchor_stamp(a: &CSiftColDeltaAnchor) -> u64 {
    sift_pg_base::delta_anchor_stamp!(a)
}
#[inline]
pub fn cd_corrupt_err(rel: &HostRel, msg: &str) -> SiftError {
    let c = sift_pg_base::cstr::cstring_lossy(msg);
    crate::leaf::cd_report_err(crate::leaf::CdError::Corrupt(rel), &c)
        .err()
        .unwrap_or_else(|| SiftError::invariant(msg))
}
#[inline]
pub fn cd_corrupt_raise(rel: &HostRel, msg: &str) -> ! {
    let mut eb = SiftErrBuf::default();
    let st = (|| {
        let c = sift_pg_base::cstr::cstring_lossy(msg);
        unsafe {
            crate::leaf::sift_f2_pg_cd_op_try(
                2,
                &mut CSiftF2PgIo { a: 6, b: 0, p0: rel.as_ptr().cast(), cp0: c.as_ptr().cast(), ..Default::default() },
                &mut eb,
            )
        }
    })();
    unsafe { sift_pg_raise_status(ptr::null_mut(), st, &eb) }
}
/* ---- Compact helpers (`cd_compact.rs`) ---- */
pub const fn cdc_page_room() -> u32 {
    SIFT_COL_DELTA_PAGE_ROOM
}
pub fn cdc_seen_cap() -> u32 {
    let slice = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 4) / 8;
    let cap = slice / 128;
    cap.clamp(512, (MAX_ALLOC_SIZE / 32) / 2) as u32
}
pub unsafe fn cdc_page_recs_begin_try(
    src: &CSiftColDeltaPageSource,
    idx: c_int,
) -> Result<crate::cd::exec::PageRecords, SiftError> {
    let mut io =
        CSiftF2PgIo { a: 5, p1: (src.page as *mut u8).cast(), p2: src.ctx, i0: i64::from(idx), ..Default::default() };
    crate::leaf::cd_callback_op(&mut io)?;
    let page = unsafe { io.cp1.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>().as_ref() }
        .ok_or_else(|| SiftError::corrupt_data("null column delta page"))?;
    unsafe { sift_rs_cdc_page_recs_extract(page, idx, src.skip, io.b) }
}
pub unsafe fn cdc_decode_move_tid(
    buf: &[u8; crate::common::SIFT_COL_DELTA_MAX_REC_BYTES],
    h: &CSiftColDeltaEntryHdr,
) -> u64 {
    let mut mv = CSiftColDeltaMove::default();
    if unsafe { sift_col_delta_decode_move(ptr::null(), buf.as_ptr(), ptr::from_ref(h).cast(), &mut mv) } {
        mv.new_tid
    } else {
        0
    }
}
pub fn cdc_run_new() -> CSiftColDeltaRun {
    let mut run = FromZeros::new_zeroed();
    unsafe { sift_col_delta_run_init(&mut run) };
    run
}
pub unsafe fn cdc_run_feed<'a>(
    run: &mut CSiftColDeltaRun,
    rec: Option<&[u8; crate::common::SIFT_COL_DELTA_MAX_REC_BYTES]>,
    out: &'a mut [u8; crate::common::SIFT_COL_DELTA_RUN_OUT_BYTES],
) -> &'a [u8] {
    let n = unsafe { sift_col_delta_run_feed(run, rec.map_or(ptr::null(), |r| r.as_ptr()), out.as_mut_ptr()) };
    &out[..n as usize]
}
pub unsafe fn cdc_batch_add(batch: &mut CSiftColDeltaBatch, next: u64, rec: &[u8]) {
    unsafe { sift_col_delta_batch_add(batch, next, rec.as_ptr()) }
}
pub unsafe fn cdc_emit_try(
    emit: unsafe extern "C" fn(*mut c_void, *mut CSiftColDeltaBatch),
    ctx: *mut c_void,
    pg: *mut CSiftColDeltaBatch,
) -> Result<(), SiftError> {
    crate::leaf::cd_callback_op(&mut CSiftF2PgIo {
        a: 6,
        p1: (emit as *mut u8).cast(),
        p2: ctx,
        p3: pg.cast(),
        ..Default::default()
    })
}
/// Puts the value of a patch in place of that of `row`, and returns the reference to a wide value that goes away.
///
/// # Safety
/// The text of the patch, if it holds one, must be readable.
pub unsafe fn fold_value(
    rows: &mut dyn FoldRows,
    col: usize,
    patch: &CSiftColDeltaPatch,
) -> Result<Option<Vec<u8>>, SiftError> {
    let (row, kind) = (usize::from(patch.row_ordinal), rows.kind(col));
    let old = rows.cell(col, row);
    let replaced = (old.tag == SIFT_COLTAG_WIDE_BLOB && !old.payload.is_empty()).then(|| old.payload.to_vec());
    let value = match kind {
        Kind::Int => Value::Int(patch.val_bits as i64),
        Kind::Float => Value::Float(f64::from_bits(patch.val_bits)),
        // SAFETY: the caller promises it.
        Kind::Text => Value::Text(unsafe { opt_slice(patch.val_bits as *const u8, patch.vlen.into()) }),
    };
    let value = (patch.flags & SIFT_CDCOL_IS_NULL == 0).then_some(value);
    let tag = if patch.flags & SIFT_CDCOL_HAS_TAG != 0 { patch.tag } else { 0 };
    rows.set(col, row, &Cell { value, tag, payload: &[] })?;
    Ok(replaced)
}
/* ---- XLog helpers (non-WAL part) ---- */
pub fn cdxl_damage_try(msg: &core::ffi::CStr) -> Result<(), SiftError> {
    crate::leaf::cd_report_err(crate::leaf::CdError::Damage, msg)
}
pub unsafe fn cdxl_check_try(rel: &HostRel, e: &CSiftPartitionEntry) -> Result<(), SiftError> {
    unsafe {
        let entry = ptr::from_ref(e).cast::<c_void>();
        let flagged = (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
        let mut chain: CSiftColDeltaChain = FromZeros::new_zeroed();
        if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
            let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
            part_tail_read_inner(rel, &*entry.cast::<SiftPartitionEntry>(), &mut tv)?;
            if flagged != tv.has_col_delta {
                return Err(cd_corrupt_err(
                    rel,
                    &format!("Partition {} and its tail block disagree on SIFT_PARTENTRY_HAS_COL_DELTA.", e.part_id),
                ));
            }
            if tv.has_col_delta && sift_col_delta_load_chain(rel.as_ptr().cast(), entry, 0, &mut chain) {
                sift_col_delta_chain_free(ptr::from_mut(&mut chain));
            }
        } else {
            let raw_a = sift_manifest_read_col_delta(rel, entry.cast());
            let a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&raw_a).cast());
            if flagged != cd_anchor_has_chain(&a) {
                return Err(cd_corrupt_err(
                    rel,
                    &format!("Partition {} and its anchor disagree on column delta chain.", e.part_id),
                ));
            }
            if sift_col_delta_load_chain(rel.as_ptr().cast(), entry, 0, &mut chain) {
                sift_col_delta_chain_free(ptr::from_mut(&mut chain));
            }
        }
        Ok(())
    }
}
/* ---- Horizon / ViewTail / Safe CDDIR / LoadChainView ---- */
pub unsafe extern "C" fn sift_col_delta_horizon_status(ctx: *mut CXidHorizonCache, xid: u32, fxid: *mut u64) -> c_int {
    let hc = unsafe { &mut *ctx };
    let next_u64 = hc.next.value;
    let next_xid = next_u64 as u32;
    let after = sift_abi::xid::xid_follows(xid, next_xid);
    let base = if after { sift_f2d_read_next_fxid() } else { next_u64 };
    let val = crate::leaf::lock::xid_fxid_at(base, xid);
    unsafe {
        *fxid = val;
        sift_xid_horizon_status(hc, xid)
    }
}
pub unsafe fn sift_col_delta_view_tail<'a>(
    v: &'a CSiftPlanSnapshot,
    e: &CSiftPartitionEntry,
) -> Option<&'a CSiftPartTailView> {
    if v.tails.is_null() || v.npartitions <= 0 {
        return None;
    }
    let n = v.npartitions as usize;
    let parts = unsafe { opt_slice(v.partitions, n) };
    let tails = unsafe { opt_slice(v.tails, n) };
    let lo = parts.partition_point(|p| p.key_lo[..] <= e.key_lo[..]);
    if lo > 0 && parts[lo - 1].part_id == e.part_id {
        return Some(&tails[lo - 1]);
    }
    parts.iter().position(|part| part.part_id == e.part_id).map(|i| &tails[i])
}
pub(crate) fn part_change_held(rel: &HostRel, pid: u64) -> bool {
    let lock = PartLock::Change.of(rel, pid);
    lock.held(LockMode::EXCLUSIVE) || lock.held(LockMode::SHARE)
}
fn read_directory(rel: &HostRel, pid: u64, a: &CSiftColDeltaAnchor) -> Result<DirChainRead, SiftError> {
    if a.flags & SIFT_CDLA_INDEXED_DIR == 0 {
        return Ok(DirChainRead::default());
    }
    let mut disk = CSiftColDeltaDiskReader {
        rel: rel.as_ptr(),
        part_id: pid as u32,
        snap_manifest_ver: 0,
        head_mask: ptr::null_mut(),
    };
    unsafe { sift_rs_cddir_read_dir_chain(a, &sift_col_delta_disk_reader(&mut disk), false) }
}
pub fn sift_col_delta_safe_cddir_entries(
    rel: &HostRel,
    pid: u64,
    a: &CSiftColDeltaAnchor,
) -> Result<DirChainRead, SiftError> {
    let _guard = (a.flags & SIFT_CDLA_INDEXED_DIR != 0 && !part_change_held(rel, pid))
        .then(|| crate::types::StructReadGuard::begin(rel))
        .transpose()?;
    read_directory(rel, pid, a)
}
pub fn sift_col_delta_safe_cddir_open(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
) -> Result<Option<(CSiftColDeltaAnchor, DirChainRead)>, SiftError> {
    let guard = crate::types::StructReadGuard::begin(rel)?;
    let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
    if !unsafe { sift_part_tail_read_current(guard.as_ref(), ptr::from_ref(e).cast(), &mut tv) } || !tv.has_col_delta {
        return Ok(None);
    }
    let a = unsafe { ptr::read(ptr::from_ref(&tv.col_delta).cast()) };
    Ok(Some((a, read_directory(rel, e.part_id, &a)?)))
}
