//! `SEC_KEY_MARKS` ver 1/2 zero-copy reader, verifier, and 256-row frame-mask pruning.

use core::cmp::Ordering;

use sift_host::SiftError;

use crate::key_marks::builder::{
    SiftKeyMarksHdr, SiftKeySubMarksHdr, key_marks_base_size, key_marks_sub_off_bytes,
    key_marks_sub_stride,
};
use crate::key_marks::enc::{
    SIFT_KEY_BYTES_MAX, SIFT_KEY_MARKS_EXACT, SIFT_KEY_MARKS_HAS_HI, SIFT_KEY_MARKS_MAGIC,
    SIFT_KEY_MARKS_SUBGRAN, SIFT_KEY_MARKS_VERSION, SIFT_KEY_MARKS_VERSION_V2,
    SIFT_KEY_SUBGRAN_ROWS, SiftKeySpec,
};
use crate::le;

/// Key range `[lo, hi)` in encoded mark-byte space mirroring `SiftMarkRange`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftMarkRange {
    pub lo: [u8; SIFT_KEY_BYTES_MAX as usize],
    pub hi: [u8; SIFT_KEY_BYTES_MAX as usize],
    pub has_lo: bool,
    pub has_hi: bool,
    pub hi_exact: bool,
}

impl Default for SiftMarkRange {
    fn default() -> Self {
        Self {
            lo: [0u8; SIFT_KEY_BYTES_MAX as usize],
            hi: [0u8; SIFT_KEY_BYTES_MAX as usize],
            has_lo: false,
            has_hi: false,
            hi_exact: false,
        }
    }
}

fn range_ends_before(r: &SiftMarkRange, lo: &[u8]) -> bool {
    if !r.has_hi {
        return false;
    }
    match r.hi[..lo.len()].cmp(lo) {
        Ordering::Less => true,
        Ordering::Equal => r.hi_exact,
        Ordering::Greater => false,
    }
}

/// Returns `true` if any sorted range in `ranges` overlaps `[lo, hi]` (`sift_key_plan_overlaps`).
pub fn mark_ranges_overlap(ranges: &[SiftMarkRange], lo: &[u8], hi: &[u8]) -> bool {
    if ranges.is_empty() {
        return false;
    }
    let idx = ranges.partition_point(|r| range_ends_before(r, lo));
    let Some(r) = ranges.get(idx) else {
        return false;
    };
    !r.has_lo || r.lo[..hi.len()] <= *hi
}

/// Zero-copy reader over a validated `SEC_KEY_MARKS` v1 or v2 section (`SiftKeyMarks`).
#[derive(Copy, Clone, Debug)]
pub struct KeyMarks<'a> {
    base: &'a [u8],
    ngranules: u32,
    nkey: u8,
    key_bytes: u8,
    has_hi: bool,
    exact: bool,
    has_sub: bool,
    sub_frame_rows: u16,
    sub_time_col: u16,
    total_sub: u32,
    sub_stride: u32,
    sub_off_bytes: &'a [u8],
    sub_base: &'a [u8],
}

