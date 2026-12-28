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
