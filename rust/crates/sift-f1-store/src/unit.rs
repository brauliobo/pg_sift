#![forbid(unsafe_code)]

//! Format 1 unit records (`COLU`/`COLK`) and `DLTA` / `WBUFKEY` write buffers.

// ============================================================================
// Unit Records (`COLU` superblock-cut & `COLK` key-cut + `COLK_TABFIRST`)
// ============================================================================

// ============================================================================
// F1 Table `DLTA` Write Buffer (`src/table/f1/ffi.h`) & `WBUFKEY` (minor 55)
// ============================================================================

pub const SIFT_TBL_MAX_WBUF_PAGES: usize = 1024;
pub const SIFT_TBL_ROW_MAX_INLINE: usize = 4096;

pub const SIFT_TBL_PAGE_OVFDATA: u16 = 0x0100;

pub const SIFT_TBL_REC_DEAD: u16 = 0x0001;
pub const SIFT_TBL_REC_SPEC: u16 = 0x0002;
pub const SIFT_TBL_REC_OVF: u16 = 0x0004;
