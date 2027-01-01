#![forbid(unsafe_code)]

//! Pure planning helpers of Format 1 scans, `ANALYZE` and the column reader.

use sift_abi::hash::SIFT_FIB64;
use sift_f1_store::dml_scan_reader_abi_types::{CSiftTblScanSeg, CSiftWbufSpan};
use sift_host::SiftError;
use std::collections::HashMap;

const ANALYZE_ROWS_PER_TARGET: f64 = 4.0;
const EXCEPTION_HDR: usize = 6;

/// What `ANALYZE` samples from the column groups: the vblocks outside the write buffers.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AnalyzePlan {
    pub ranges: Vec<[u64; 2]>,
    pub total: u64,
    pub keep: u32,
}

#[must_use]
pub fn analyze_plan(segs: &[CSiftTblScanSeg], next_vblock: u64, ndocs: u64, stat_target: i32) -> AnalyzePlan {
    let (mut at, mut ranges) = (0u64, Vec::with_capacity(segs.len() + 1));
    let spans = segs.iter().map(|s| (s.vbase, s.vbase + u64::from(s.vcap)));
    for (start, end) in spans.chain([(next_vblock, next_vblock)]) {
        if start > at {
            ranges.push([at, start]);
        }
        at = end;
    }
    let denom = ANALYZE_ROWS_PER_TARGET * 300.0 * f64::from(stat_target.max(1));
    AnalyzePlan {
        total: ranges.iter().map(|[lo, hi]| hi - lo).sum(),
        keep: ((ndocs as f64 / denom) as u64).max(1) as u32,
        ranges,
    }
}

/// Fills `mask` with the rows of `vblock` that a sample of one in `keep` rows takes.
pub fn analyze_thin_mask(vblock: u32, keep: u32, max_off: u32, mask: &mut [u64]) {
    mask[..(max_off as usize).div_ceil(64)].fill(0);
    let salt = u64::from(vblock).wrapping_mul(40_503);
    for off in 0..max_off as usize {
        let mix = (off as u64 + 1).wrapping_mul(2_654_435_761).wrapping_add(salt).wrapping_mul(SIFT_FIB64);
        if (mix >> 40).is_multiple_of(u64::from(keep.max(1))) {
            mask[off / 64] |= 1u64 << (off % 64);
        }
    }
}

#[must_use]
pub fn offmask_count(offmask: &[u64]) -> i32 {
    offmask.iter().map(|w| w.count_ones()).sum::<u32>() as i32
}

/// Removes `deleted` from `offmask` and counts what is left.
pub fn offmask_subtract(offmask: &mut [u64], deleted: &[u64]) -> i32 {
    for (word, gone) in offmask.iter_mut().zip(deleted) {
        *word &= !gone;
    }
    offmask_count(offmask)
}

/// The image of attribute `attno` in the exceptions of one row (`attno`, `length`, bytes; repeated).
#[must_use]
pub fn find_exception(mut row: &[u8], attno: i32) -> Option<&[u8]> {
    while let Some((hdr, rest)) = row.split_at_checked(EXCEPTION_HDR) {
        let at = u16::from_ne_bytes([hdr[0], hdr[1]]);
        let len = u32::from_ne_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]);
        let (image, next) = rest.split_at_checked(len as usize)?;
        if i32::from(at) == attno {
            return Some(image);
        }
        row = next;
    }
    None
}

fn span_scale_blocks(span: &CSiftWbufSpan, sb_pages: u64) -> Option<(u64, u64)> {
    let last = span.vbase + u64::from(span.count).checked_sub(1)?;
    Some((span.vbase / sb_pages, last / sb_pages))
}

/// The end of the window that starts at `sb`: one scale block when a write buffer holds it, else up to the next one.
#[must_use]
pub fn wbuf_window(spans: &[CSiftWbufSpan], sb: u32, range_hi: u32, sb_pages: u64) -> u32 {
    let mut next = range_hi;
    for (first, last) in spans.iter().filter_map(|s| span_scale_blocks(s, sb_pages)) {
        if (first..=last).contains(&u64::from(sb)) {
            return range_hi.min(sb.saturating_add(1));
        }
        if first > u64::from(sb) {
            next = next.min(first as u32);
        }
    }
    next
}

#[must_use]
pub fn wbuf_has(spans: &[CSiftWbufSpan], sb: u32, sb_pages: u64) -> bool {
    spans
        .iter()
        .filter_map(|s| span_scale_blocks(s, sb_pages))
        .any(|(first, last)| (first..=last).contains(&u64::from(sb)))
}

/// The share of `nsb` scale blocks whose summaries answer exactly: no write buffer and no dead row in them.
#[must_use]
pub fn exact_share(vcaps: impl Iterator<Item = u32>, dead: f64, nsb: f64, sb_pages: u64) -> f64 {
    let wbuf: f64 = vcaps.map(|v| (f64::from(v) / sb_pages as f64).ceil()).sum();
    let dirty = wbuf + nsb * (1.0 - (-dead / nsb).exp());
    (1.0 - dirty / nsb).max(0.0)
}

/// The distinct values of a wide column in one unit, each padded to 8 bytes.
#[derive(Debug)]
pub struct WideDict {
    limit: usize,
    unit_rows: u32,
    codes: HashMap<Vec<u8>, u32>,
    offsets: Vec<u32>,
    bytes: Vec<u8>,
}

impl WideDict {
    #[must_use]
    pub fn new(limit: usize, unit_rows: u32) -> Self {
        Self { limit, unit_rows, codes: HashMap::with_capacity(64), offsets: vec![0], bytes: Vec::with_capacity(4096) }
    }

    pub fn intern(&mut self, value: &[u8], column: &str) -> Result<u32, SiftError> {
        if let Some(&code) = self.codes.get(value) {
            return Ok(code);
        }
        let end = self.bytes.len().saturating_add(value.len().max(1).next_multiple_of(8));
        if end > self.limit {
            return Err(SiftError::limit(
                format!(
                    "the distinct values of column \"{column}\" in the rows of one unit take more than {} bytes",
                    self.limit
                ),
                format!(
                    "A unit holds up to {} rows: values of a wide column that are that large and distinct cannot be read together.",
                    self.unit_rows
                ),
            ));
        }
        let code = self.len();
        self.bytes.extend_from_slice(value);
        self.bytes.resize(end, 0);
        self.offsets.push(end as u32);
        self.codes.insert(value.to_vec(), code);
        Ok(code)
    }

    #[must_use]
    pub fn len(&self) -> u32 {
        self.offsets.len() as u32 - 1
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn offsets(&self) -> &[u32] {
        &self.offsets
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

pub fn filter_offsets<E>(
    mask: &mut [u64; sift_abi::format::SIFT_OFFMASK_WORDS],
    mut visible: impl FnMut(u16) -> Result<bool, E>,
) -> Result<i32, E> {
    let mut left = 0;
    for (i, word) in mask.iter_mut().enumerate() {
        let mut pending = *word;
        while pending != 0 {
            let bit = pending.trailing_zeros();
            let offset = (i * 64 + bit as usize + 1) as u16;
            if visible(offset)? {
                left += 1;
            } else {
                *word &= !(1u64 << bit);
            }
            pending &= pending - 1;
        }
    }
    Ok(left)
}
