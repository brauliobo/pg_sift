//! `SEC_AGG_TOTALS` (`0x0216`, `AGT1` v1) precomputed per-granule and per-part
//! 128-bit aggregate totals matching `src/col/f2/part/agg_totals.{h,c}`.

use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use crate::{corrupt_data, invalid, le};

pub const SIFT_AGG_TOTALS_MAGIC: u32 = 0x4147_5431; // "AGT1"
pub const SIFT_AGG_TOTALS_VERSION: u16 = 1;

pub const SIFT_AGGTOT_F_HAS_EXC: u8 = 1u8 << 0;
pub const SIFT_AGGTOT_F_HAS_MINMAX: u8 = 1u8 << 1;
pub const SIFT_AGGTOT_F_OVERFLOW: u8 = 1u8 << 2;

/// Column kind stored in `SEC_AGG_TOTALS` (`SiftAggTotalsKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum AggTotalsKind {
    Int = 1,
    Num64 = 2,
}

impl AggTotalsKind {
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Int),
            2 => Some(Self::Num64),
            _ => None,
        }
    }
}

/// 16-byte `SEC_AGG_TOTALS` header (`SiftAggTotalsHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AggTotalsHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
    pub ngranules: u32,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<AggTotalsHdr>() == 16);

impl AggTotalsHdr {
    pub const WIRE_SIZE: usize = 16;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt_data("SEC_AGG_TOTALS header truncated"));
        }
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            ncols: le::u16_at(b, 6),
            ngranules: le::u32_at(b, 8),
            flags: le::u32_at(b, 12),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.ncols);
        le::put_u32_at(dst, 8, self.ngranules);
        le::put_u32_at(dst, 12, self.flags);
    }
}

/// 64-byte per-column totals descriptor (`SiftAggTotalsCol`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AggTotalsCol {
    pub leaf: u16,
    pub kind: u8,
    pub flags: u8,
    pub scale: i32,
    pub sums_off: u64,
    pub nn: u64,
    pub sum_lo: u64,
    pub sum_hi: i64,
    pub min: i64,
    pub max: i64,
    pub sums_crc: u32,
    pub reserved: u32,
}

const _: () = assert!(core::mem::size_of::<AggTotalsCol>() == 64);

impl AggTotalsCol {
    pub const WIRE_SIZE: usize = 64;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt_data("SiftAggTotalsCol truncated"));
        }
        Ok(Self {
            leaf: le::u16_at(b, 0),
            kind: b[2],
            flags: b[3],
            scale: le::i32_at(b, 4),
            sums_off: le::u64_at(b, 8),
            nn: le::u64_at(b, 16),
            sum_lo: le::u64_at(b, 24),
            sum_hi: le::i64_at(b, 32),
            min: le::i64_at(b, 40),
            max: le::i64_at(b, 48),
            sums_crc: le::u32_at(b, 56),
            reserved: le::u32_at(b, 60),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u16_at(dst, 0, self.leaf);
        dst[2] = self.kind;
        dst[3] = self.flags;
        le::put_i32_at(dst, 4, self.scale);
        le::put_u64_at(dst, 8, self.sums_off);
        le::put_u64_at(dst, 16, self.nn);
        le::put_u64_at(dst, 24, self.sum_lo);
        le::put_i64_at(dst, 32, self.sum_hi);
        le::put_i64_at(dst, 40, self.min);
        le::put_i64_at(dst, 48, self.max);
        le::put_u32_at(dst, 56, self.sums_crc);
        le::put_u32_at(dst, 60, self.reserved);
    }

    /// Reconstructs the signed 128-bit sum from `(sum_lo, sum_hi)`.
    #[inline]
    pub const fn sum_i128(&self) -> i128 {
        ((self.sum_hi as i128) << 64) | (self.sum_lo as i128)
    }
}

/// 16-byte per-granule signed 128-bit sum (`SiftGranSum`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranSum {
    pub lo: u64,
    pub hi: i64,
}

const _: () = assert!(core::mem::size_of::<GranSum>() == 16);

