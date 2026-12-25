//! `SEC_KEY_MARKS` wire headers, `KeyMarksBuilder`, `aux_bytes`, and `concat_key_marks`.

use sift_host::SiftError;

use crate::key_marks::enc::{
    SIFT_KEY_COLS_MAX, SIFT_KEY_MARKS_EXACT, SIFT_KEY_MARKS_HAS_HI, SIFT_KEY_MARKS_MAGIC,
    SIFT_KEY_MARKS_SUBGRAN, SIFT_KEY_MARKS_VERSION, SIFT_KEY_MARKS_VERSION_V2,
    SIFT_KEY_SUBGRAN_ROWS, SiftKeyCol, SiftKeyKind, SiftKeySpec, SiftKeyVal, encode_key_tuple,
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

/// Builder for `SEC_KEY_MARKS` v1 and Format 2.5 v2 (`SiftKeyMarksBuilder`).
#[derive(Clone, Debug)]
pub struct KeyMarksBuilder {
    spec: SiftKeySpec,
    has_hi: bool,
    exact: bool,
    ngranules: u32,
    bytes: Vec<u8>,
    has_sub: bool,
    sub_time_col: u16,
    sub_stride: u32,
    nsub: u32,
    sub_off: Vec<u32>,
    sub_bytes: Vec<u8>,
}

impl KeyMarksBuilder {
    pub fn new(spec: SiftKeySpec, has_hi: bool) -> Result<Self, SiftError> {
        if !spec.is_valid() {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "invalid key marks spec: ncols={} key_bytes={}",
                    spec.ncols, spec.key_bytes
                ),
            });
        }
        Ok(Self {
            spec,
            has_hi,
            exact: true,
            ngranules: 0,
            bytes: Vec::new(),
            has_sub: false,
            sub_time_col: 0,
            sub_stride: 0,
            nsub: 0,
            sub_off: vec![0],
            sub_bytes: Vec::new(),
        })
    }

    /// Enables Format 2.5 v2 256-row sub-granule marks (`sift_key_marks_enable_subgran`).
    /// Requires `has_hi == true`. `time_col` is `1 + leaf_idx` or `0` for no time bounds.
    pub fn enable_subgran(&mut self, time_col: u16) {
        if !self.has_hi {
            return;
        }
        self.has_sub = true;
        self.sub_time_col = time_col;
        self.sub_stride = key_marks_sub_stride(self.spec.key_bytes, time_col);
    }

    /// Drops v2 sub-granule marks if their encoded size exceeds `max_sub_bytes`
    /// (`sift_key_marks_cap_subgran`).
    pub fn cap_subgran(&mut self, max_sub_bytes: u64) {
        if !self.has_sub {
            return;
        }
        let sub_bytes = (SiftKeySubMarksHdr::WIRE_SIZE as u64)
            + key_marks_sub_off_bytes(self.ngranules)
            + u64::from(self.nsub) * u64::from(self.sub_stride);
        if sub_bytes > max_sub_bytes {
            self.has_sub = false;
        }
    }

    /// Applies the Format 2.5 10% sub-granule size cap relative to `part_bytes`.
    pub fn cap_subgran_10pct(&mut self, part_bytes: u64) {
        self.cap_subgran(part_bytes / 10);
    }

    /// Appends one 256-row sub-granule mark (`sift_key_marks_add_sub`).
    pub fn add_sub(
        &mut self,
        first: &[SiftKeyVal<'_>],
        last: &[SiftKeyVal<'_>],
        time_min: i64,
        time_max: i64,
    ) -> Result<(), SiftError> {
        if !self.has_sub {
            return Ok(());
        }
        let kb = usize::from(self.spec.key_bytes);
        let start = self.sub_bytes.len();
        self.sub_bytes.resize(start + (self.sub_stride as usize), 0);
        let (_, cut_lo) =
            encode_key_tuple(&self.spec, first, &mut self.sub_bytes[start..start + kb])?;
        let (_, cut_hi) = encode_key_tuple(
            &self.spec,
            last,
            &mut self.sub_bytes[start + kb..start + kb * 2],
        )?;
        if self.sub_time_col > 0 {
            le::put_i64_at(&mut self.sub_bytes, start + kb * 2, time_min);
            le::put_i64_at(&mut self.sub_bytes, start + kb * 2 + 8, time_max);
        }
        self.exact &= !(cut_lo || cut_hi);
        self.nsub = self.nsub.checked_add(1).ok_or_else(|| SiftError::Limit {
            msg: "sub-granule mark count overflow".to_owned(),
            detail: String::new(),
            hint: "Use smaller parts.".to_owned(),
        })?;
        Ok(())
    }

    /// Appends one pre-encoded 256-row sub-granule mark.
    pub fn add_sub_raw(
        &mut self,
        first_key: &[u8],
        last_key: &[u8],
        time_min: i64,
        time_max: i64,
        cut: bool,
    ) -> Result<(), SiftError> {
        if !self.has_sub {
            return Ok(());
        }
        let kb = usize::from(self.spec.key_bytes);
        if first_key.len() != kb || last_key.len() != kb {
            return Err(SiftError::InvalidParam {
                msg: format!("raw sub-granule key must be {kb} bytes"),
            });
        }
        let start = self.sub_bytes.len();
        self.sub_bytes.resize(start + (self.sub_stride as usize), 0);
        self.sub_bytes[start..start + kb].copy_from_slice(first_key);
        self.sub_bytes[start + kb..start + kb * 2].copy_from_slice(last_key);
        if self.sub_time_col > 0 {
            le::put_i64_at(&mut self.sub_bytes, start + kb * 2, time_min);
            le::put_i64_at(&mut self.sub_bytes, start + kb * 2 + 8, time_max);
        }
        self.exact &= !cut;
        self.nsub += 1;
        Ok(())
    }

    /// Appends one granule's `(first, last)` mark (`sift_key_marks_add`).
    pub fn add(
        &mut self,
        first: &[SiftKeyVal<'_>],
        last: Option<&[SiftKeyVal<'_>]>,
    ) -> Result<(), SiftError> {
        let kb = usize::from(self.spec.key_bytes);
        let stride = kb * if self.has_hi { 2 } else { 1 };
        let start = self.bytes.len();
        self.bytes.resize(start + stride, 0);
        let (_, cut_lo) = encode_key_tuple(&self.spec, first, &mut self.bytes[start..start + kb])?;
        let mut cut = cut_lo;
        if self.has_hi {
            let last_vals = last.ok_or_else(|| SiftError::InvalidParam {
                msg: "has_hi key marks require last tuple".to_owned(),
            })?;
            let (_, cut_hi) = encode_key_tuple(
                &self.spec,
                last_vals,
                &mut self.bytes[start + kb..start + stride],
            )?;
            cut |= cut_hi;
        }
        self.exact &= !cut;
        self.ngranules += 1;
        if self.has_sub {
            self.sub_off.push(self.nsub);
        }
        Ok(())
    }

    /// Appends one granule's pre-encoded `(first, last)` mark bytes.
    pub fn add_raw(
        &mut self,
        first_key: &[u8],
        last_key: Option<&[u8]>,
        cut: bool,
    ) -> Result<(), SiftError> {
        let kb = usize::from(self.spec.key_bytes);
        if first_key.len() != kb {
            return Err(SiftError::InvalidParam {
                msg: format!("raw granule first key must be {kb} bytes"),
            });
        }
        self.bytes.extend_from_slice(first_key);
        if self.has_hi {
            let hi = last_key.ok_or_else(|| SiftError::InvalidParam {
                msg: "has_hi key marks require last key".to_owned(),
            })?;
            if hi.len() != kb {
                return Err(SiftError::InvalidParam {
                    msg: format!("raw granule last key must be {kb} bytes"),
                });
            }
            self.bytes.extend_from_slice(hi);
        }
        self.exact &= !cut;
        self.ngranules += 1;
        if self.has_sub {
            self.sub_off.push(self.nsub);
        }
        Ok(())
    }

    /// Finishes and serializes `SEC_KEY_MARKS` v1 or v2 (`sift_key_marks_finish`).
    pub fn finish(self) -> Result<Vec<u8>, SiftError> {
        let body = self.bytes.len();
        let emit_sub = self.has_sub && self.has_hi && self.nsub > 0;
        let sub_off_len = if emit_sub {
            key_marks_sub_off_bytes(self.ngranules) as usize
        } else {
            0
        };
        let sub_body_len = if emit_sub { self.sub_bytes.len() } else { 0 };
        let total = SiftKeyMarksHdr::WIRE_SIZE
            + body
            + if emit_sub {
                SiftKeySubMarksHdr::WIRE_SIZE + sub_off_len + sub_body_len
            } else {
                0
            };

        let mut flags = 0u32;
        if self.has_hi {
            flags |= SIFT_KEY_MARKS_HAS_HI;
        }
        if self.exact {
            flags |= SIFT_KEY_MARKS_EXACT;
        }
        if emit_sub {
            flags |= SIFT_KEY_MARKS_SUBGRAN;
        }
        let hdr = SiftKeyMarksHdr {
            magic: SIFT_KEY_MARKS_MAGIC,
            version: if emit_sub {
                SIFT_KEY_MARKS_VERSION_V2
            } else {
                SIFT_KEY_MARKS_VERSION
            },
            nkey_cols: self.spec.ncols,
            key_bytes: self.spec.key_bytes,
            ngranules: self.ngranules,
            flags,
        };

        let mut out = vec![0u8; total];
        hdr.encode(&mut out)?;
        if body > 0 {
            out[SiftKeyMarksHdr::WIRE_SIZE..SiftKeyMarksHdr::WIRE_SIZE + body]
                .copy_from_slice(&self.bytes);
        }
        if emit_sub {
            let mut at = SiftKeyMarksHdr::WIRE_SIZE + body;
            let sh = SiftKeySubMarksHdr {
                total_sub: self.nsub,
                frame_rows: SIFT_KEY_SUBGRAN_ROWS,
                time_col: self.sub_time_col,
            };
            sh.encode(&mut out[at..])?;
            at += SiftKeySubMarksHdr::WIRE_SIZE;
            for (i, &off) in self.sub_off.iter().enumerate() {
                le::put_u32_at(&mut out, at + i * 4, off);
            }
            at += sub_off_len;
            out[at..at + sub_body_len].copy_from_slice(&self.sub_bytes);
        }
        Ok(out)
    }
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
