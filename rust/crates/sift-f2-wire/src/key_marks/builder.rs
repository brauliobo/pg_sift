//! `SEC_KEY_MARKS` wire headers, `KeyMarksBuilder`, `aux_bytes`, and `concat_key_marks`.

use sift_host::SiftError;

use crate::key_marks::enc::{
    SIFT_KEY_COLS_MAX, SIFT_KEY_MARKS_EXACT, SIFT_KEY_MARKS_HAS_HI, SIFT_KEY_MARKS_MAGIC,
    SIFT_KEY_MARKS_SUBGRAN, SIFT_KEY_MARKS_VERSION, SIFT_KEY_MARKS_VERSION_V2,
    SIFT_KEY_SUBGRAN_ROWS, SiftKeyCol, SiftKeyKind, SiftKeySpec,
};
use crate::key_marks::reader::KeyMarks;
use crate::le;

// ---------------------------------------------------------------------------
// Wire headers (`SiftKeyMarksHdr`, `SiftKeySubMarksHdr`)
// ---------------------------------------------------------------------------

/// 16-byte `SEC_KEY_MARKS` header (`SiftKeyMarksHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftKeyMarksHdr {
    pub magic: u32,
    pub version: u16,
    pub nkey_cols: u8,
    pub key_bytes: u8,
    pub ngranules: u32,
    pub flags: u32,
}

crate::impl_wire_codec!(
    SiftKeyMarksHdr,
    size = 16,
    decode_msg = "the key marks are shorter than their header",
    decode_detail = false,
    fields = [
        magic: u32 => 0,
        version: u16 => 4,
        nkey_cols: u8 => 6,
        key_bytes: u8 => 7,
        ngranules: u32 => 8,
        flags: u32 => 12,
    ]
);

/// 8-byte v2 sub-granule header (`SiftKeySubMarksHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftKeySubMarksHdr {
    pub total_sub: u32,
    pub frame_rows: u16,
    /// `1 + leaf_idx` of primary time column, or `0` if absent.
    pub time_col: u16,
}

crate::impl_wire_codec!(
    SiftKeySubMarksHdr,
    size = 8,
    decode_msg = "the sub-granule key marks are shorter than their header",
    decode_detail = false,
    fields = [
        total_sub: u32 => 0,
        frame_rows: u16 => 4,
        time_col: u16 => 6,
    ]
);

#[inline]
const fn maxalign8(n: u64) -> u64 {
    (n + 7) & !7
}

#[inline]
pub const fn key_marks_base_size(ngranules: u32, key_bytes: u8, has_hi: bool) -> u64 {
    (SiftKeyMarksHdr::WIRE_SIZE as u64)
        + (ngranules as u64) * (key_bytes as u64) * (if has_hi { 2 } else { 1 })
}

#[inline]
pub const fn key_marks_sub_off_bytes(ngranules: u32) -> u64 {
    maxalign8(((ngranules as u64) + 1) * 4)
}

#[inline]
pub const fn key_marks_sub_stride(key_bytes: u8, time_col: u16) -> u32 {
    (key_bytes as u32) * 2 + if time_col > 0 { 16 } else { 0 }
}

/// Returns the v1 granule-mark portion charged against `SiftAuxBudget` (`sift_key_marks_aux_bytes`).
/// v2 sub-granule marks carry their own 10% cap and are excluded from the v1 aux budget.
pub fn key_marks_aux_bytes(buf: &[u8]) -> u64 {
    let len = buf.len() as u64;
    let Ok(hdr) = SiftKeyMarksHdr::decode(buf) else {
        return len;
    };
    if hdr.magic != SIFT_KEY_MARKS_MAGIC || (hdr.flags & SIFT_KEY_MARKS_SUBGRAN) == 0 {
        return len;
    }
    let has_hi = (hdr.flags & SIFT_KEY_MARKS_HAS_HI) != 0;
    len.min(key_marks_base_size(hdr.ngranules, hdr.key_bytes, has_hi))
}

