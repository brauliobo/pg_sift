//! Format 2.5 `SEC_TIME_DAYMASK` (`0x0223`, `"DMSK"` v1) writer, reader, verifier,
//! concatenator, and O(1) granule range tester matching `src/col/f2/daymask.{h,c}`.

use sift_host::SiftError;

use crate::le;

pub const SIFT_DAYMASK_MAGIC: u32 = 0x444D_534B; // "DMSK"
pub const SIFT_DAYMASK_VERSION: u16 = 1;
/// Values are microseconds (`TIMESTAMP`/`TIMESTAMPTZ`), else PostgreSQL `DateADT` days (`DATE`).
pub const SIFT_DAYMASK_FLAG_USEC: u32 = 1;
/// Max `(max_day - min_day + 1)` represented as a bitset.
pub(crate) const SIFT_DAYMASK_SPAN_CAP: u32 = 4096;
/// Max distinct days stored as sorted `u16` offsets.
pub(crate) const SIFT_DAYMASK_SPARSE_CAP: usize = 32;
/// Microseconds per 24-hour calendar day.
pub(crate) const DAYMASK_USECS_PER_DAY: i64 = 86_400_000_000;

/// Per-granule storage mode mirroring `enum SiftDaymaskMode`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SiftDaymaskMode {
    /// All NULL in granule (0 payload bytes).
    Empty = 0,
    /// `span < 64`: 64-bit mask stored inline in `SiftDaymaskGran.data`.
    Inline = 1,
    /// `<= 32` distinct days: sorted `u16` offsets from `base_day` in payload.
    Sparse = 2,
    /// `span < 4096`: `ceil((span + 1) / 64)` `u64` words in payload.
    Bitset = 3,
    /// `span >= 4096`, non-zero tag, or outside `i32`: conservative, never prunes.
    Full = 4,
}

impl SiftDaymaskMode {
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Empty),
            1 => Some(Self::Inline),
            2 => Some(Self::Sparse),
            3 => Some(Self::Bitset),
            4 => Some(Self::Full),
            _ => None,
        }
    }
}

/// 24-byte header mirroring `SiftDaymaskHdr` in `src/col/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDaymaskHdr {
    pub magic: u32,
    pub version: u16,
    pub col: u16,
    pub ngranules: u32,
    pub flags: u32,
    pub payload_len: u32,
    pub pad: u32,
}

crate::impl_wire_codec!(
    SiftDaymaskHdr,
    size = 24,
    decode_msg = "the time daymask section is shorter than its header",
    decode_detail = true,
    fields = [
        magic: u32 => 0,
        version: u16 => 4,
        col: u16 => 6,
        ngranules: u32 => 8,
        flags: u32 => 12,
        payload_len: u32 => 16,
        pad: u32 => 20,
    ]
);

/// 16-byte per-granule descriptor mirroring `SiftDaymaskGran` in `src/col/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDaymaskGran {
    pub base_day: i32,
    pub span: u16,
    pub mode: u8,
    pub count: u8,
    pub data: u64,
}

crate::impl_wire_codec!(
    SiftDaymaskGran,
    size = 16,
    fields = [
        base_day: i32 => 0,
        span: u16 => 4,
        mode: u8 => 6,
        count: u8 => 7,
        data: u64 => 8,
    ]
);

/// Maps a PostgreSQL `DateADT` day or `TIMESTAMP`/`TIMESTAMPTZ` microsecond value
/// to its calendar day using floor division toward `-infinity` (exact match to C `val_to_day`).
///
/// Pre-2000 negative timestamps (e.g. `-1` usec = 1999-12-31 23:59:59.999999) map to day `-1`,
/// and `i64::MIN` is handled without signed overflow.
#[inline]
pub(crate) const fn val_to_day(v: i64, is_usec: bool) -> i64 {
    if !is_usec {
        return v;
    }
    if v >= 0 {
        v / DAYMASK_USECS_PER_DAY
    } else {
        // Since v <= -1, `-1 - v` is in `0..=i64::MAX` and never overflows.
        -(((-1i64 - v) / DAYMASK_USECS_PER_DAY) + 1)
    }
}

