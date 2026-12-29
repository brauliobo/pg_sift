//! `SEC_KEY_MARKS` ver 1/2 zero-copy reader, verifier, and 256-row frame-mask pruning.

use sift_host::SiftError;

use crate::key_marks::builder::{
    SiftKeyMarksHdr, SiftKeySubMarksHdr, key_marks_base_size, key_marks_sub_off_bytes,
    key_marks_sub_stride,
};
use crate::key_marks::enc::{
    SIFT_KEY_MARKS_EXACT, SIFT_KEY_MARKS_HAS_HI, SIFT_KEY_MARKS_MAGIC, SIFT_KEY_MARKS_SUBGRAN,
    SIFT_KEY_MARKS_VERSION, SIFT_KEY_MARKS_VERSION_V2, SIFT_KEY_SUBGRAN_ROWS, SiftKeySpec,
};
use crate::le;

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
            return Err(
                SiftError::corrupt_index("the key marks have another magic or version")
                    .with_detail(format!("magic=0x{:08x} version={}", hdr.magic, hdr.version)),
            );
        }
        let base_allowed = SIFT_KEY_MARKS_HAS_HI | SIFT_KEY_MARKS_EXACT;
        let v2_allowed = base_allowed | SIFT_KEY_MARKS_SUBGRAN;
        if (hdr.version == SIFT_KEY_MARKS_VERSION && (hdr.flags & !base_allowed) != 0)
            || (hdr.version == SIFT_KEY_MARKS_VERSION_V2 && (hdr.flags & !v2_allowed) != 0)
        {
            return Err(SiftError::corrupt_index(
                "the key marks have flags this build does not know",
            )
            .with_detail(format!("version={} flags=0x{:x}", hdr.version, hdr.flags)));
        }
        if hdr.nkey_cols != spec.ncols || hdr.key_bytes != spec.key_bytes || !spec.is_valid() {
            return Err(SiftError::corrupt_index(
                "the key marks are of another key than the index's",
            ));
        }
        if hdr.ngranules != expected_ngranules {
            return Err(SiftError::corrupt_index(
                "the key marks are for another number of granules than the part has".to_owned(),
            )
            .with_detail(format!(
                "found {}, expected {}",
                hdr.ngranules, expected_ngranules
            )));
        }
        let has_hi = (hdr.flags & SIFT_KEY_MARKS_HAS_HI) != 0;
        let has_sub =
            hdr.version == SIFT_KEY_MARKS_VERSION_V2 && (hdr.flags & SIFT_KEY_MARKS_SUBGRAN) != 0;
        let base_len = key_marks_base_size(hdr.ngranules, hdr.key_bytes, has_hi);
        let len_u64 = blob.len() as u64;

        if !has_sub {
            if len_u64 != base_len {
                return Err(SiftError::corrupt_index(
                    "the key marks are not the size their header says",
                )
                .with_detail(format!("len={len_u64}, expected {base_len}")));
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
            return Err(SiftError::corrupt_index(
                "sub-granule key marks require high bounds",
            ));
        }
        let off_bytes = key_marks_sub_off_bytes(hdr.ngranules);
        let min_v2 = base_len + (SiftKeySubMarksHdr::WIRE_SIZE as u64) + off_bytes;
        if len_u64 < min_v2 {
            return Err(SiftError::corrupt_index(
                "the sub-granule key marks are shorter than their header",
            ));
        }
        let sh = SiftKeySubMarksHdr::decode(&blob[base_len as usize..])?;
        if sh.frame_rows != SIFT_KEY_SUBGRAN_ROWS {
            return Err(SiftError::corrupt_index(
                "the sub-granule key marks have an unsupported frame size",
            )
            .with_detail(format!("frame_rows={}", sh.frame_rows)));
        }
        let stride = key_marks_sub_stride(hdr.key_bytes, sh.time_col);
        let expected_v2 = min_v2
            .checked_add(u64::from(sh.total_sub) * u64::from(stride))
            .ok_or_else(|| SiftError::corrupt_index("sub-granule key marks size overflow"))?;
        if len_u64 != expected_v2 {
            return Err(SiftError::corrupt_index(
                "the sub-granule key marks are not the size their header says",
            )
            .with_detail(format!("len={len_u64}, expected {expected_v2}")));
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
                return Err(SiftError::corrupt_index(
                    "the sub-granule mark offsets do not ascend from 0 to total",
                )
                .with_detail(format!("g={g} off={o} prev={prev} total={}", sh.total_sub)));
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
                return Err(
                    SiftError::corrupt_index("a granule's first key is above its last")
                        .with_detail(format!("granule {g}")),
                );
            }
            if g + 1 < self.ngranules {
                let top = hi.unwrap_or(lo);
                if top > self.lo(g + 1) {
                    return Err(SiftError::corrupt_index(
                        "a granule's last key is above the next one's first",
                    )
                    .with_detail(format!("granule {g}")));
                }
            }
            if self.has_sub {
                let nf = self.sub_count(g);
                for f in 0..nf {
                    let slo = self.sub_lo(g, f);
                    let shi = self.sub_hi(g, f);
                    if slo > shi {
                        return Err(SiftError::corrupt_index(
                            "a sub-granule's first key is above its last",
                        )
                        .with_detail(format!("granule {g} frame {f}")));
                    }
                    if f == 0 && slo != lo {
                        return Err(SiftError::corrupt_index(
                            "a granule's first sub-granule key does not match its first key"
                                .to_owned(),
                        )
                        .with_detail(format!("granule {g}")));
                    }
                    if f + 1 == nf
                        && let Some(hi_bytes) = hi
                        && shi != hi_bytes
                    {
                        return Err(SiftError::corrupt_index(
                            "a granule's last sub-granule key does not match its last key"
                                .to_owned(),
                        )
                        .with_detail(format!("granule {g}")));
                    }
                    if f + 1 < nf && shi > self.sub_lo(g, f + 1) {
                        return Err(SiftError::corrupt_index(
                            "a sub-granule's last key is above the next sub-granule's first"
                                .to_owned(),
                        )
                        .with_detail(format!("granule {g} frame {f}")));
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
    pub(crate) fn lo(&self, g: u32) -> &'a [u8] {
        let kb = usize::from(self.key_bytes);
        let stride = kb * if self.has_hi { 2 } else { 1 };
        let start = (g as usize) * stride;
        &self.base[start..start + kb]
    }

    #[inline]
    pub(crate) fn hi(&self, g: u32) -> Option<&'a [u8]> {
        if !self.has_hi {
            return None;
        }
        let kb = usize::from(self.key_bytes);
        let start = (g as usize) * kb * 2 + kb;
        Some(&self.base[start..start + kb])
    }

    #[inline]
    pub(crate) fn sub_off(&self, g: u32) -> u32 {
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

    /// Returns the `[time_min, time_max]` bounds for sub-granule frame `f` of
    /// granule `g`, or `None` when `sub_time_col == 0` or `f` is out of range.
    /// An all-NULL frame stores `time_min > time_max` (`i64::MAX`, `i64::MIN`).
    #[inline]
    pub fn sub_time_bounds(&self, g: u32, f: u32) -> Option<(i64, i64)> {
        if !self.has_sub || self.sub_time_col == 0 || f >= self.sub_count(g) {
            return None;
        }
        let kb = usize::from(self.key_bytes);
        let start = ((self.sub_off(g) + f) as usize) * (self.sub_stride as usize) + kb * 2;
        Some((
            le::i64_at(self.sub_base, start),
            le::i64_at(self.sub_base, start + 8),
        ))
    }

    /// Computes a 256-row frame bitmask for granule `g` into `out` (1 bit per
    /// frame). Returns `Some((nframes, live_frames))` when v2 sub-granule marks
    /// are available for `g`, or `None` otherwise.
    pub fn sub_frame_mask<F>(
        &self,
        g: u32,
        time_windows: Option<&[(i64, i64)]>,
        mut key_ok: F,
        out: &mut [u64],
    ) -> Option<(u32, u32)>
    where
        F: FnMut(&[u8], &[u8]) -> bool,
    {
        if !self.has_sub || self.sub_frame_rows != SIFT_KEY_SUBGRAN_ROWS || g >= self.ngranules {
            return None;
        }
        let nf = self.sub_count(g);
        let nw = (nf as usize).div_ceil(64);
        if nf == 0 || out.len() < nw {
            return None;
        }
        out[..nw].fill(0);
        let mut live = 0u32;
        for f in 0..nf {
            if !key_ok(self.sub_lo(g, f), self.sub_hi(g, f)) {
                continue;
            }
            if let Some(wins) = time_windows
                && let Some((tmin, tmax)) = self.sub_time_bounds(g, f)
                && !sub_time_overlaps(tmin, tmax, wins)
            {
                continue;
            }
            out[(f >> 6) as usize] |= 1u64 << (f & 63);
            live += 1;
        }
        Some((nf, live))
    }
}

/// Returns `true` iff a frame's `[tmin, tmax]` time bounds contain at least one
/// non-NULL value overlapping any `(lo, hi)` window in `windows`.
#[inline]
pub fn sub_time_overlaps(tmin: i64, tmax: i64, windows: &[(i64, i64)]) -> bool {
    tmin <= tmax && windows.iter().any(|&(lo, hi)| tmin <= hi && tmax >= lo)
}