impl<'a> KeyMarks<'a> {
    /// Opens and validates the structure of `SEC_KEY_MARKS` (`sift_key_marks_open`).
    pub fn open(
        blob: &'a [u8],
        spec: &SiftKeySpec,
        expected_ngranules: u32,
    ) -> Result<Self, SiftError> {
        let hdr = SiftKeyMarksHdr::decode(blob)?;
        if hdr.magic != SIFT_KEY_MARKS_MAGIC
            || (hdr.version != SIFT_KEY_MARKS_VERSION && hdr.version != SIFT_KEY_MARKS_VERSION_V2)
        {
            return Err(SiftError::CorruptIndex {
                msg: "the key marks have another magic or version".to_owned(),
                detail: format!("magic=0x{:08x} version={}", hdr.magic, hdr.version),
            });
        }
        let base_allowed = SIFT_KEY_MARKS_HAS_HI | SIFT_KEY_MARKS_EXACT;
        let v2_allowed = base_allowed | SIFT_KEY_MARKS_SUBGRAN;
        if (hdr.version == SIFT_KEY_MARKS_VERSION && (hdr.flags & !base_allowed) != 0)
            || (hdr.version == SIFT_KEY_MARKS_VERSION_V2 && (hdr.flags & !v2_allowed) != 0)
        {
            return Err(SiftError::CorruptIndex {
                msg: "the key marks have flags this build does not know".to_owned(),
                detail: format!("version={} flags=0x{:x}", hdr.version, hdr.flags),
            });
        }
        if hdr.nkey_cols != spec.ncols || hdr.key_bytes != spec.key_bytes || !spec.is_valid() {
            return Err(SiftError::CorruptIndex {
                msg: "the key marks are of another key than the index's".to_owned(),
                detail: String::new(),
            });
        }
        if hdr.ngranules != expected_ngranules {
            return Err(SiftError::CorruptIndex {
                msg: "the key marks are for another number of granules than the part has"
                    .to_owned(),
                detail: format!("found {}, expected {}", hdr.ngranules, expected_ngranules),
            });
        }
        let has_hi = (hdr.flags & SIFT_KEY_MARKS_HAS_HI) != 0;
        let has_sub =
            hdr.version == SIFT_KEY_MARKS_VERSION_V2 && (hdr.flags & SIFT_KEY_MARKS_SUBGRAN) != 0;
        let base_len = key_marks_base_size(hdr.ngranules, hdr.key_bytes, has_hi);
        let len_u64 = blob.len() as u64;

        if !has_sub {
            if len_u64 != base_len {
                return Err(SiftError::CorruptIndex {
                    msg: "the key marks are not the size their header says".to_owned(),
                    detail: format!("len={len_u64}, expected {base_len}"),
                });
            }
            return Ok(Self {
                base: &blob[SiftKeyMarksHdr::WIRE_SIZE..base_len as usize],
                ngranules: hdr.ngranules,
                nkey: hdr.nkey_cols,
                key_bytes: hdr.key_bytes,
                has_hi,
                exact: (hdr.flags & SIFT_KEY_MARKS_EXACT) != 0,
                has_sub: false,
                sub_frame_rows: 0,
                sub_time_col: 0,
                total_sub: 0,
                sub_stride: 0,
                sub_off_bytes: &[],
                sub_base: &[],
            });
        }

        if !has_hi {
            return Err(SiftError::CorruptIndex {
                msg: "sub-granule key marks require high bounds".to_owned(),
                detail: String::new(),
            });
        }
        let off_bytes = key_marks_sub_off_bytes(hdr.ngranules);
        let min_v2 = base_len + (SiftKeySubMarksHdr::WIRE_SIZE as u64) + off_bytes;
        if len_u64 < min_v2 {
            return Err(SiftError::CorruptIndex {
                msg: "the sub-granule key marks are shorter than their header".to_owned(),
                detail: String::new(),
            });
        }
        let sh = SiftKeySubMarksHdr::decode(&blob[base_len as usize..])?;
        if sh.frame_rows != SIFT_KEY_SUBGRAN_ROWS {
            return Err(SiftError::CorruptIndex {
                msg: "the sub-granule key marks have an unsupported frame size".to_owned(),
                detail: format!("frame_rows={}", sh.frame_rows),
            });
        }
        let stride = key_marks_sub_stride(hdr.key_bytes, sh.time_col);
        let expected_v2 = min_v2
            .checked_add(u64::from(sh.total_sub) * u64::from(stride))
            .ok_or_else(|| SiftError::CorruptIndex {
                msg: "sub-granule key marks size overflow".to_owned(),
                detail: String::new(),
            })?;
        if len_u64 != expected_v2 {
            return Err(SiftError::CorruptIndex {
                msg: "the sub-granule key marks are not the size their header says".to_owned(),
                detail: format!("len={len_u64}, expected {expected_v2}"),
            });
        }

        let off_start = (base_len as usize) + SiftKeySubMarksHdr::WIRE_SIZE;
        let sub_off_slice = &blob[off_start..off_start + (off_bytes as usize)];
        let n_offs = (hdr.ngranules as usize) + 1;
        let mut prev = 0u32;
        for g in 0..n_offs {
            let o = le::u32_at(sub_off_slice, g * 4);
            if o < prev
                || o > sh.total_sub
                || (g == 0 && o != 0)
                || (g == hdr.ngranules as usize && o != sh.total_sub)
            {
                return Err(SiftError::CorruptIndex {
                    msg: "the sub-granule mark offsets do not ascend from 0 to total".to_owned(),
                    detail: format!("g={g} off={o} prev={prev} total={}", sh.total_sub),
                });
            }
            prev = o;
        }

        Ok(Self {
            base: &blob[SiftKeyMarksHdr::WIRE_SIZE..base_len as usize],
            ngranules: hdr.ngranules,
            nkey: hdr.nkey_cols,
            key_bytes: hdr.key_bytes,
            has_hi,
            exact: (hdr.flags & SIFT_KEY_MARKS_EXACT) != 0,
            has_sub: true,
            sub_frame_rows: sh.frame_rows,
            sub_time_col: sh.time_col,
            total_sub: sh.total_sub,
            sub_stride: stride,
            sub_off_bytes: sub_off_slice,
            sub_base: &blob[min_v2 as usize..],
        })
    }

