use crate::common::{host_call, init_page_recs};
use crate::host::{sift_col_delta_collector_page, sift_col_delta_decode_col};
use crate::host::{sift_col_delta_decode_move, sift_col_delta_recs_next};
use crate::host_helpers::host_alloc;
use crate::types::{CSiftColDeltaCollector, CSiftColDeltaTarget};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::PAGE_DATA_OFF;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_table_f2::col_delta::page;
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
pub unsafe fn sift_rs_cdc_page_recs_extract(
    page: *const c_char,
    idx: c_int,
    skip: u32,
    mut count: u32,
    recs_out: &mut *mut u8,
    offs_out: &mut *mut u32,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    if page.is_null() {
        return Err(SiftError::corrupt_data(
            "null page in sift_rs_cdc_page_recs_extract",
        ));
    }
    unsafe {
        let (_, mut it) = init_page_recs(page, false);
        let mut rec_ptr = ptr::null();
        let mut h = SiftColDeltaEntryHdr::default();
        if idx == 0 {
            for _ in 0..skip {
                if count == 0 {
                    break;
                }
                count -= 1;
                if !sift_col_delta_recs_next(&mut it, &mut rec_ptr, &mut h) {
                    return Err(SiftError::corrupt_data(
                        "a column delta page has fewer records than its summary says".to_owned(),
                    ));
                }
            }
        }
        let mut offs: Vec<u32> = Vec::with_capacity((count as usize).clamp(1, 256));
        let mut recs: Vec<u8> = Vec::with_capacity(SIFT_RS_BLCKSZ);
        while count > 0 && (it.left > 0 || it.p < it.end) {
            if !sift_col_delta_recs_next(&mut it, &mut rec_ptr, &mut h) {
                return Err(SiftError::corrupt_data(
                    "a column delta page has fewer records than its summary says",
                ));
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
            return Err(SiftError::oom(
                "out of memory allocating column delta page record buffers",
                String::new(),
            ));
        }
        sift_pg_base::guard::write_slice(rbuf, recs.as_ref());
        sift_pg_base::guard::write_slice(obuf, offs.as_ref());
        *recs_out = rbuf;
        *offs_out = obuf;
        *n_out = n;
    }
    Ok(())
}
pub unsafe fn sift_rs_cdc_decode_col_attnums(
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
    unsafe {
        let mut p = rec.add(hdr_sz);
        let end = rec.add(usize::from(rec_bytes));
        let dst = opt_slice_mut(out, usize::from(ncols));
        for slot in dst {
            let mut col = sift_pg_base::abi::sift_types::CSiftColDeltaPatch::default();
            p = sift_col_delta_decode_col(p, end, &mut col);
            if p.is_null() {
                return false;
            }
            *slot = col.attnum;
        }
    }
    true
}
pub unsafe fn sift_rs_cdp_scan_page_postings(
    page: *const c_char,
    out: *mut *mut CPointRecInfo,
    n_out: &mut u32,
) -> Result<(), SiftError> {
    let mut items: Vec<CPointRecInfo> = Vec::with_capacity(64);
    unsafe {
        let (_, mut it) = init_page_recs(page, true);
        let (mut rec_ptr, mut h) = (ptr::null(), SiftColDeltaEntryHdr::default());
        while sift_col_delta_recs_next(&mut it, &mut rec_ptr, &mut h) {
            let mut mv = crate::types::CSiftColDeltaMove::default();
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
            return Err(SiftError::oom(
                "out of memory allocating point postings array",
                String::new(),
            ));
        }
        sift_pg_base::guard::write_slice(buf, items.as_ref());
        *out = buf;
        *n_out = items.len() as u32;
    }
    Ok(())
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CVisitPageStats {
    pub records: u64,
    pub batches_skipped: u64,
    pub granule_records: u64,
}
pub type CdpVisTryFn = unsafe fn(
    ops: *const c_void,
    xmin: u32,
    cid: u32,
    vis_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
pub type CdpCollectTryFn = unsafe fn(
    col: *mut CSiftColDeltaCollector,
    rec: *const u8,
    h: *const SiftColDeltaEntryHdr,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[derive(Debug)]
pub struct SiftRsCdpVisitPageArgs<'a0> {
    pub pg: *const c_char,
    pub rev: bool,
    pub t: *mut CSiftColDeltaTarget,
    pub ops: *const c_void,
    pub col: *mut CSiftColDeltaCollector,
    pub vis_try: CdpVisTryFn,
    pub collect_try: CdpCollectTryFn,
    pub stats_out: &'a0 mut CVisitPageStats,
}
pub unsafe fn sift_rs_cdp_visit_page(
    SiftRsCdpVisitPageArgs {
        pg,
        rev,
        t,
        ops,
        col,
        vis_try,
        collect_try,
        stats_out,
    }: SiftRsCdpVisitPageArgs<'_>,
) -> Result<(), sift_host::SiftError> {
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
        let (mut stats, mut rec_ptr) = (CVisitPageStats::default(), ptr::null());
        let mut h = SiftColDeltaEntryHdr::default();
        while sift_col_delta_recs_next(&mut it, &mut rec_ptr, &mut h) {
            let mut mv = crate::types::CSiftColDeltaMove::default();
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
        *stats_out = stats;
    }
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsDecodeHeadMaskPageArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub page: *const c_char,
    pub is_dir: bool,
    pub used_out: &'a0 mut u32,
    pub magic_out: &'a1 mut u32,
    pub ver_out: &'a2 mut u16,
    pub flags_out: &'a3 mut u16,
    pub count_out: &'a4 mut u32,
    pub mask_out: &'a5 mut u32,
}
pub unsafe fn sift_rs_decode_head_mask_page(
    SiftRsDecodeHeadMaskPageArgs {
        page,
        is_dir,
        used_out,
        magic_out,
        ver_out,
        flags_out,
        count_out,
        mask_out,
    }: SiftRsDecodeHeadMaskPageArgs<'_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        let buf = opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ);
        if let Some(f) = page::decode_head_mask_page(buf, is_dir) {
            *used_out = f.used;
            *magic_out = f.magic;
            *ver_out = f.version;
            *flags_out = f.flags;
            *count_out = f.count;
            *mask_out = f.chain_mask;
        }
    }
}
pub unsafe fn sift_rs_decode_head_page_stamp(
    page: *const c_char,
    gen_out: &mut u64,
    lsn_out: &mut u64,
    used_out: &mut u32,
    crc_out: &mut u32,
) {
    unsafe {
        let buf = opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ);
        if let Some(s) = page::decode_head_page_stamp(buf) {
            *gen_out = s.gen_id;
            *lsn_out = s.lsn;
            *used_out = s.used;
            *crc_out = s.crc;
        }
    }
}
pub unsafe fn sift_rs_decode_cd_page_prev_xids(
    page: *const c_char,
    prev_out: &mut u32,
    lo_out: &mut u64,
    hi_out: &mut u64,
) {
    unsafe {
        let buf = opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ);
        if let Some(x) = page::decode_cd_page_prev_xids(buf) {
            *prev_out = x.prev_blk;
            *lo_out = x.min_xid;
            *hi_out = x.max_xid;
        }
    }
}
pub use page::time_col_flags_for_att as sift_rs_time_col_flags_for_att;
pub use page::{PointTailCacheHitArgs, point_tail_cache_hit as sift_rs_point_tail_cache_hit};
#[derive(Debug)]
pub struct SiftRsCdiAdmitPlanArgs {
    pub live_attrs: c_int,
    pub row_in_part: bool,
    pub after_update_triggers: bool,
    pub nchanged: c_int,
    pub hits_index: bool,
    pub hits_protected: bool,
    pub overflow: bool,
    pub cols: *const crate::types::CSiftColDeltaCol,
    pub chain_pages: u32,
    pub stg: *const crate::types::CSiftColDeltaStage,
    pub part_id: u64,
    pub page_room: u64,
}
pub unsafe fn sift_rs_cdi_admit_plan(
    SiftRsCdiAdmitPlanArgs {
        live_attrs,
        row_in_part,
        after_update_triggers,
        nchanged,
        hits_index,
        hits_protected,
        overflow,
        cols,
        chain_pages,
        stg,
        part_id,
        page_room,
    }: SiftRsCdiAdmitPlanArgs,
) -> c_int {
    use crate::host::sift_col_delta_stage_part_bytes;
    use crate::host::{sift_col_delta_admit, sift_col_delta_payload_bytes};
    use crate::host_helpers::host_limit;
    use crate::types::CSiftColDeltaPolicyIn;
    use sift_pg_base::abi::consts_shared::SIFT_CD_OK;
    const SIFT_CD_CHAIN_FULL: c_int = 9;
    use sift_pg_base::abi::consts_shared::{
        SIFT_COL_DELTA_MAX_COLS_PER_REC, SIFT_COL_DELTA_MAX_PAGES,
    };
    unsafe {
        let payload_bytes = if overflow || nchanged > SIFT_COL_DELTA_MAX_COLS_PER_REC as i32 {
            u32::MAX
        } else {
            sift_col_delta_payload_bytes(cols, nchanged)
        };
        let staged_bytes = if stg.is_null() {
            0
        } else {
            sift_col_delta_stage_part_bytes(stg, part_id)
        };
        let staged_pages = page::staged_pages_from_bytes(staged_bytes, page_room);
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
                >= host_limit(c"col_delta_max_pages", SIFT_COL_DELTA_MAX_PAGES as i64) as u32
        {
            SIFT_CD_CHAIN_FULL
        } else {
            reason
        }
    }
}