impl GranSum {
    pub const WIRE_SIZE: usize = 16;

    #[inline]
    pub const fn from_i128(v: i128) -> Self {
        Self {
            lo: v as u64,
            hi: (v >> 64) as i64,
        }
    }

    #[inline]
    pub const fn to_i128(self) -> i128 {
        ((self.hi as i128) << 64) | (self.lo as i128)
    }

    pub fn decode(b: &[u8]) -> Self {
        Self {
            lo: le::u64_at(b, 0),
            hi: le::i64_at(b, 8),
        }
    }

    pub fn encode(self, dst: &mut [u8]) {
        le::put_u64_at(dst, 0, self.lo);
        le::put_i64_at(dst, 8, self.hi);
    }
}

/// Checked signed 128-bit addition matching `sift_agg_totals_i128_add`.
#[inline]
pub fn i128_add_checked(lo: &mut u64, hi: &mut i64, blo: u64, bhi: i64) -> bool {
    let a = ((*hi as i128) << 64) | (*lo as i128);
    let b = ((bhi as i128) << 64) | (blo as i128);
    match a.checked_add(b) {
        Some(sum) => {
            *lo = sum as u64;
            *hi = (sum >> 64) as i64;
            true
        }
        None => false,
    }
}

#[derive(Clone, Debug)]
struct TotalsBuildCol {
    leaf: u16,
    kind: AggTotalsKind,
    flags: u8,
    scale: i32,
    nn: u64,
    sum_lo: u64,
    sum_hi: i64,
    min: i64,
    max: i64,
    sums: Vec<GranSum>,
}

/// Builder for `SEC_AGG_TOTALS` (`0x0216`).
#[derive(Clone, Debug)]
pub struct AggTotalsBuilder {
    cols: Vec<TotalsBuildCol>,
}

impl AggTotalsBuilder {
    /// Creates a builder for sorted `(leaf, kind, scale)` column specs.
    pub fn new(specs: &[(u16, AggTotalsKind, i32)]) -> Result<Self, SiftError> {
        if specs.is_empty() {
            return Err(invalid("AggTotalsBuilder requires at least one column"));
        }
        for w in specs.windows(2) {
            if w[1].0 <= w[0].0 {
                return Err(invalid(
                    "AggTotalsBuilder leaves must be strictly ascending",
                ));
            }
        }
        let cols = specs
            .iter()
            .map(|&(leaf, kind, scale)| TotalsBuildCol {
                leaf,
                kind,
                flags: 0,
                scale: if kind == AggTotalsKind::Num64 {
                    scale
                } else {
                    0
                },
                nn: 0,
                sum_lo: 0,
                sum_hi: 0,
                min: i64::MAX,
                max: i64::MIN,
                sums: Vec::new(),
            })
            .collect();
        Ok(Self { cols })
    }

    /// Accumulates one granule's values for column index `col_idx` (into `specs`).
    pub fn add_granule_col(
        &mut self,
        col_idx: usize,
        granule: u32,
        vals: &[i64],
        isnull: Option<&[bool]>,
        has_exc: bool,
    ) -> Result<(), SiftError> {
        let tc = self
            .cols
            .get_mut(col_idx)
            .ok_or_else(|| invalid("AggTotalsBuilder col_idx out of range"))?;
        let g = granule as usize;
        if tc.sums.len() <= g {
            tc.sums.resize(g + 1, GranSum::default());
        }
        if has_exc {
            tc.flags |= SIFT_AGGTOT_F_HAS_EXC;
            tc.sums[g] = GranSum::default();
            return Ok(());
        }
        let mut gsum = 0i128;
        let mut gnn = 0u64;
        let mut gmin = i64::MAX;
        let mut gmax = i64::MIN;
        for (r, &v) in vals.iter().enumerate() {
            if isnull.is_some_and(|n| r < n.len() && n[r]) {
                continue;
            }
            gsum += i128::from(v);
            gnn += 1;
            gmin = gmin.min(v);
            gmax = gmax.max(v);
        }
        let gs = GranSum::from_i128(gsum);
        tc.sums[g] = gs;
        tc.nn += gnn;
        if !i128_add_checked(&mut tc.sum_lo, &mut tc.sum_hi, gs.lo, gs.hi) {
            tc.flags |= SIFT_AGGTOT_F_OVERFLOW;
        }
        if gnn > 0 {
            if (tc.flags & SIFT_AGGTOT_F_HAS_MINMAX) == 0 {
                tc.min = gmin;
                tc.max = gmax;
                tc.flags |= SIFT_AGGTOT_F_HAS_MINMAX;
            } else {
                tc.min = tc.min.min(gmin);
                tc.max = tc.max.max(gmax);
            }
        }
        Ok(())
    }

