use crate::abi::consts::SIFT_META_FAILURES_MASK;
use crate::consts::{SIFT_BLCKSZ, SIFT_TBL_SEG_TOMB};
use crate::store::types::CSiftSegEntry;
use sift_f1_store::dir_substrate::wire::SiftSegKind;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1DirSummary {
    pub data_bytes: i64,
    pub l0_open: i32,
    pub l0_sealed: i32,
    pub l1_parts: i32,
    pub maint_failures: u32,
}
pub unsafe fn sift_rs_f1_inspect_dir_summary(
    segs: *const CSiftSegEntry,
    nsegs: i32,
    meta_flags: u32,
    is_table: bool,
    out: *mut CF1DirSummary,
) {
    unsafe {
        let mut sum = CF1DirSummary {
            maint_failures: if is_table { 0 } else { meta_flags & SIFT_META_FAILURES_MASK },
            ..CF1DirSummary::default()
        };
        if nsegs > 0 && !segs.is_null() {
            let slice = crate::guard::opt_slice(segs, nsegs.max(0) as usize);
            for e in slice {
                if is_table && (e.flags & SIFT_TBL_SEG_TOMB) != 0 {
                    continue;
                }
                if e.kind == SiftSegKind::Immutable as u8 {
                    sum.data_bytes += e.bytes as i64;
                    sum.l1_parts += 1;
                } else if e.kind == SiftSegKind::WbufSealed as u8 {
                    sum.l0_sealed += 1;
                } else if e.kind == SiftSegKind::WbufOpen as u8 {
                    sum.l0_open += 1;
                }
            }
        }
        *out = sum;
    }
}
pub fn sift_rs_f1_inspect_progress_total(segs: &[CSiftSegEntry], nsegs: i32, promote: bool) -> i64 {
    if nsegs <= 0 || segs.is_empty() {
        return 0;
    }
    let want = if promote { SiftSegKind::WbufSealed as u8 } else { SiftSegKind::Immutable as u8 };
    let slice = segs;
    slice.iter().filter(|e| e.kind == want).count() as i64
}
pub fn sift_rs_f1_inspect_status_bytes(
    relation_blocks: i64,
    free_blocks: i64,
    data_bytes: i64,
    size_out: &mut i64,
    meta_out: &mut i64,
    used_out: &mut i64,
) {
    let size = relation_blocks * (SIFT_BLCKSZ as i64);
    let free = free_blocks * (SIFT_BLCKSZ as i64);
    let meta = (size - data_bytes - free).max(0);
    let used = size - free;

    *size_out = size;
    *meta_out = meta;
    *used_out = used;
}
