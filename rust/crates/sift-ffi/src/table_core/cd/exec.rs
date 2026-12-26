//! Thin C-ABI FFI shims for `src/table/f2/col_delta/{exec_pg,dir_pg}.c`
//! page record extraction, posting scans, point visits (replacing C inline
//! `sift_col_delta_recs_more` / `sift_col_delta_recs_skip_batch` loops), and
//! page header decoding.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::{SIFT_PAGE_DATA_OFFSET, SiftError};
use sift_table_f2::col_delta::page_ops;

use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::{
    CSiftColDeltaMove, sift_col_delta_decode_move, sift_col_delta_recs_next,
};
use crate::f2_fsm_manifest_ffi::col_delta_types::{
    CSiftColDeltaPatch as FmPatch, CSiftColDeltaTarget, sift_col_delta_decode_col,
};
use crate::ffi_guard;
use crate::r3_f2_fm_ffi::col_delta_overlay::{
    CSiftColDeltaCollector, sift_col_delta_collector_page,
};
use crate::table_core::host_helpers::host_alloc;

use crate::guard::{opt_slice, opt_slice_mut};
use crate::table_core::common::host_call;
use crate::table_core::common::init_page_recs;

const PAGE_DATA_OFF: usize = SIFT_PAGE_DATA_OFFSET as usize;

/// C-ABI layout matching `CPointRecInfo` (`src/table/f2/col_delta/exec_pg.c`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPointRecInfo {
    pub part_gen: u64,
    pub granule_id: u32,
    pub row_ordinal: u16,
    pub pad: u16,
    pub move_tid: u64,
}

const _: () = assert!(size_of::<CPointRecInfo>() == 24);

/// Extracts all records and their byte offsets from `page` (skipping `skip` records
/// when `idx == 0`) into `palloc`-allocated `*recs_out` / `*offs_out` (`dir_pg.c`).
///
/// # Safety
/// `page` must be an 8192-byte column-delta page; output pointers writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdc_page_recs_extract(
    page: *const c_char,
    idx: c_int,
    skip: u32,
    mut count: u32,
    recs_out: *mut *mut u8,
    offs_out: *mut *mut u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if page.is_null() {
            return Err(SiftError::CorruptData {
                msg: "null page in sift_rs_cdc_page_recs_extract".to_owned(),
                detail: String::new(),
            });
        }
        // SAFETY: `page` points to an 8192-byte column-delta page; outputs are writable.
        unsafe {
            let (_, mut it) = init_page_recs(page, false);
            let mut rec_ptr: *const u8 = ptr::null();
            let mut h = SiftColDeltaEntryHdr::default();
            if idx == 0 {
                for _ in 0..skip {
                    if count == 0 {
                        break;
                    }
                    count -= 1;
                    if !sift_col_delta_recs_next(&mut it, &mut rec_ptr, &mut h) {
                        return Err(SiftError::CorruptData {
                            msg: "a column delta page has fewer records than its summary says"
                                .to_owned(),
                            detail: String::new(),
                        });
                    }
                }
            }
            let mut offs: Vec<u32> = Vec::with_capacity((count as usize).clamp(1, 256));
            let mut recs: Vec<u8> = Vec::with_capacity(SIFT_RS_BLCKSZ);
            while count > 0 && (it.left > 0 || it.p < it.end) {
                if !sift_col_delta_recs_next(&mut it, &mut rec_ptr, &mut h) {
                    return Err(SiftError::CorruptData {
                        msg: "a column delta page has fewer records than its summary says"
                            .to_owned(),
                        detail: String::new(),
                    });
                }
                count -= 1;
                offs.push(recs.len() as u32);
                recs.extend_from_slice(opt_slice(rec_ptr, h.rec_bytes as usize));
            }
            let n = offs.len() as u32;
            let rbuf = host_alloc(ptr::null_mut(), recs.len().max(1), 8, false).cast::<u8>();
            let obuf = host_alloc(
                ptr::null_mut(),
                offs.len().max(1) * size_of::<u32>(),
                4,
                false,
            )
            .cast::<u32>();
            if rbuf.is_null() || obuf.is_null() {
                return Err(SiftError::Oom {
                    msg: "out of memory allocating column delta page record buffers".to_owned(),
                    hint: String::new(),
                });
            }
            if !recs.is_empty() {
                ptr::copy_nonoverlapping(recs.as_ptr(), rbuf, recs.len());
            }
            if !offs.is_empty() {
                ptr::copy_nonoverlapping(offs.as_ptr(), obuf, offs.len());
            }
            *recs_out = rbuf;
            *offs_out = obuf;
            *n_out = n;
        }
        Ok(())
    })
}