    /// Serializes the `SEC_AGG_TOTALS` section for `ngranules`.
    pub fn finish(mut self, ngranules: u32) -> Result<Vec<u8>, SiftError> {
        if self.cols.is_empty() || ngranules == 0 {
            return Err(invalid(
                "SEC_AGG_TOTALS requires non-empty columns and granules",
            ));
        }
        let ng = ngranules as usize;
        let hdr_bytes = AggTotalsHdr::WIRE_SIZE + self.cols.len() * AggTotalsCol::WIRE_SIZE;
        let col_bytes = ng * GranSum::WIRE_SIZE;
        let total_bytes = hdr_bytes + self.cols.len() * col_bytes;
        let mut out = vec![0u8; total_bytes];

        let hdr = AggTotalsHdr {
            magic: SIFT_AGG_TOTALS_MAGIC,
            version: SIFT_AGG_TOTALS_VERSION,
            ncols: self.cols.len() as u16,
            ngranules,
            flags: 0,
        };
        hdr.encode(&mut out[..AggTotalsHdr::WIRE_SIZE]);

        for (k, tc) in self.cols.iter_mut().enumerate() {
            tc.sums.resize(ng, GranSum::default());
            let off = hdr_bytes + k * col_bytes;
            for (g, &s) in tc.sums.iter().take(ng).enumerate() {
                let goff = off + g * GranSum::WIRE_SIZE;
                s.encode(&mut out[goff..goff + GranSum::WIRE_SIZE]);
            }
            let sums_crc = crc32c(&out[off..off + col_bytes]);
            let has_mm = (tc.flags & SIFT_AGGTOT_F_HAS_MINMAX) != 0;
            let col = AggTotalsCol {
                leaf: tc.leaf,
                kind: tc.kind as u8,
                flags: tc.flags,
                scale: tc.scale,
                sums_off: off as u64,
                nn: tc.nn,
                sum_lo: tc.sum_lo,
                sum_hi: tc.sum_hi,
                min: if has_mm { tc.min } else { 0 },
                max: if has_mm { tc.max } else { 0 },
                sums_crc,
                reserved: 0,
            };
            let coff = AggTotalsHdr::WIRE_SIZE + k * AggTotalsCol::WIRE_SIZE;
            col.encode(&mut out[coff..coff + AggTotalsCol::WIRE_SIZE]);
        }
        Ok(out)
    }
}

/// Zero-copy validated reader for `SEC_AGG_TOTALS`.
#[derive(Clone, Debug)]
pub struct AggTotalsReader<'a> {
    raw: &'a [u8],
    pub hdr: AggTotalsHdr,
    pub cols: Vec<AggTotalsCol>,
}

