//! Format 2.5 persistent O(delta) journal (`SEC_SCOPE_DELTA_JOURNAL`, `0x0426`,
//! `SDJ1` v1) and Format 2.4 settled delete / column-delta absorption
//! (`SEC_SCOPE_ABSORBED`, `0x0423`, `SABS` + `SABD` trailer) matching
//! `src/col/f2/scope/{delta_journal.c,delta.c,absorb.c,absorb_delta.c}` and
//! `src/col/f2/cube/absorbed.h`.

use sift_f2_wire::page::SIFT_PAGE_PAYLOAD;

pub const SIFT_SCOPE_DELTA_MAGIC: u32 = 0x5344_4A31; // "SDJ1"
pub const SIFT_SCOPE_DELTA_VER: u16 = 1;
pub const SIFT_SCOPE_DJ_LZ4: u16 = 1u16 << 0;
pub const SIFT_SCOPE_DJ_ZSTD: u16 = 1u16 << 1;

/// Maximum inline section size for a single-page delta journal part (`delta_journal.c`).
pub const SIFT_SCOPE_DJ_INLINE_CAP: usize = SIFT_PAGE_PAYLOAD - 104 - 24 - 64;

// ---------------------------------------------------------------------------
// SEC_SCOPE_DELTA_JOURNAL (`SDJ1` v1, 64-byte header)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// SEC_SCOPE_ABSORBED (`0x0423`, `SABS` + `SABD` trailer)
// ---------------------------------------------------------------------------
