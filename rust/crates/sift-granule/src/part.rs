//! Partial / lazy granule I/O (`LazyGranule`, `sift_lazy_granule_load_framed`)
//! and `RangeZone` wire format mirroring `src/col/granule/part/{read,range_zone}.c`.

use crate::{
    CHUNK_ALL_NULL, CHUNK_ALL_VALID, CHUNK_COMPRESSED, CHUNK_ELEMS, CHUNK_FRAME_HDR_SIZE,
    CHUNK_HAS_KINDS, CHUNK_HAS_OVERFLOW, ENC_FRAMED, ENC_KEY_ANY, FRAME_ROWS, rup8,
};

const fn frame_table_len(nframes: u32) -> usize {
    CHUNK_FRAME_HDR_SIZE + rup8(((nframes as usize) + 1) * 4)
}

/// Checks whether a framed chunk is eligible for partial frame loading, returning
/// `Some((nframes, frame_table_bytes))`.
pub fn chunk_partial_frame_table(
    enc: u16,
    flags: u16,
    len: u32,
    nnonnull: u32,
    min_framed_bytes: u32,
) -> Option<(u32, usize)> {
    const DISALLOWED_FLAGS: u16 =
        CHUNK_COMPRESSED | CHUNK_HAS_KINDS | CHUNK_HAS_OVERFLOW | CHUNK_ELEMS | CHUNK_ALL_NULL;
    if (enc & ENC_FRAMED) == 0
        || (flags & CHUNK_ALL_VALID) == 0
        || (flags & DISALLOWED_FLAGS) != 0
        || (enc & ENC_KEY_ANY) != 0
        || len <= min_framed_bytes
        || (nnonnull as usize) < FRAME_ROWS * 2
    {
        return None;
    }
    let nframes = (nnonnull as usize).div_ceil(FRAME_ROWS) as u32;
    let table = frame_table_len(nframes);
    if nframes <= 256 && (len as usize) > table {
        Some((nframes, table))
    } else {
        None
    }
}
