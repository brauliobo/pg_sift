//! Multi-stream sorted projection merge (`proj/merge.{h,c}`), bounded Top-K
//! heap for unordered fallback parts, and index-only sort visibility/reconstruction
//! (`proj/sort_ios.{h,c}`).

/* ===================== Index-Only Sort (`sort_ios.{h,c}`) ===================== */

pub const SIFT_PROJ_VET_CACHE_SZ: usize = 64;

/// Checks whether a PostgreSQL type OID can be reconstructed directly from exact
/// projection cells without heap fetch (`sift_agg_sort_ios_type`).
#[inline]
pub const fn sort_ios_type_ok(typid: u32) -> bool {
    matches!(
        typid,
        16 | 17 | 20 | 21 | 23 | 25 | 700 | 701 | 1043 | 1082 | 1114 | 1184 | 1700 | 2950
    )
}
