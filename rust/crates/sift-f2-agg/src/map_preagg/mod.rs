//! Map/JSONB-element pre-aggregate engine (`src/col/f2/agg/map_preagg*.c`).
//!
//! Includes:
//! - Hybrid month/day range-dim splitting & stitching ([`month_day`])
//! - Safe `'static` entity-keyed & map-key LEFT JOIN dimension lookup caches.

pub mod contract_emit;
pub mod emit_cost;
pub mod fold_cover;
pub mod kmap;

use sift_abi::agg::{SVEC_BOOL, SVEC_DICT32, SVEC_I32};

/// Writes a scalar payload value into a packed vector buffer at lane `idx`
/// using the exact element width of `vtype` (`1` for `SVEC_BOOL`, `4` for
/// `SVEC_I32`/`SVEC_DICT32`, `8` for 64-bit scalar/datum lanes).
#[inline]
pub fn write_scalar_lane_bytes(vtype: u32, dst: &mut [u8], idx: usize, val: u64) {
    match vtype {
        SVEC_BOOL => dst[idx] = u8::from(val != 0),
        SVEC_I32 | SVEC_DICT32 => {
            let off = idx * 4;
            dst[off..off + 4].copy_from_slice(&(val as u32).to_ne_bytes());
        }
        _ => {
            let off = idx * 8;
            dst[off..off + 8].copy_from_slice(&val.to_ne_bytes());
        }
    }
}