    /// Checks monotonicity of granule marks and v2 sub-granule marks (`sift_key_marks_check`).
    pub fn check(&self) -> Result<(), SiftError> {
        for g in 0..self.ngranules {
            let lo = self.lo(g);
            let hi = self.hi(g);
            if let Some(hi_bytes) = hi
                && lo > hi_bytes
            {
                return Err(SiftError::CorruptIndex {
                    msg: "a granule's first key is above its last".to_owned(),
                    detail: format!("granule {g}"),
                });
            }
            if g + 1 < self.ngranules {
                let top = hi.unwrap_or(lo);
                if top > self.lo(g + 1) {
                    return Err(SiftError::CorruptIndex {
                        msg: "a granule's last key is above the next one's first".to_owned(),
                        detail: format!("granule {g}"),
                    });
                }
            }
            if self.has_sub {
                let nf = self.sub_count(g);
                for f in 0..nf {
                    let slo = self.sub_lo(g, f);
                    let shi = self.sub_hi(g, f);
                    if slo > shi {
                        return Err(SiftError::CorruptIndex {
                            msg: "a sub-granule's first key is above its last".to_owned(),
                            detail: format!("granule {g} frame {f}"),
                        });
                    }
                    if f == 0 && slo != lo {
                        return Err(SiftError::CorruptIndex {
                            msg: "a granule's first sub-granule key does not match its first key"
                                .to_owned(),
                            detail: format!("granule {g}"),
                        });
                    }
                    if f + 1 == nf
                        && let Some(hi_bytes) = hi
                        && shi != hi_bytes
                    {
                        return Err(SiftError::CorruptIndex {
                            msg: "a granule's last sub-granule key does not match its last key"
                                .to_owned(),
                            detail: format!("granule {g}"),
                        });
                    }
                    if f + 1 < nf && shi > self.sub_lo(g, f + 1) {
                        return Err(SiftError::CorruptIndex {
                            msg: "a sub-granule's last key is above the next sub-granule's first"
                                .to_owned(),
                            detail: format!("granule {g} frame {f}"),
                        });
                    }
                }
            }
        }
        Ok(())
    }

    /// Full open + monotonicity check (`sift_key_marks_verify`).
    pub fn verify(
        blob: &'a [u8],
        spec: &SiftKeySpec,
        expected_ngranules: u32,
    ) -> Result<Self, SiftError> {
        let km = Self::open(blob, spec, expected_ngranules)?;
        km.check()?;
        Ok(km)
    }

    #[inline]
    pub const fn ngranules(&self) -> u32 {
        self.ngranules
    }

    #[inline]
    pub const fn nkey(&self) -> u8 {
        self.nkey
    }

    #[inline]
    pub const fn key_bytes(&self) -> u8 {
        self.key_bytes
    }

    #[inline]
    pub const fn has_hi(&self) -> bool {
        self.has_hi
    }

    #[inline]
    pub const fn is_exact(&self) -> bool {
        self.exact
    }

    #[inline]
    pub const fn has_sub(&self) -> bool {
        self.has_sub
    }

    #[inline]
    pub const fn sub_frame_rows(&self) -> u16 {
        self.sub_frame_rows
    }