/// Decodes `ncols` column attribute numbers from an encoded record (`dir_pg.c`).
///
/// # Safety
/// `rec` must have `rec_bytes` readable bytes; `out` must have `ncols` writable `i16`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdc_decode_col_attnums(
    rec: *const u8,
    rec_bytes: u16,
    ncols: u8,
    out: *mut i16,
) -> bool {
    if rec.is_null() || out.is_null() {
        return ncols == 0;
    }
    let hdr_sz = size_of::<SiftColDeltaEntryHdr>();
    if usize::from(rec_bytes) < hdr_sz {
        return false;
    }
    // SAFETY: `rec` has `rec_bytes` bytes and `out` has `ncols` writable elements.
    unsafe {
        let mut p = rec.add(hdr_sz);
        let end = rec.add(usize::from(rec_bytes));
        let dst = opt_slice_mut(out, usize::from(ncols));
        for slot in dst {
            let mut col = FmPatch::default();
            p = sift_col_delta_decode_col(p, end, &mut col);
            if p.is_null() {
                return false;
            }
            *slot = col.attnum;
        }
    }
    true
}

/// Scans all record postings on `page` into a `palloc`-allocated `CPointRecInfo[]` (`exec_pg.c`).
///
/// # Safety
/// `page` must be an 8192-byte column-delta page; output pointers writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdp_scan_page_postings(
    page: *const c_char,
    out: *mut *mut CPointRecInfo,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut items: Vec<CPointRecInfo> = Vec::with_capacity(64);
        // SAFETY: iterates validated column-delta page records.
        unsafe {
            let (_, mut it) = init_page_recs(page, true);
            let mut rec_ptr: *const u8 = ptr::null();
            let mut h = SiftColDeltaEntryHdr::default();
            while sift_col_delta_recs_next(&mut it, &mut rec_ptr, &mut h) {
                let mut mv = CSiftColDeltaMove::default();
                let tid = if sift_col_delta_decode_move(&it, rec_ptr, &h, &mut mv) {
                    mv.new_tid
                } else {
                    0
                };
                items.push(CPointRecInfo {
                    part_gen: h.part_gen,
                    granule_id: h.granule_id,
                    row_ordinal: h.row_ordinal,
                    pad: 0,
                    move_tid: tid,
                });
            }
            let buf = host_alloc(
                ptr::null_mut(),
                items.len().max(1) * size_of::<CPointRecInfo>(),
                8,
                false,
            )
            .cast::<CPointRecInfo>();
            if buf.is_null() {
                return Err(SiftError::Oom {
                    msg: "out of memory allocating point postings array".to_owned(),
                    hint: String::new(),
                });
            }
            ptr::copy_nonoverlapping(items.as_ptr(), buf, items.len());
            *out = buf;
            *n_out = items.len() as u32;
        }
        Ok(())
    })
}

/// Phase-visit counts collected during `sift_rs_cdp_visit_page`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVisitPageStats {
    pub records: u64,
    pub batches_skipped: u64,
    pub granule_records: u64,
}