impl<'a> AggTotalsReader<'a> {
    /// Validates header, column order, and sum array bounds (`sift_agg_totals_validate`).
    pub fn open(sec: &'a [u8], expected_ngranules: u32) -> Result<Self, SiftError> {
        let hdr = AggTotalsHdr::decode(sec)?;
        if hdr.magic != SIFT_AGG_TOTALS_MAGIC
            || hdr.version != SIFT_AGG_TOTALS_VERSION
            || hdr.ngranules != expected_ngranules
            || hdr.flags != 0
        {
            return Err(corrupt_data("SEC_AGG_TOTALS header is invalid"));
        }
        let ncols = usize::from(hdr.ncols);
        let hdr_bytes = AggTotalsHdr::WIRE_SIZE + ncols * AggTotalsCol::WIRE_SIZE;
        if hdr_bytes > sec.len() {
            return Err(corrupt_data("SEC_AGG_TOTALS column directory truncated"));
        }
        let col_bytes = u64::from(expected_ngranules) * (GranSum::WIRE_SIZE as u64);
        let mut cols: Vec<AggTotalsCol> = Vec::with_capacity(ncols);
        for k in 0..ncols {
            let off = AggTotalsHdr::WIRE_SIZE + k * AggTotalsCol::WIRE_SIZE;
            let c = AggTotalsCol::decode(&sec[off..off + AggTotalsCol::WIRE_SIZE])?;
            if k > 0 && c.leaf <= cols[k - 1].leaf {
                return Err(corrupt_data("SEC_AGG_TOTALS leaves not strictly ascending"));
            }
            if AggTotalsKind::from_u8(c.kind).is_none() {
                return Err(corrupt_data("SEC_AGG_TOTALS unknown column kind"));
            }
            let len_u64 = sec.len() as u64;
            if c.sums_off < hdr_bytes as u64
                || c.sums_off > len_u64
                || len_u64 - c.sums_off < col_bytes
                || (c.sums_off & 7) != 0
            {
                return Err(corrupt_data("SEC_AGG_TOTALS sums array out of bounds"));
            }
            cols.push(c);
        }
        Ok(Self {
            raw: sec,
            hdr,
            cols,
        })
    }

    /// Full structural, CRC32C, and sum-reconciliation verification (`sift_agg_totals_check`).
    pub fn verify(sec: &'a [u8], ngranules: u32, part_ncols: u16) -> Result<Self, SiftError> {
        let reader = Self::open(sec, ngranules)?;
        for col in &reader.cols {
            if col.leaf >= part_ncols {
                return Err(corrupt_data("SEC_AGG_TOTALS column leaf out of range"));
            }
            let sums = reader.col_sums(col)?;
            if (col.flags & (SIFT_AGGTOT_F_HAS_EXC | SIFT_AGGTOT_F_OVERFLOW)) != 0 {
                continue;
            }
            let mut lo = 0u64;
            let mut hi = 0i64;
            let mut over = false;
            for &s in &sums {
                if !i128_add_checked(&mut lo, &mut hi, s.lo, s.hi) {
                    over = true;
                }
            }
            if over || lo != col.sum_lo || hi != col.sum_hi {
                return Err(corrupt_data(
                    "SEC_AGG_TOTALS part sum does not match granule sums",
                ));
            }
        }
        Ok(reader)
    }

    /// Binary-searches for a column descriptor by physical leaf (`sift_agg_totals_find`).
    pub fn find_col(&self, leaf: u16) -> Option<&AggTotalsCol> {
        self.cols
            .binary_search_by_key(&leaf, |c| c.leaf)
            .ok()
            .map(|idx| &self.cols[idx])
    }

    /// Reads and CRC32C-verifies the per-granule sums for `col` (`sift_agg_totals_col_sums`).
    pub fn col_sums(&self, col: &AggTotalsCol) -> Result<Vec<GranSum>, SiftError> {
        let ng = self.hdr.ngranules as usize;
        let col_bytes = ng * GranSum::WIRE_SIZE;
        let start = col.sums_off as usize;
        let slice = self
            .raw
            .get(start..start + col_bytes)
            .ok_or_else(|| corrupt_data("SEC_AGG_TOTALS sums slice out of bounds"))?;
        if crc32c(slice) != col.sums_crc {
            return Err(corrupt_data("SEC_AGG_TOTALS column sums CRC mismatch"));
        }
        let mut out = Vec::with_capacity(ng);
        for g in 0..ng {
            let off = g * GranSum::WIRE_SIZE;
            out.push(GranSum::decode(&slice[off..off + GranSum::WIRE_SIZE]));
        }
        Ok(out)
    }
}

