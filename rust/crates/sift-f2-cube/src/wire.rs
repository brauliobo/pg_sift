//! On-disk wire codecs for `SiftScopeCubeAcc`, `SiftScopeCubeHeader`,
//! `SiftScopeMetaHeader`, `SiftScopeL1Node`, `SiftScopeL2Root`, section directory,
//! trailer, 128-measure `SiftMeasMask` varint framing, and extrema counts / top-2
//! matching `src/col/f2/cube/{wire.h,record.h,cubewire.c,extrema_wire.h}`.

use sift_f2_wire::meas_mask::{put_varint_vec, zigzag};

use crate::shape::{SIFT_SLA_BINS, SIFT_SLA_FLOAT};

pub use crate::wire_cur::WireCur;
pub(crate) use crate::wire_cur::{put_var128, zig128};

// ---------------------------------------------------------------------------
// Cube encode & decode (`cubewire.c`)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub fn encode_leaf_body(
    out: &mut Vec<u8>,
    zflags: u16,
    nnull: u64,
    min: i64,
    max: i64,
    sum: i128,
    sum_f: f64,
    bin_n: &[u64; 5],
) {
    out.push(zflags as u8);
    put_varint_vec(out, nnull);
    if (zflags & SIFT_SLA_FLOAT) != 0 {
        out.extend_from_slice(&min.to_le_bytes());
        out.extend_from_slice(&max.to_le_bytes());
    } else {
        put_varint_vec(out, zigzag(min));
        put_varint_vec(out, zigzag(max));
    }
    put_var128(out, zig128(sum));
    if (zflags & SIFT_SLA_FLOAT) != 0 {
        out.extend_from_slice(&sum_f.to_le_bytes());
    }
    if (zflags & SIFT_SLA_BINS) != 0 {
        for &bn in bin_n {
            put_varint_vec(out, bn);
        }
    }
}