#[inline]
const fn bit_range_mask64(lo: u32, hi: u32) -> u64 {
    let hi_mask = if hi >= 63 {
        u64::MAX
    } else {
        (1u64 << (hi + 1)) - 1
    };
    let lo_mask = if lo == 0 {
        u64::MAX
    } else {
        !((1u64 << lo) - 1)
    };
    hi_mask & lo_mask
}

/// Builder for `SEC_TIME_DAYMASK` matching `SiftDaymaskBuilder` in `src/col/f2/daymask.c`.
#[derive(Clone, Debug)]
pub struct DaymaskBuilder {
    col: u16,
    is_usec: bool,
    grans: Vec<SiftDaymaskGran>,
    payload: Vec<u8>,
}

impl DaymaskBuilder {
    pub fn new(col: u16, is_usec: bool) -> Self {
        Self {
            col,
            is_usec,
            grans: Vec::new(),
            payload: Vec::new(),
        }
    }

    /// Adds one granule from `Option<i64>` values (`None` = SQL NULL).
    pub fn add_granule(&mut self, rows: &[Option<i64>]) {
        if rows.is_empty() {
            self.grans.push(SiftDaymaskGran {
                mode: SiftDaymaskMode::Empty as u8,
                ..SiftDaymaskGran::default()
            });
            return;
        }
        let mut min_d = i64::MAX;
        let mut max_d = i64::MIN;
        for &opt in rows {
            if let Some(v) = opt {
                let d = val_to_day(v, self.is_usec);
                if d < min_d {
                    min_d = d;
                }
                if d > max_d {
                    max_d = d;
                }
            }
        }
        self.finish_granule(min_d, max_d, rows.iter().filter_map(|&o| o));
    }

    /// Adds one granule from parallel column arrays matching `SiftColIn` (`values`, optional `is_null`, optional `tags`).
    pub fn add_granule_slices(
        &mut self,
        values: &[i64],
        is_null: Option<&[bool]>,
        tags: Option<&[u8]>,
    ) {
        if values.is_empty() {
            self.grans.push(SiftDaymaskGran {
                mode: SiftDaymaskMode::Empty as u8,
                ..SiftDaymaskGran::default()
            });
            return;
        }
        let mut min_d = i64::MAX;
        let mut max_d = i64::MIN;
        for (r, &v) in values.iter().enumerate() {
            if is_null.is_some_and(|n| r < n.len() && n[r]) {
                continue;
            }
            if tags.is_some_and(|t| r < t.len() && t[r] != 0) {
                self.grans.push(SiftDaymaskGran {
                    mode: SiftDaymaskMode::Full as u8,
                    ..SiftDaymaskGran::default()
                });
                return;
            }
            let d = val_to_day(v, self.is_usec);
            if d < min_d {
                min_d = d;
            }
            if d > max_d {
                max_d = d;
            }
        }
        let iter = values.iter().enumerate().filter_map(|(r, &v)| {
            if is_null.is_some_and(|n| r < n.len() && n[r]) {
                None
            } else {
                Some(v)
            }
        });
        self.finish_granule(min_d, max_d, iter);
    }

