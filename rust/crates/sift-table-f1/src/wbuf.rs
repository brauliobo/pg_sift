use sift_abi::align::align8;
use sift_f1_store::wire::MAX_HEAP_TUPLES_PER_PAGE;

/// Maximum offsets per virtual block (`SIFT_TBL_MAX_OFF`).
pub const SIFT_TBL_MAX_OFF: u16 = MAX_HEAP_TUPLES_PER_PAGE;
/// `SiftTblPageHdr` serialized byte size: `16 + 291 * 2 = 598`, aligned to 8 = `600`.
pub(crate) const TBL_PAGE_HDR_RAW_SIZE: usize = 16 + (SIFT_TBL_MAX_OFF as usize) * 2;
pub const TBL_PAGE_INIT: usize = align8(TBL_PAGE_HDR_RAW_SIZE);
/// `SiftTblRec` header wire size (24 bytes).
pub(crate) const TBL_REC_HDR_SIZE: usize = 24;

// Compile-time guardrails matching C `src/table/f1/table.h` (`MAXALIGN(sizeof(SiftTblPageHdr))`).
const _: () = assert!(TBL_PAGE_HDR_RAW_SIZE == 598);
const _: () = assert!(TBL_PAGE_INIT == 600);
const _: () = assert!(TBL_REC_HDR_SIZE == 24);

pub fn write_buffer_capacity(limit_kb: i32, vblocks_sb: u32) -> u32 {
    let pages = ((limit_kb.max(0) as u64) * 1024 / sift_abi::SIFT_RS_BLCKSZ as u64)
        .min(sift_f1_store::enc::SIFT_TBL_MAX_WBUF_PAGES as u64) as u32;
    let sb = vblocks_sb.max(1);
    (pages / sb).max(1) * sb
}

pub fn path_zones_key(segs: &[sift_f1_store::dml_promote_gscan_wire_types::CF1DirSegMeta]) -> u64 {
    segs.iter().fold(segs.len() as u64, |key, seg| {
        let generation = if seg.kind == sift_abi::format::SIFT_SEG_IMMUTABLE {
            seg.gen_id
        } else {
            0
        };
        key.wrapping_mul(1_000_003).wrapping_add(generation)
    })
}
