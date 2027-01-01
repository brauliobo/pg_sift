use crate::cd::decoded::PointRec;
use crate::common::init_page_recs;
use crate::host::{sift_col_delta_collector_page, sift_col_delta_decode_col};
use crate::host::{sift_col_delta_decode_move, sift_col_delta_recs_next};

use crate::types::{CSiftColDeltaCollector, CSiftColDeltaTarget};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::SIFT_RS_BLCKSZ;
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::PAGE_DATA_OFF;
use sift_pg_base::guard::opt_slice;
use sift_table_f2::col_delta::page;
#[derive(Debug)]
pub struct PageRecords {
    pub bytes: Vec<u8>,
    pub offsets: Vec<usize>,
}
impl PageRecords {
    pub fn get(&self, k: usize) -> &[u8] {
        let end = self.offsets.get(k + 1).copied().unwrap_or(self.bytes.len());
        &self.bytes[self.offsets[k]..end]
    }
}
pub unsafe fn sift_rs_cdc_page_recs_extract(
    page: &[u8; SIFT_RS_BLCKSZ],
    idx: c_int,
    skip: u32,
    mut count: u32,
) -> Result<PageRecords, SiftError> {
    unsafe {
        let (_, mut it) = init_page_recs(page.as_ptr().cast(), false);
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
        let mut offs: Vec<usize> = Vec::with_capacity((count as usize).clamp(1, 256));
        let mut recs: Vec<u8> = Vec::with_capacity(SIFT_RS_BLCKSZ);
        while count > 0 && (it.left > 0 || it.p < it.end) {
            if !sift_col_delta_recs_next(&mut it, &mut rec_ptr, &mut h) {
                return Err(SiftError::corrupt_data("a column delta page has fewer records than its summary says"));
            }
            count -= 1;
            offs.push(recs.len());
            recs.extend_from_slice(opt_slice(rec_ptr, h.rec_bytes as usize));
        }
        Ok(PageRecords { bytes: recs, offsets: offs })
    }
}
pub fn sift_rs_cdc_decode_col_attnums(rec: &[u8], dst: &mut [i16]) -> bool {
    let Some(body) = rec.get(size_of::<SiftColDeltaEntryHdr>()..) else {
        return false;
    };
    unsafe {
        let mut p = body.as_ptr();
        let end = body.as_ptr_range().end;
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
/// # Safety
/// `page` is a checked column delta page.
pub unsafe fn page_point_recs(page: &[u8; SIFT_RS_BLCKSZ]) -> Vec<PointRec> {
    let mut recs = Vec::with_capacity(64);
    unsafe {
        let (_, mut it) = init_page_recs(page.as_ptr().cast(), true);
        let (mut rec_ptr, mut h) = (ptr::null(), SiftColDeltaEntryHdr::default());
        while sift_col_delta_recs_next(&mut it, &mut rec_ptr, &mut h) {
            let mut mv = crate::types::CSiftColDeltaMove::default();
            let move_tid = if sift_col_delta_decode_move(&it, rec_ptr, &h, &mut mv) { mv.new_tid } else { 0 };
            recs.push(PointRec {
                part_gen: h.part_gen,
                move_tid,
                granule_id: h.granule_id,
                xmin: h.xmin,
                cid: h.cid,
                row_ordinal: h.row_ordinal,
            });
        }
    }
    recs
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CVisitPageStats {
    pub records: u64,
    pub batches_skipped: u64,
    pub granule_records: u64,
}
pub(crate) unsafe fn sift_rs_cdp_visit_page(
    page: &crate::cd::decoded::PageCopy,
    rev: bool,
    target: &mut CSiftColDeltaTarget,
    col: &mut CSiftColDeltaCollector,
    mut visible: impl FnMut(u32, u32) -> Result<bool, SiftError>,
) -> Result<CVisitPageStats, SiftError> {
    unsafe {
        let (page_bytes, mut it) = init_page_recs(page.0.as_ptr().cast(), false);
        let chain_pages = u16::from_le_bytes([page_bytes[PAGE_DATA_OFF + 18], page_bytes[PAGE_DATA_OFF + 19]]);
        sift_col_delta_collector_page(col, chain_pages);
        let (mut stats, mut rec_ptr) = (CVisitPageStats::default(), ptr::null());
        let mut h = SiftColDeltaEntryHdr::default();
        while sift_col_delta_recs_next(&mut it, &mut rec_ptr, &mut h) {
            let mut mv = crate::types::CSiftColDeltaMove::default();
            if rev {
                if !sift_col_delta_decode_move(&it, rec_ptr, &h, &mut mv) || mv.new_tid != target.tid {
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
            if !visible(h.xmin, h.cid)? {
                continue;
            }
            if rev {
                target.part_gen = mv.part_gen;
                target.granule_id = mv.granule_id;
                target.row_ordinal = mv.row_ordinal;
            } else {
                crate::host::sift_col_delta_collect_record(col, rec_ptr, &h);
            }
        }
        Ok(stats)
    }
}
pub use page::time_col_flags_for_att as sift_rs_time_col_flags_for_att;
pub use page::{PointTailKey, point_tail_cache_hit as sift_rs_point_tail_cache_hit};
pub use page::{
    decode_cd_page_prev_xids as sift_rs_decode_cd_page_prev_xids,
    decode_head_mask_page as sift_rs_decode_head_mask_page, decode_head_page_stamp as sift_rs_decode_head_page_stamp,
};
#[derive(Debug)]
pub struct CdiAdmitPlanInput {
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
    CdiAdmitPlanInput {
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
    }: CdiAdmitPlanInput,
) -> c_int {
    use crate::host::sift_col_delta_stage_part_bytes;
    use crate::host::{sift_col_delta_admit, sift_col_delta_payload_bytes};
    use crate::host_helpers::host_limit;
    use crate::types::CSiftColDeltaPolicyIn;
    use sift_pg_base::abi::consts_shared::SIFT_CD_OK;
    const SIFT_CD_CHAIN_FULL: c_int = 9;
    use sift_pg_base::abi::consts_shared::{SIFT_COL_DELTA_MAX_COLS_PER_REC, SIFT_COL_DELTA_MAX_PAGES};
    unsafe {
        let payload_bytes = if overflow || nchanged > SIFT_COL_DELTA_MAX_COLS_PER_REC as i32 {
            u32::MAX
        } else {
            sift_col_delta_payload_bytes(cols, nchanged)
        };
        let staged_bytes = if stg.is_null() { 0 } else { sift_col_delta_stage_part_bytes(stg, part_id) };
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