    fn finish_granule<I>(&mut self, min_d: i64, max_d: i64, non_null_vals: I)
    where
        I: Iterator<Item = i64>,
    {
        if min_d > max_d {
            self.grans.push(SiftDaymaskGran {
                mode: SiftDaymaskMode::Empty as u8,
                ..SiftDaymaskGran::default()
            });
            return;
        }
        if min_d < i64::from(i32::MIN)
            || min_d > i64::from(i32::MAX)
            || max_d < i64::from(i32::MIN)
            || max_d > i64::from(i32::MAX)
        {
            self.grans.push(SiftDaymaskGran {
                mode: SiftDaymaskMode::Full as u8,
                ..SiftDaymaskGran::default()
            });
            return;
        }
        let span_u = (max_d - min_d) as u64;
        if span_u >= u64::from(SIFT_DAYMASK_SPAN_CAP) {
            self.grans.push(SiftDaymaskGran {
                mode: SiftDaymaskMode::Full as u8,
                ..SiftDaymaskGran::default()
            });
            return;
        }
        let mut entry = SiftDaymaskGran {
            base_day: min_d as i32,
            span: span_u as u16,
            mode: 0,
            count: 0,
            data: 0,
        };
        if span_u < 64 {
            let mut mask = 0u64;
            for v in non_null_vals {
                let off = (val_to_day(v, self.is_usec) - min_d) as u32;
                mask |= 1u64 << off;
            }
            entry.mode = SiftDaymaskMode::Inline as u8;
            entry.data = mask;
            self.grans.push(entry);
            return;
        }

        const MAX_WORDS: usize = (SIFT_DAYMASK_SPAN_CAP as usize) / 64;
        let mut bits = [0u64; MAX_WORDS];
        let nwords = ((span_u + 64) / 64) as usize;
        for v in non_null_vals {
            let off = (val_to_day(v, self.is_usec) - min_d) as usize;
            bits[off >> 6] |= 1u64 << (off & 63);
        }
        let ndays: usize = bits[..nwords].iter().map(|w| w.count_ones() as usize).sum();
        if ndays <= SIFT_DAYMASK_SPARSE_CAP && ndays * 2 < nwords * 8 {
            let payload_off = self.payload.len();
            let mut k = 0usize;
            for (w, &word) in bits[..nwords].iter().enumerate() {
                let mut m = word;
                while m != 0 && k < SIFT_DAYMASK_SPARSE_CAP {
                    let bit = m.trailing_zeros() as usize;
                    let off = (w * 64 + bit) as u16;
                    self.payload.extend_from_slice(&off.to_le_bytes());
                    m &= m - 1;
                    k += 1;
                }
            }
            entry.mode = SiftDaymaskMode::Sparse as u8;
            entry.count = k as u8;
            entry.data = payload_off as u64;
            self.grans.push(entry);
        } else {
            let payload_off = self.payload.len();
            for &word in &bits[..nwords] {
                self.payload.extend_from_slice(&word.to_le_bytes());
            }
            entry.mode = SiftDaymaskMode::Bitset as u8;
            entry.count = nwords as u8;
            entry.data = payload_off as u64;
            self.grans.push(entry);
        }
    }

    /// Serializes the complete `SEC_TIME_DAYMASK` section bytes (`sift_daymask_finish`).
    pub fn finish(self) -> Result<Vec<u8>, SiftError> {
        let ngranules = u32::try_from(self.grans.len()).map_err(|_| {
            SiftError::limit(
                "daymask granule count overflows u32",
                "Split the part into fewer granules.",
            )
        })?;
        let payload_len = u32::try_from(self.payload.len()).map_err(|_| {
            SiftError::limit(
                "daymask payload length overflows u32",
                "Split the part into smaller parts.",
            )
        })?;
        let hdr = SiftDaymaskHdr {
            magic: SIFT_DAYMASK_MAGIC,
            version: SIFT_DAYMASK_VERSION,
            col: self.col,
            ngranules,
            flags: if self.is_usec {
                SIFT_DAYMASK_FLAG_USEC
            } else {
                0
            },
            payload_len,
            pad: 0,
        };
        let gbytes = self.grans.len() * SiftDaymaskGran::WIRE_SIZE;
        let total = SiftDaymaskHdr::WIRE_SIZE + gbytes + self.payload.len();
        let mut out = vec![0u8; total];
        hdr.encode(&mut out)?;
        let mut at = SiftDaymaskHdr::WIRE_SIZE;
        le::encode_slice(&self.grans, &mut out, &mut at)?;
        if !self.payload.is_empty() {
            out[at..].copy_from_slice(&self.payload);
        }
        Ok(out)
    }
}

fn check_daymask_payload_bounds(
    kind: &str,
    g: u32,
    data: u64,
    bytes: u64,
    payload_len: usize,
) -> Result<(), SiftError> {
    let plen = payload_len as u64;
    if data > plen || bytes > plen - data {
        return Err(SiftError::CorruptIndex {
            msg: format!("a {kind} time daymask granule extends past payload"),
            detail: format!("granule {g} data={data} bytes={bytes} plen={plen}"),
        });
    }
    Ok(())
}