    #[inline]
    pub const fn sub_time_col(&self) -> u16 {
        self.sub_time_col
    }

    #[inline]
    pub const fn total_sub(&self) -> u32 {
        self.total_sub
    }

    #[inline]
    pub fn lo(&self, g: u32) -> &'a [u8] {
        let kb = usize::from(self.key_bytes);
        let stride = kb * if self.has_hi { 2 } else { 1 };
        let start = (g as usize) * stride;
        &self.base[start..start + kb]
    }

    #[inline]
    pub fn hi(&self, g: u32) -> Option<&'a [u8]> {
        if !self.has_hi {
            return None;
        }
        let kb = usize::from(self.key_bytes);
        let start = (g as usize) * kb * 2 + kb;
        Some(&self.base[start..start + kb])
    }

    #[inline]
    pub fn sub_off(&self, g: u32) -> u32 {
        le::u32_at(self.sub_off_bytes, (g as usize) * 4)
    }

    #[inline]
    pub fn sub_count(&self, g: u32) -> u32 {
        if !self.has_sub || g >= self.ngranules {
            return 0;
        }
        self.sub_off(g + 1) - self.sub_off(g)
    }

    #[inline]
    pub fn sub_lo(&self, g: u32, f: u32) -> &'a [u8] {
        let kb = usize::from(self.key_bytes);
        let start = ((self.sub_off(g) + f) as usize) * (self.sub_stride as usize);
        &self.sub_base[start..start + kb]
    }

    #[inline]
    pub fn sub_hi(&self, g: u32, f: u32) -> &'a [u8] {
        let kb = usize::from(self.key_bytes);
        let start = ((self.sub_off(g) + f) as usize) * (self.sub_stride as usize) + kb;
        &self.sub_base[start..start + kb]
    }

    #[inline]
    pub fn sub_time(&self, g: u32, f: u32) -> Option<(i64, i64)> {
        if !self.has_sub || self.sub_time_col == 0 {
            return None;
        }
        let kb = usize::from(self.key_bytes);
        let start = ((self.sub_off(g) + f) as usize) * (self.sub_stride as usize) + kb * 2;
        Some((
            le::i64_at(self.sub_base, start),
            le::i64_at(self.sub_base, start + 8),
        ))
    }

    /// Prunes 256-row frames in `active_bits` for granule `g` using v2 sub-granule
    /// key marks and optional time window `[time_lo, time_hi]`, matching
    /// `sift_f2_scan_stride_mask` in `src/col/f2/scan/stride.c`.
    ///
    /// Each 256-row frame occupies 4 consecutive `u64` words in `active_bits`.
    /// Returns the number of frames whose active bits were cleared.
    pub fn prune_granule_frames(
        &self,
        g: u32,
        nrows: u32,
        key_ranges: Option<&[SiftMarkRange]>,
        time_window: Option<(i64, i64)>,
        active_bits: &mut [u64],
    ) -> u32 {
        if !self.has_sub || g >= self.ngranules || (key_ranges.is_none() && time_window.is_none()) {
            return 0;
        }
        let nf = self.sub_count(g);
        let expected_nf = nrows.div_ceil(u32::from(SIFT_KEY_SUBGRAN_ROWS));
        if nf != expected_nf {
            return 0;
        }
        let words_per_frame = usize::from(SIFT_KEY_SUBGRAN_ROWS) / 64; // 4
        if active_bits.len() < (nf as usize) * words_per_frame {
            return 0;
        }
        let mut pruned = 0u32;
        for f in 0..nf {
            let mut keep = true;
            if let Some(ranges) = key_ranges
                && !mark_ranges_overlap(ranges, self.sub_lo(g, f), self.sub_hi(g, f))
            {
                keep = false;
            }
            if keep
                && let Some((wlo, whi)) = time_window
                && let Some((tmin, tmax)) = self.sub_time(g, f)
                && (tmin > tmax || tmax < wlo || tmin > whi)
            {
                keep = false;
            }
            if !keep {
                let wstart = (f as usize) * words_per_frame;
                let words = &mut active_bits[wstart..wstart + words_per_frame];
                if words.iter().any(|&w| w != 0) {
                    pruned += 1;
                }
                words.fill(0);
            }
        }
        pruned
    }
}