/// Splices compatible `SEC_AGG_TOTALS` sections from multiple joined parts
/// (`sift_part_agg_totals_join`).
pub fn join_agg_totals(inputs: &[(&[u8], u32)]) -> Result<Option<Vec<u8>>, SiftError> {
    if inputs.is_empty() {
        return Ok(None);
    }
    let mut readers = Vec::with_capacity(inputs.len());
    let mut total_ng = 0u32;
    for &(sec, ng) in inputs {
        let r = AggTotalsReader::open(sec, ng)?;
        total_ng = total_ng
            .checked_add(ng)
            .ok_or_else(|| invalid("joined SEC_AGG_TOTALS ngranules overflow"))?;
        readers.push(r);
    }
    let ncols = readers[0].cols.len();
    if ncols == 0 || total_ng == 0 {
        return Ok(None);
    }
    for r in &readers[1..] {
        if r.cols.len() != ncols {
            return Ok(None);
        }
        for (a, b) in readers[0].cols.iter().zip(r.cols.iter()) {
            if a.leaf != b.leaf || a.kind != b.kind || a.scale != b.scale {
                return Ok(None);
            }
        }
    }

    let hdr_bytes = AggTotalsHdr::WIRE_SIZE + ncols * AggTotalsCol::WIRE_SIZE;
    let col_bytes = (total_ng as usize) * GranSum::WIRE_SIZE;
    let mut out = vec![0u8; hdr_bytes + ncols * col_bytes];
    AggTotalsHdr {
        magic: SIFT_AGG_TOTALS_MAGIC,
        version: SIFT_AGG_TOTALS_VERSION,
        ncols: ncols as u16,
        ngranules: total_ng,
        flags: 0,
    }
    .encode(&mut out[..AggTotalsHdr::WIRE_SIZE]);

    for k in 0..ncols {
        let off = hdr_bytes + k * col_bytes;
        let base = &readers[0].cols[k];
        let mut acc = AggTotalsCol {
            leaf: base.leaf,
            kind: base.kind,
            flags: 0,
            scale: base.scale,
            sums_off: off as u64,
            nn: 0,
            sum_lo: 0,
            sum_hi: 0,
            min: i64::MAX,
            max: i64::MIN,
            sums_crc: 0,
            reserved: 0,
        };
        let mut goff = 0usize;
        for r in &readers {
            let sc = &r.cols[k];
            let sums = r.col_sums(sc)?;
            for s in sums {
                let pos = off + goff * GranSum::WIRE_SIZE;
                s.encode(&mut out[pos..pos + GranSum::WIRE_SIZE]);
                goff += 1;
            }
            acc.flags |= sc.flags & (SIFT_AGGTOT_F_HAS_EXC | SIFT_AGGTOT_F_OVERFLOW);
            acc.nn += sc.nn;
            if !i128_add_checked(&mut acc.sum_lo, &mut acc.sum_hi, sc.sum_lo, sc.sum_hi) {
                acc.flags |= SIFT_AGGTOT_F_OVERFLOW;
            }
            if (sc.flags & SIFT_AGGTOT_F_HAS_MINMAX) != 0 {
                if (acc.flags & SIFT_AGGTOT_F_HAS_MINMAX) == 0 {
                    acc.min = sc.min;
                    acc.max = sc.max;
                    acc.flags |= SIFT_AGGTOT_F_HAS_MINMAX;
                } else {
                    acc.min = acc.min.min(sc.min);
                    acc.max = acc.max.max(sc.max);
                }
            }
        }
        if (acc.flags & SIFT_AGGTOT_F_HAS_MINMAX) == 0 {
            acc.min = 0;
            acc.max = 0;
        }
        acc.sums_crc = crc32c(&out[off..off + col_bytes]);
        let coff = AggTotalsHdr::WIRE_SIZE + k * AggTotalsCol::WIRE_SIZE;
        acc.encode(&mut out[coff..coff + AggTotalsCol::WIRE_SIZE]);
    }
    Ok(Some(out))
}