/// Zero-copy reader over a validated `SEC_TIME_DAYMASK` section (`SiftDaymask`).
#[derive(Copy, Clone, Debug)]
pub struct Daymask<'a> {
    grans_bytes: &'a [u8],
    payload: &'a [u8],
    ngranules: u32,
    col: u16,
    is_usec: bool,
}

impl<'a> Daymask<'a> {
    /// Opens and validates the `SEC_TIME_DAYMASK` header (`sift_daymask_open`).
    pub fn open(blob: &'a [u8], expected_ngranules: u32) -> Result<Self, SiftError> {
        let hdr = SiftDaymaskHdr::decode(blob)?;
        if hdr.magic != SIFT_DAYMASK_MAGIC
            || hdr.version != SIFT_DAYMASK_VERSION
            || (hdr.flags & !SIFT_DAYMASK_FLAG_USEC) != 0
        {
            return Err(SiftError::CorruptIndex {
                msg: "the time daymask section has an unknown magic, version, or flags".to_owned(),
                detail: format!(
                    "magic=0x{:08x} version={} flags=0x{:x}",
                    hdr.magic, hdr.version, hdr.flags
                ),
            });
        }
        let gbytes = (hdr.ngranules as u64) * (SiftDaymaskGran::WIRE_SIZE as u64);
        let expected_len = (SiftDaymaskHdr::WIRE_SIZE as u64)
            .checked_add(gbytes)
            .and_then(|v| v.checked_add(u64::from(hdr.payload_len)))
            .ok_or_else(|| SiftError::CorruptIndex {
                msg: "the time daymask section size overflows".to_owned(),
                detail: String::new(),
            })?;
        if hdr.ngranules != expected_ngranules || (blob.len() as u64) != expected_len {
            return Err(SiftError::CorruptIndex {
                msg: "the time daymask section header does not match its length or granules"
                    .to_owned(),
                detail: format!(
                    "ngranules={} (expected {}), len={} (expected {})",
                    hdr.ngranules,
                    expected_ngranules,
                    blob.len(),
                    expected_len
                ),
            });
        }
        let gbytes_usize = gbytes as usize;
        let grans_start = SiftDaymaskHdr::WIRE_SIZE;
        let payload_start = grans_start + gbytes_usize;
        Ok(Self {
            grans_bytes: &blob[grans_start..payload_start],
            payload: &blob[payload_start..],
            ngranules: hdr.ngranules,
            col: hdr.col,
            is_usec: (hdr.flags & SIFT_DAYMASK_FLAG_USEC) != 0,
        })
    }

    /// Deep-verifies the header and every granule entry (`sift_daymask_verify`).
    pub fn verify(blob: &'a [u8], expected_ngranules: u32) -> Result<Self, SiftError> {
        let dm = Self::open(blob, expected_ngranules)?;
        for g in 0..dm.ngranules {
            let e = dm.granule(g).ok_or_else(|| SiftError::CorruptIndex {
                msg: "missing daymask granule entry".to_owned(),
                detail: String::new(),
            })?;
            match SiftDaymaskMode::from_u8(e.mode) {
                Some(SiftDaymaskMode::Empty) | Some(SiftDaymaskMode::Full) => {}
                Some(SiftDaymaskMode::Inline) => {
                    if e.span >= 64 {
                        return Err(SiftError::CorruptIndex {
                            msg: "an inline time daymask granule has span >= 64".to_owned(),
                            detail: format!("granule {g} span={}", e.span),
                        });
                    }
                }
                Some(SiftDaymaskMode::Sparse) => {
                    let count = usize::from(e.count);
                    let bytes = (count as u64) * 2;
                    if count == 0
                        || count > SIFT_DAYMASK_SPARSE_CAP
                        || u32::from(e.span) >= SIFT_DAYMASK_SPAN_CAP
                    {
                        return Err(SiftError::CorruptIndex {
                            msg: "a sparse time daymask granule has invalid count or span"
                                .to_owned(),
                            detail: format!("granule {g} count={count} span={}", e.span),
                        });
                    }
                    check_daymask_payload_bounds("sparse", g, e.data, bytes, dm.payload.len())?;
                    let off0 = e.data as usize;
                    let mut prev = 0u16;
                    for i in 0..count {
                        let off = le::u16_at(dm.payload, off0 + i * 2);
                        if off > e.span || (i > 0 && off <= prev) {
                            return Err(SiftError::CorruptIndex {
                                msg: "a sparse time daymask granule offsets are out of order"
                                    .to_owned(),
                                detail: format!(
                                    "granule {g} idx={i} off={off} prev={prev} span={}",
                                    e.span
                                ),
                            });
                        }
                        prev = off;
                    }
                }
                Some(SiftDaymaskMode::Bitset) => {
                    let need = (u32::from(e.span) + 64) / 64;
                    let bytes = u64::from(e.count) * 8;
                    if u32::from(e.span) >= SIFT_DAYMASK_SPAN_CAP || u32::from(e.count) != need {
                        return Err(SiftError::CorruptIndex {
                            msg: "a bitset time daymask granule has invalid word count".to_owned(),
                            detail: format!(
                                "granule {g} count={} need={need} span={}",
                                e.count, e.span
                            ),
                        });
                    }
                    check_daymask_payload_bounds("bitset", g, e.data, bytes, dm.payload.len())?;
                }
                None => {
                    return Err(SiftError::CorruptIndex {
                        msg: "a time daymask granule has an unknown mode".to_owned(),
                        detail: format!("granule {g} mode={}", e.mode),
                    });
                }
            }
        }
        Ok(dm)
    }