/// Safe `SIFT_HOST_TRY`-wrapped visibility and record-collection callbacks for `sift_rs_cdp_visit_page`.
pub type CdpVisTryFn = unsafe extern "C" fn(
    ops: *const c_void,
    xmin: u32,
    cid: u32,
    vis_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;

pub type CdpCollectTryFn = unsafe extern "C" fn(
    col: *mut CSiftColDeltaCollector,
    rec: *const u8,
    h: *const SiftColDeltaEntryHdr,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Executes the full `sift_r3_cdp_visit_page_try` loop in Rust (`exec_pg.c`).
///
/// # Safety
/// All non-null pointers must be valid per caller contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdp_visit_page(
    pg: *const c_char,
    rev: bool,
    t: *mut CSiftColDeltaTarget,
    ops: *const c_void,
    col: *mut CSiftColDeltaCollector,
    vis_try: CdpVisTryFn,
    collect_try: CdpCollectTryFn,
    stats_out: *mut CVisitPageStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pg` is an 8192-byte page; `t`, `stats_out`, and callbacks are valid per caller contract.
        unsafe {
            let (page_bytes, mut it) = init_page_recs(pg, col.is_null());
            if !col.is_null() {
                let chain_pages = u16::from_le_bytes([
                    page_bytes[PAGE_DATA_OFF + 18],
                    page_bytes[PAGE_DATA_OFF + 19],
                ]);
                sift_col_delta_collector_page(col, chain_pages);
            }
            let target = &mut *t;
            let mut stats = CVisitPageStats::default();
            let mut rec_ptr: *const u8 = ptr::null();
            let mut h = SiftColDeltaEntryHdr::default();
            while sift_col_delta_recs_next(&mut it, &mut rec_ptr, &mut h) {
                let mut mv = CSiftColDeltaMove::default();
                if rev {
                    if !sift_col_delta_decode_move(&it, rec_ptr, &h, &mut mv)
                        || mv.new_tid != target.tid
                    {
                        continue;
                    }
                } else {
                    stats.records += 1;
                    if h.part_gen != target.part_gen || h.granule_id != target.granule_id {
                        it.left = 0;
                        stats.batches_skipped += 1;
                        continue;
                    }
                    stats.granule_records += 1;
                    if h.row_ordinal != target.row_ordinal {
                        continue;
                    }
                }
                let mut visible = false;
                host_call(|eb| vis_try(ops, h.xmin, h.cid, &mut visible, eb))?;
                if !visible {
                    continue;
                }
                if rev {
                    target.part_gen = mv.part_gen;
                    target.granule_id = mv.granule_id;
                    target.row_ordinal = mv.row_ordinal;
                } else if !col.is_null() {
                    host_call(|eb| collect_try(col, rec_ptr, &h, eb))?;
                } else {
                    target.tid = if sift_col_delta_decode_move(&it, rec_ptr, &h, &mut mv) {
                        mv.new_tid
                    } else {
                        0
                    };
                }
            }
            if !stats_out.is_null() {
                *stats_out = stats;
            }
        }
        Ok(())
    })
}

/// Decodes head-mask page header fields from an 8192-byte dir or data page (`exec_pg.c`).
///
/// # Safety
/// `page` must be 8192 bytes; output pointers writable.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_decode_head_mask_page(
    page: *const c_char,
    is_dir: bool,
    used_out: *mut u32,
    magic_out: *mut u32,
    ver_out: *mut u16,
    flags_out: *mut u16,
    count_out: *mut u32,
    mask_out: *mut u32,
) {
    // SAFETY: `page` points to an 8192-byte page and output pointers are writable.
    unsafe {
        let buf = opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ);
        if let Some(f) = page_ops::decode_head_mask_page(buf, is_dir) {
            *used_out = f.used;
            *magic_out = f.magic;
            *ver_out = f.version;
            *flags_out = f.flags;
            *count_out = f.count;
            *mask_out = f.chain_mask;
        }
    }
}

/// Extracts `(gen, lsn, used, crc)` from an 8192-byte page (`exec_pg.c`).
///
/// # Safety
/// `page` must be 8192 bytes; output pointers writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_decode_head_page_stamp(
    page: *const c_char,
    gen_out: *mut u64,
    lsn_out: *mut u64,
    used_out: *mut u32,
    crc_out: *mut u32,
) {
    // SAFETY: `page` points to an 8192-byte page and output pointers are writable.
    unsafe {
        let buf = opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ);
        if let Some(s) = page_ops::decode_head_page_stamp(buf) {
            *gen_out = s.gen_id;
            *lsn_out = s.lsn;
            *used_out = s.used;
            *crc_out = s.crc;
        }
    }
}

/// Extracts `(prev_blk, min_xid, max_xid)` from an 8192-byte column-delta page (`dir_pg.c`).
///
/// # Safety
/// `page` must be 8192 bytes; output pointers writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_decode_cd_page_prev_xids(
    page: *const c_char,
    prev_out: *mut u32,
    lo_out: *mut u64,
    hi_out: *mut u64,
) {
    // SAFETY: `page` points to an 8192-byte page and output pointers are writable.
    unsafe {
        let buf = opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ);
        if let Some(x) = page_ops::decode_cd_page_prev_xids(buf) {
            *prev_out = x.prev_blk;
            *lo_out = x.min_xid;
            *hi_out = x.max_xid;
        }
    }
}

/// Computes `SIFT_CDENT_FLAG_HAS_TIME0 | SIFT_CDENT_FLAG_HAS_TIME1` for `attno`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_time_col_flags_for_att(
    attno: c_int,
    time_col0_attno: c_int,
    time_col1_attno: c_int,
) -> u8 {
    page_ops::time_col_flags_for_att(attno, time_col0_attno, time_col1_attno)
}

/// Checks whether a cached `CPointTailHolder` matches the current read.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_point_tail_cache_hit(
    cacheable: bool,
    cached_ver: u64,
    cached_gen: u64,
    cached_part_id: u64,
    cached_appends: u64,
    cached_tail_blk: u32,
    ver: u64,
    gen_id: u64,
    part_id: u64,
    appends: u64,
    tail_blk: u32,
) -> bool {
    page_ops::point_tail_cache_hit(
        cacheable,
        cached_ver,
        cached_gen,
        cached_part_id,
        cached_appends,
        cached_tail_blk,
        ver,
        gen_id,
        part_id,
        appends,
        tail_blk,
    )
}

/// Evaluates column-delta admission policy (`sift_col_delta_admit` + `col_delta_max_pages`)
/// for `sift_r3_cdi_plan_try` (`exec_pg.c`).
///
/// # Safety
/// `cols` must have `nchanged` readable entries when `!overflow && nchanged <= 32`; `stg` may be null.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdi_admit_plan(
    live_attrs: c_int,
    row_in_part: bool,
    after_update_triggers: bool,
    nchanged: c_int,
    hits_index: bool,
    hits_protected: bool,
    overflow: bool,
    cols: *const crate::f2_fsm_manifest_ffi::col_delta_types::CSiftColDeltaCol,
    chain_pages: u32,
    stg: *const crate::f2_fsm_manifest_ffi::col_delta_types::CSiftColDeltaStage,
    part_id: u64,
    page_room: u64,
) -> c_int {
    use crate::r3_f2_fm_ffi::col_delta_core::stage::sift_col_delta_stage_part_bytes;
    use crate::r3_f2_fm_ffi::col_delta_core::{
        CSiftColDeltaPolicyIn, sift_col_delta_admit, sift_col_delta_payload_bytes,
    };
    use crate::table_core::host_helpers::host_limit;

    const SIFT_CD_OK: c_int = 0;
    const SIFT_CD_CHAIN_FULL: c_int = 9;
    const SIFT_COL_DELTA_MAX_COLS_PER_REC: c_int = 32;
    const SIFT_COL_DELTA_MAX_PAGES: i64 = 60_000;

    // SAFETY: calls `r3_f2_fm_ffi` admission helpers on validated pointers.
    unsafe {
        let payload_bytes = if overflow || nchanged > SIFT_COL_DELTA_MAX_COLS_PER_REC {
            u32::MAX
        } else {
            sift_col_delta_payload_bytes(cols, nchanged)
        };
        let staged_bytes = if stg.is_null() {
            0
        } else {
            sift_col_delta_stage_part_bytes(stg, part_id)
        };
        let staged_pages = page_ops::staged_pages_from_bytes(staged_bytes, page_room);
        let policy_in = CSiftColDeltaPolicyIn {
            live_attrs,
            row_in_part,
            after_update_triggers,
            nchanged,
            hits_index,
            hits_protected,
            payload_bytes,
            chain_pages,
            staged_pages,
        };
        let reason = sift_col_delta_admit(&policy_in);
        if reason == SIFT_CD_OK
            && chain_pages.saturating_add(staged_pages)
                >= host_limit(c"col_delta_max_pages", SIFT_COL_DELTA_MAX_PAGES) as u32
        {
            SIFT_CD_CHAIN_FULL
        } else {
            reason
        }
    }
}