/// Concatenates compatible `SEC_KEY_MARKS` sections (`sift_key_marks_concat`).
/// Preserves v2 sub-granule marks only when every input carries v2 with the same `time_col`.
pub fn concat_key_marks(blobs: &[&[u8]]) -> Result<Vec<u8>, SiftError> {
    if blobs.is_empty() {
        return Err(SiftError::InvalidParam {
            msg: "cannot concatenate empty key marks list".to_owned(),
        });
    }
    let first = SiftKeyMarksHdr::decode(blobs[0])?;
    let has_hi = (first.flags & SIFT_KEY_MARKS_HAS_HI) != 0;
    let mut exact = true;
    let mut all_sub = true;
    let mut sub_time_col = 0u16;
    let mut total_ng = 0u64;
    let mut total_sub = 0u64;
    let mut total_base = SiftKeyMarksHdr::WIRE_SIZE as u64;

    for (i, &blob) in blobs.iter().enumerate() {
        let h = SiftKeyMarksHdr::decode(blob)?;
        if h.magic != SIFT_KEY_MARKS_MAGIC
            || (h.version != SIFT_KEY_MARKS_VERSION && h.version != SIFT_KEY_MARKS_VERSION_V2)
            || h.nkey_cols != first.nkey_cols
            || h.key_bytes != first.key_bytes
            || ((h.flags & SIFT_KEY_MARKS_HAS_HI) != 0) != has_hi
        {
            return Err(SiftError::CorruptIndex {
                msg: "incompatible key marks sections in concat".to_owned(),
                detail: String::new(),
            });
        }
        let base_len = key_marks_base_size(h.ngranules, h.key_bytes, has_hi);
        let i_sub =
            h.version == SIFT_KEY_MARKS_VERSION_V2 && (h.flags & SIFT_KEY_MARKS_SUBGRAN) != 0;
        if !i_sub {
            if (blob.len() as u64) != base_len {
                return Err(SiftError::CorruptIndex {
                    msg: "truncated v1 key marks in concat".to_owned(),
                    detail: String::new(),
                });
            }
            all_sub = false;
        } else {
            let off_bytes = key_marks_sub_off_bytes(h.ngranules);
            if !has_hi
                || (blob.len() as u64)
                    < base_len + (SiftKeySubMarksHdr::WIRE_SIZE as u64) + off_bytes
            {
                return Err(SiftError::CorruptIndex {
                    msg: "truncated v2 key marks in concat".to_owned(),
                    detail: String::new(),
                });
            }
            let sh = SiftKeySubMarksHdr::decode(&blob[base_len as usize..])?;
            let stride = key_marks_sub_stride(h.key_bytes, sh.time_col);
            let expected = base_len
                + (SiftKeySubMarksHdr::WIRE_SIZE as u64)
                + off_bytes
                + u64::from(sh.total_sub) * u64::from(stride);
            if sh.frame_rows != SIFT_KEY_SUBGRAN_ROWS || (blob.len() as u64) != expected {
                return Err(SiftError::CorruptIndex {
                    msg: "malformed v2 key marks in concat".to_owned(),
                    detail: String::new(),
                });
            }
            if i == 0 {
                sub_time_col = sh.time_col;
            } else if sh.time_col != sub_time_col {
                all_sub = false;
            }
            total_sub += u64::from(sh.total_sub);
        }
        exact &= (h.flags & SIFT_KEY_MARKS_EXACT) != 0;
        total_ng += u64::from(h.ngranules);
        total_base += base_len - (SiftKeyMarksHdr::WIRE_SIZE as u64);
    }

    let ng = u32::try_from(total_ng).map_err(|_| SiftError::Limit {
        msg: "concatenated key marks granule count overflows u32".to_owned(),
        detail: String::new(),
        hint: "Reduce part count.".to_owned(),
    })?;
    if total_sub > u64::from(u32::MAX) {
        all_sub = false;
    }

    let sub_stride = if all_sub {
        key_marks_sub_stride(first.key_bytes, sub_time_col)
    } else {
        0
    };
    let sub_off_len = if all_sub {
        key_marks_sub_off_bytes(ng) as usize
    } else {
        0
    };
    let total = (total_base as usize)
        + if all_sub {
            SiftKeySubMarksHdr::WIRE_SIZE
                + sub_off_len
                + (total_sub as usize) * (sub_stride as usize)
        } else {
            0
        };

    let mut out = vec![0u8; total];
    let mut flags = 0u32;
    if has_hi {
        flags |= SIFT_KEY_MARKS_HAS_HI;
    }
    if exact {
        flags |= SIFT_KEY_MARKS_EXACT;
    }
    if all_sub {
        flags |= SIFT_KEY_MARKS_SUBGRAN;
    }
    let out_hdr = SiftKeyMarksHdr {
        magic: SIFT_KEY_MARKS_MAGIC,
        version: if all_sub {
            SIFT_KEY_MARKS_VERSION_V2
        } else {
            SIFT_KEY_MARKS_VERSION
        },
        nkey_cols: first.nkey_cols,
        key_bytes: first.key_bytes,
        ngranules: ng,
        flags,
    };
    out_hdr.encode(&mut out)?;

    let mut at = SiftKeyMarksHdr::WIRE_SIZE;
    for &blob in blobs {
        let h = SiftKeyMarksHdr::decode(blob)?;
        let gbytes = (key_marks_base_size(h.ngranules, h.key_bytes, has_hi) as usize)
            - SiftKeyMarksHdr::WIRE_SIZE;
        if gbytes > 0 {
            out[at..at + gbytes].copy_from_slice(
                &blob[SiftKeyMarksHdr::WIRE_SIZE..SiftKeyMarksHdr::WIRE_SIZE + gbytes],
            );
            at += gbytes;
        }
    }

    if all_sub {
        let sh = SiftKeySubMarksHdr {
            total_sub: total_sub as u32,
            frame_rows: SIFT_KEY_SUBGRAN_ROWS,
            time_col: sub_time_col,
        };
        sh.encode(&mut out[at..])?;
        let off_base = at + SiftKeySubMarksHdr::WIRE_SIZE;
        let sub_base = off_base + sub_off_len;
        let mut gbase = 0usize;
        let mut sbase = 0u32;
        for &blob in blobs {
            let h = SiftKeyMarksHdr::decode(blob)?;
            let iv1 = key_marks_base_size(h.ngranules, h.key_bytes, has_hi) as usize;
            let ioff_bytes = key_marks_sub_off_bytes(h.ngranules) as usize;
            let ish = SiftKeySubMarksHdr::decode(&blob[iv1..])?;
            let src_off_start = iv1 + SiftKeySubMarksHdr::WIRE_SIZE;
            let src_sub_start = src_off_start + ioff_bytes;
            for g in 0..(h.ngranules as usize) {
                let so = le::u32_at(blob, src_off_start + g * 4);
                le::put_u32_at(&mut out, off_base + (gbase + g) * 4, sbase + so);
            }
            if ish.total_sub > 0 {
                let slen = (ish.total_sub as usize) * (sub_stride as usize);
                let dst_start = sub_base + (sbase as usize) * (sub_stride as usize);
                out[dst_start..dst_start + slen]
                    .copy_from_slice(&blob[src_sub_start..src_sub_start + slen]);
            }
            gbase += h.ngranules as usize;
            sbase += ish.total_sub;
        }
        le::put_u32_at(&mut out, off_base + (ng as usize) * 4, sbase);
    }

    // Verify monotonicity across the concatenated output before returning.
    let mut dummy_spec = SiftKeySpec {
        ncols: first.nkey_cols,
        key_bytes: first.key_bytes,
        cols: [SiftKeyCol::default(); SIFT_KEY_COLS_MAX],
    };
    for i in 0..usize::from(first.nkey_cols) {
        dummy_spec.cols[i].kind = SiftKeyKind::Int8 as u8;
    }
    KeyMarks::verify(&out, &dummy_spec, ng)?;
    Ok(out)
}