    #[inline]
    pub const fn col(&self) -> u16 {
        self.col
    }

    #[inline]
    pub const fn is_usec(&self) -> bool {
        self.is_usec
    }

    #[inline]
    pub const fn ngranules(&self) -> u32 {
        self.ngranules
    }

    #[inline]
    pub fn granule(&self, g: u32) -> Option<SiftDaymaskGran> {
        if g >= self.ngranules {
            return None;
        }
        let start = (g as usize) * SiftDaymaskGran::WIRE_SIZE;
        SiftDaymaskGran::decode(&self.grans_bytes[start..start + SiftDaymaskGran::WIRE_SIZE]).ok()
    }

    /// Returns `true` when granule `g` may contain at least one row with time in `[lo_val, hi_val]`
    /// (`sift_daymask_overlaps`).
    pub fn overlaps(&self, g: u32, lo_val: i64, hi_val: i64) -> bool {
        let Some(e) = self.granule(g) else {
            return true;
        };
        if lo_val > hi_val {
            return false;
        }
        let Some(mode) = SiftDaymaskMode::from_u8(e.mode) else {
            return true;
        };
        match mode {
            SiftDaymaskMode::Empty => false,
            SiftDaymaskMode::Full => true,
            SiftDaymaskMode::Inline | SiftDaymaskMode::Sparse | SiftDaymaskMode::Bitset => {
                let lo_d = val_to_day(lo_val, self.is_usec);
                let hi_d = val_to_day(hi_val, self.is_usec);
                let base = i64::from(e.base_day);
                let span = i64::from(e.span);
                if hi_d < base || lo_d > base + span {
                    return false;
                }
                let r0 = if lo_d <= base {
                    0u32
                } else {
                    (lo_d - base) as u32
                };
                let r1 = if hi_d >= base + span {
                    u32::from(e.span)
                } else {
                    (hi_d - base) as u32
                };
                match mode {
                    SiftDaymaskMode::Inline => (e.data & bit_range_mask64(r0, r1)) != 0,
                    SiftDaymaskMode::Sparse => {
                        let base_off = e.data as usize;
                        let count = usize::from(e.count);
                        if base_off
                            .checked_add(count * 2)
                            .is_none_or(|end| end > self.payload.len())
                        {
                            return true;
                        }
                        for i in 0..count {
                            let off = u32::from(le::u16_at(self.payload, base_off + i * 2));
                            if off >= r0 && off <= r1 {
                                return true;
                            }
                            if off > r1 {
                                return false;
                            }
                        }
                        false
                    }
                    SiftDaymaskMode::Bitset => {
                        let base_off = e.data as usize;
                        let count = u32::from(e.count);
                        if base_off
                            .checked_add((count as usize) * 8)
                            .is_none_or(|end| end > self.payload.len())
                        {
                            return true;
                        }
                        let w0 = r0 >> 6;
                        let w1 = r1 >> 6;
                        let mut w = w0;
                        while w <= w1 && w < count {
                            let b0 = if w == w0 { r0 & 63 } else { 0 };
                            let b1 = if w == w1 { r1 & 63 } else { 63 };
                            let word = le::u64_at(self.payload, base_off + (w as usize) * 8);
                            if (word & bit_range_mask64(b0, b1)) != 0 {
                                return true;
                            }
                            w += 1;
                        }
                        false
                    }
                    SiftDaymaskMode::Empty | SiftDaymaskMode::Full => unreachable!(),
                }
            }
        }
    }
}

/// Concatenates multiple compatible `SEC_TIME_DAYMASK` sections (`sift_daymask_concat`).
pub fn concat_daymasks(blobs: &[&[u8]]) -> Result<Vec<u8>, SiftError> {
    if blobs.is_empty() {
        return Err(SiftError::InvalidParam {
            msg: "cannot concatenate empty daymask list".to_owned(),
        });
    }
    let first = SiftDaymaskHdr::decode(blobs[0])?;
    let mut total_ng = 0u64;
    let mut total_plen = 0u64;
    for &b in blobs {
        let h = SiftDaymaskHdr::decode(b)?;
        let expected = (SiftDaymaskHdr::WIRE_SIZE as u64)
            + u64::from(h.ngranules) * (SiftDaymaskGran::WIRE_SIZE as u64)
            + u64::from(h.payload_len);
        if h.magic != SIFT_DAYMASK_MAGIC
            || h.version != SIFT_DAYMASK_VERSION
            || h.col != first.col
            || h.flags != first.flags
            || (b.len() as u64) != expected
        {
            return Err(SiftError::CorruptIndex {
                msg: "incompatible daymask sections in concat".to_owned(),
                detail: String::new(),
            });
        }
        total_ng += u64::from(h.ngranules);
        total_plen += u64::from(h.payload_len);
    }
    let total_ng_u32 = u32::try_from(total_ng).map_err(|_| SiftError::Limit {
        msg: "concatenated daymask granule count overflows u32".to_owned(),
        detail: String::new(),
        hint: "Reduce part count.".to_owned(),
    })?;
    let total_plen_u32 = u32::try_from(total_plen).map_err(|_| SiftError::Limit {
        msg: "concatenated daymask payload length overflows u32".to_owned(),
        detail: String::new(),
        hint: "Reduce part count.".to_owned(),
    })?;

    let gbytes = (total_ng as usize) * SiftDaymaskGran::WIRE_SIZE;
    let total = SiftDaymaskHdr::WIRE_SIZE + gbytes + (total_plen as usize);
    let mut out = vec![0u8; total];
    let out_hdr = SiftDaymaskHdr {
        ngranules: total_ng_u32,
        payload_len: total_plen_u32,
        ..first
    };
    out_hdr.encode(&mut out)?;

    let mut g_idx = 0usize;
    let mut poff = 0u64;
    let payload_base = SiftDaymaskHdr::WIRE_SIZE + gbytes;
    for &b in blobs {
        let h = SiftDaymaskHdr::decode(b)?;
        let src_gbytes = (h.ngranules as usize) * SiftDaymaskGran::WIRE_SIZE;
        let src_p_start = SiftDaymaskHdr::WIRE_SIZE + src_gbytes;
        for g in 0..(h.ngranules as usize) {
            let mut e = SiftDaymaskGran::decode(
                &b[SiftDaymaskHdr::WIRE_SIZE + g * SiftDaymaskGran::WIRE_SIZE..],
            )?;
            if e.mode == SiftDaymaskMode::Sparse as u8 || e.mode == SiftDaymaskMode::Bitset as u8 {
                e.data += poff;
            }
            e.encode(&mut out[SiftDaymaskHdr::WIRE_SIZE + g_idx * SiftDaymaskGran::WIRE_SIZE..])?;
            g_idx += 1;
        }
        let plen = h.payload_len as usize;
        if plen > 0 {
            let p_off = poff as usize;
            out[payload_base + p_off..payload_base + p_off + plen]
                .copy_from_slice(&b[src_p_start..src_p_start + plen]);
            poff += u64::from(h.payload_len);
        }
    }
    Ok(out)
}
