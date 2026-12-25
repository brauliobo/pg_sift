//! `0xC5` Columnar Chunk Codec mirroring `src/col/codec/{write,parse,codec,cold,filter,get}.c`.
//!
//! Supports all 11 node tags (`CONST`, `FORBIT`, `FORBYTE`, `DELTA`, `RLE`,
//! `DICT`, `ALP`, `WRAP`, `SCALE`, `DELTA_BYTE`, `BSS`), auto-selection
//! cascade encoding, cold-tier byte-plane/byte-delta selection, full / head /
//! range / selective / u32 / off32 / f8 decoding, and compressed range,
//! equality, IN, and membership filter pushdown.

mod cold;
mod decode;
mod encode;
mod filter;
mod parse;

use std::sync::Arc;

use sift_host::{Host, SiftError};

use crate::kernels::{bit_words, clear_tail, count_range, set_ones, set_zeros};
use crate::{
    CC_HDRLEN, CC_MAGIC, CC_MAXROWS, CC_NHDR, CC_TRAILER, CC_UPGRADE_HINT, CC_VERSION, CCF_OFF32,
    corrupt, read_u32_le, term_hash,
};

pub(crate) use cold::{wrap_choose, wrap_choose_scan};
pub(crate) use decode::{nd_i64, nd_u32};
pub(crate) use encode::enc_node;
pub use encode::encode_chunk;
pub(crate) use parse::parse_node_slice;

const CC_DBYTE_BLOCK: u32 = 1024;
const GATHER_RUN: usize = 16;

#[inline]
pub(super) fn le_u32(s: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(s[off..off + 4].try_into().unwrap_or([0; 4]))
}

#[inline]
pub(super) fn le_i64(s: &[u8], off: usize) -> i64 {
    i64::from_le_bytes(s[off..off + 8].try_into().unwrap_or([0; 8]))
}

/// Value domain stored in a `0xC5` chunk (`SiftCcKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum CcKind {
    Int = 0,
    F4 = 1,
    F8 = 2,
}

impl CcKind {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Int),
            1 => Some(Self::F4),
            2 => Some(Self::F8),
            _ => None,
        }
    }
}

/// On-disk node tags (`SIFT_CCN_*`). Tags `12..=31` are reserved; any unknown
/// tag yields `SiftError::Unsupported`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum CcTag {
    Const = 1,
    ForBit = 2,
    ForByte = 3,
    Delta = 4,
    Rle = 5,
    Dict = 6,
    Alp = 7,
    Wrap = 8,
    Scale = 9,
    DeltaByte = 10,
    Bss = 11,
}

impl CcTag {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Const),
            2 => Some(Self::ForBit),
            3 => Some(Self::ForByte),
            4 => Some(Self::Delta),
            5 => Some(Self::Rle),
            6 => Some(Self::Dict),
            7 => Some(Self::Alp),
            8 => Some(Self::Wrap),
            9 => Some(Self::Scale),
            10 => Some(Self::DeltaByte),
            11 => Some(Self::Bss),
            _ => None,
        }
    }
}

/// Stream role for compression cost weighting (`CcRole`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum CcRole {
    Hot,
    Cold,
}

/// Summary metadata populated by `encode_chunk` (`SiftCcInfo`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CcInfo {
    pub n: u32,
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    /// Root node tag (`8` when wrapped).
    pub tag: u8,
    /// Inner lightweight encoding tag underneath any wrapper.
    pub inner: u8,
    /// Total encoded blob length in bytes.
    pub bytes: u32,
}

/// Row-order monotonicity report from `CcChunk::order` (`sift_cc_order`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CcOrder {
    /// Non-decreasing in row order (`1`).
    Ascending,
    /// Non-increasing in row order (`-1`).
    Descending,
    /// Neither monotonic, but supports O(len) range decode (`2`).
    FastRange,
    /// Unordered / general cascade (`0`).
    Unordered,
}

impl CcOrder {
    #[inline]
    pub const fn as_i32(self) -> i32 {
        match self {
            Self::Ascending => 1,
            Self::Descending => -1,
            Self::FastRange => 2,
            Self::Unordered => 0,
        }
    }
}

/// Zero-copy backing storage for parsed nodes (borrowed from input blob or
/// shared from an unwrapped `WRAP` buffer).
#[derive(Clone, Debug)]
enum Backing<'a> {
    Borrowed(&'a [u8]),
    Owned(Arc<Vec<u8>>),
}

#[derive(Clone, Debug)]
pub(super) struct ByteRange<'a> {
    backing: Backing<'a>,
    start: usize,
    pub(super) len: usize,
}

impl<'a> ByteRange<'a> {
    pub(super) fn from_slice(s: &'a [u8]) -> Self {
        Self {
            backing: Backing::Borrowed(s),
            start: 0,
            len: s.len(),
        }
    }

    pub(super) fn from_owned(buf: Vec<u8>) -> Self {
        let len = buf.len();
        Self {
            backing: Backing::Owned(Arc::new(buf)),
            start: 0,
            len,
        }
    }

    pub(super) fn sub(&self, off: usize, len: usize) -> Result<Self, SiftError> {
        let end = off
            .checked_add(len)
            .ok_or_else(|| corrupt("node slice overflow"))?;
        if end > self.len {
            return Err(corrupt("node is truncated"));
        }
        Ok(Self {
            backing: self.backing.clone(),
            start: self.start + off,
            len,
        })
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[u8] {
        match &self.backing {
            Backing::Borrowed(b) => &b[self.start..self.start + self.len],
            Backing::Owned(b) => &b[self.start..self.start + self.len],
        }
    }
}

/// Parsed, validated codec node tree (`CcNode`).
#[derive(Debug)]
pub(crate) struct CcNode<'a> {
    pub(super) tag: CcTag,
    pub(super) kind: CcKind,
    pub(super) w: u8,
    pub(super) b: u8,
    pub(super) e: u8,
    pub(super) n: u32,
    pub(super) base: i64,
    pub(super) mind: i64,
    pub(super) dmin: i64,
    pub(super) dmax: i64,
    pub(super) nruns: u32,
    pub(super) d: u32,
    pub(super) nexc: u32,
    pub(super) words: Option<ByteRange<'a>>,
    pub(super) chk: Option<ByteRange<'a>>,
    pub(super) ekeys: Option<ByteRange<'a>>,
    pub(super) a: Option<Box<CcNode<'a>>>,
    pub(super) b_child: Option<Box<CcNode<'a>>>,
    pub(super) rstart: Vec<u32>,
    pub(super) dict: Vec<i64>,
    pub(super) pos: Vec<u32>,
}

impl<'a> CcNode<'a> {
    pub(super) fn new(tag: CcTag, kind: CcKind, n: u32) -> Self {
        Self {
            tag,
            kind,
            w: 0,
            b: 0,
            e: 0,
            n,
            base: 0,
            mind: 0,
            dmin: 0,
            dmax: 0,
            nruns: 0,
            d: 0,
            nexc: 0,
            words: None,
            chk: None,
            ekeys: None,
            a: None,
            b_child: None,
            rstart: Vec::new(),
            dict: Vec::new(),
            pos: Vec::new(),
        }
    }

    #[inline]
    pub(super) fn unwrap_node(&self) -> &Self {
        let mut cur = self;
        while cur.tag == CcTag::Wrap {
            if let Some(child) = &cur.a {
                cur = child;
            } else {
                break;
            }
        }
        cur
    }

    #[inline]
    pub(super) fn words_slice(&self) -> Result<&[u8], SiftError> {
        self.words
            .as_ref()
            .map(ByteRange::as_slice)
            .ok_or_else(|| corrupt("missing words buffer"))
    }

    #[inline]
    pub(super) fn chk_slice(&self) -> Result<&[u8], SiftError> {
        self.chk
            .as_ref()
            .map(ByteRange::as_slice)
            .ok_or_else(|| corrupt("missing checkpoint buffer"))
    }

    #[inline]
    pub(super) fn ekeys_slice(&self) -> Result<&[u8], SiftError> {
        self.ekeys
            .as_ref()
            .map(ByteRange::as_slice)
            .ok_or_else(|| corrupt("missing exception keys buffer"))
    }

    #[inline]
    pub(super) fn child_a(&self) -> Result<&Self, SiftError> {
        self.a
            .as_deref()
            .ok_or_else(|| corrupt("missing primary child node"))
    }

    #[inline]
    pub(super) fn child_b(&self) -> Result<&Self, SiftError> {
        self.b_child
            .as_deref()
            .ok_or_else(|| corrupt("missing secondary child node"))
    }
}

/// Opened and validated `0xC5` column chunk (`SiftCc`).
#[derive(Debug)]
pub struct CcChunk<'a> {
    kind: CcKind,
    n: u32,
    min: i64,
    max: i64,
    flags: u8,
    root: CcNode<'a>,
}

impl<'a> CcChunk<'a> {
    /// Opens and validates a `0xC5` chunk blob (`sift_cc_open`).
    pub fn open<H: Host>(blob: &'a [u8], verify: bool, host: &H) -> Result<Self, SiftError> {
        let min_len = CC_HDRLEN + CC_NHDR + CC_TRAILER;
        if blob.len() < min_len || (blob.len() & 7) != 0 || blob[0] != CC_MAGIC {
            return Err(corrupt("bad header or misaligned blob"));
        }
        if blob[1] != CC_VERSION {
            return Err(SiftError::unsupported(
                format!(
                    "column chunk has format version {}, this build reads {}",
                    blob[1], CC_VERSION
                ),
                CC_UPGRADE_HINT,
            ));
        }
        let kind = CcKind::from_u8(blob[2]).ok_or_else(|| corrupt("unknown value kind"))?;
        if verify {
            let payload_len = blob.len() - CC_TRAILER;
            let expected = le_u32(blob, payload_len);
            let actual = term_hash(&blob[..payload_len]);
            if actual != expected {
                return Err(corrupt("check word mismatch"));
            }
        }
        let hdr = &blob[..CC_HDRLEN];
        let flags = hdr[3];
        let n = le_u32(hdr, 4);
        let min = le_i64(hdr, 8);
        let max = le_i64(hdr, 16);
        if n > CC_MAXROWS || max < min {
            return Err(corrupt("row count or range out of bounds"));
        }
        let off32_flag = (flags & CCF_OFF32) != 0;
        let off32_actual = (max as u64).wrapping_sub(min as u64) <= u64::from(u32::MAX);
        if off32_flag != off32_actual {
            return Err(corrupt("offset flag contradicts the range"));
        }
        let body_len = blob.len() - CC_HDRLEN - CC_TRAILER;
        let body = ByteRange::from_slice(&blob[CC_HDRLEN..CC_HDRLEN + body_len]);
        let (root, used) = parse::parse_node(kind, body, n, 0, host)?;
        if used != body_len {
            return Err(corrupt("trailing bytes after the root node"));
        }
        Ok(Self {
            kind,
            n,
            min,
            max,
            flags,
            root,
        })
    }

    /// Opens a `0xC5` chunk verifying its declared row count before parsing
    /// (`sift_cc_open_rows`).
    pub fn open_rows<H: Host>(
        blob: &'a [u8],
        verify: bool,
        nrows: u32,
        host: &H,
    ) -> Result<Self, SiftError> {
        if blob.len() >= CC_HDRLEN {
            let declared = read_u32_le(blob, 4)?;
            if declared != nrows {
                return Err(corrupt(format!(
                    "the blob has {declared} values, the chunk {nrows}"
                )));
            }
        }
        Self::open(blob, verify, host)
    }

    #[inline]
    pub const fn kind(&self) -> CcKind {
        self.kind
    }

    #[inline]
    pub const fn nrows(&self) -> u32 {
        self.n
    }

    #[inline]
    pub const fn min(&self) -> i64 {
        self.min
    }

    #[inline]
    pub const fn max(&self) -> i64 {
        self.max
    }

    #[inline]
    pub const fn is_off32(&self) -> bool {
        (self.flags & CCF_OFF32) != 0
    }

    /// Root tag underneath any `WRAP` node (`sift_cc_tag`).
    #[inline]
    pub fn tag(&self) -> CcTag {
        self.root.unwrap_node().tag
    }

    /// Raw root tag (may be `CcTag::Wrap`).
    #[inline]
    pub const fn raw_tag(&self) -> CcTag {
        self.root.tag
    }

    /// Upper bound of `decode_off32` offsets (`sift_cc_off32_bound`).
    pub fn off32_bound(&self) -> u32 {
        let nd = self.root.unwrap_node();
        let off = u64::from((nd.base as u64).wrapping_sub(self.min as u64) as u32);
        let span = match nd.tag {
            CcTag::Const => 0u64,
            CcTag::ForBit => {
                if nd.w < 32 {
                    (1u64 << nd.w) - 1
                } else {
                    u64::from(u32::MAX)
                }
            }
            CcTag::ForByte => {
                if nd.b < 4 {
                    (1u64 << (8 * u32::from(nd.b))) - 1
                } else {
                    u64::from(u32::MAX)
                }
            }
            _ => return u32::MAX,
        };
        off.saturating_add(span).min(u64::from(u32::MAX)) as u32
    }

    /// Decodes all `n` keys into `dst[..n]` (`sift_cc_decode`).
    pub fn decode(&self, dst: &mut [i64]) -> Result<(), SiftError> {
        let n = self.n as usize;
        if dst.len() < n {
            return Err(corrupt("decode destination buffer too small"));
        }
        if n > 0 {
            decode::nd_i64(&self.root, &mut dst[..n])?;
        }
        Ok(())
    }

    /// Convenience helper returning all decoded keys as a `Vec<i64>`.
    pub fn decode_vec(&self) -> Result<Vec<i64>, SiftError> {
        let mut out = vec![0i64; self.n as usize];
        self.decode(&mut out)?;
        Ok(out)
    }

    /// Decodes the first `min(w, n)` keys into `dst` (`sift_cc_decode_head`).
    pub fn decode_head(&self, w: u32, dst: &mut [i64]) -> Result<(), SiftError> {
        let count = w.min(self.n) as usize;
        if dst.len() < count {
            return Err(corrupt("decode_head destination buffer too small"));
        }
        if count == 0 {
            return Ok(());
        }
        if count == self.n as usize {
            decode::nd_i64(&self.root, &mut dst[..count])
        } else {
            decode::nd_i64_head(&self.root, &mut dst[..count])
        }
    }

    /// Decodes low 32 bits of each key into `dst[..n]` (`sift_cc_decode_u32`).
    pub fn decode_u32(&self, dst: &mut [u32]) -> Result<(), SiftError> {
        let n = self.n as usize;
        if dst.len() < n {
            return Err(corrupt("decode_u32 destination buffer too small"));
        }
        if n > 0 {
            decode::nd_u32(&self.root, 0, &mut dst[..n])?;
        }
        Ok(())
    }

    /// Decodes `key - min` as `u32` when `CCF_OFF32` is set (`sift_cc_decode_off32`).
    pub fn decode_off32(&self, dst: &mut [u32]) -> Result<bool, SiftError> {
        if !self.is_off32() {
            return Ok(false);
        }
        let n = self.n as usize;
        if dst.len() < n {
            return Err(corrupt("decode_off32 destination buffer too small"));
        }
        if n > 0 {
            decode::nd_u32(&self.root, self.min, &mut dst[..n])?;
        }
        Ok(true)
    }

    /// Decodes an F4/F8 chunk directly to `f64` values (`sift_cc_decode_f8`).
    pub fn decode_f8(&self, dst: &mut [f64]) -> Result<(), SiftError> {
        let n = self.n as usize;
        if dst.len() < n {
            return Err(corrupt("decode_f8 destination buffer too small"));
        }
        if n > 0 {
            decode::nd_f8(&self.root, &mut dst[..n])?;
        }
        Ok(())
    }

    /// Decodes contiguous range `[start, start + dst.len())` (`sift_cc_decode_range`).
    pub fn decode_range(&self, start: u32, dst: &mut [i64]) -> Result<(), SiftError> {
        let len = u32::try_from(dst.len()).map_err(|_| corrupt("range of rows out of bounds"))?;
        if start > self.n || len > self.n - start {
            return Err(corrupt("range of rows out of bounds"));
        }
        if len > 0 {
            decode::cc_node_range(&self.root, start, dst)?;
        }
        Ok(())
    }

    /// Decodes one value at row `row` (`sift_cc_get`).
    pub fn get(&self, row: u32) -> Result<i64, SiftError> {
        self.check_row(row)?;
        decode::nd_get(&self.root, row)
    }

    /// Decodes rows at arbitrary selection positions `idx` into `dst` (`sift_cc_decode_sel`).
    pub fn decode_sel(&self, idx: &[u32], dst: &mut [i64]) -> Result<(), SiftError> {
        let m = idx.len();
        if dst.len() < m {
            return Err(corrupt("decode_sel destination buffer too small"));
        }
        if m == 0 {
            return Ok(());
        }
        if m > 1 && idx[m - 1].wrapping_sub(idx[0]) == (m - 1) as u32 {
            let mut k = 1usize;
            while k < m && idx[k] == idx[0].wrapping_add(k as u32) {
                k += 1;
            }
            if k == m {
                self.check_row(idx[0])?;
                self.check_row(idx[m - 1])?;
                return decode::cc_node_range(&self.root, idx[0], &mut dst[..m]);
            }
        }
        let factor = if decode::nd_has_delta(&self.root) {
            256u64
        } else {
            8u64
        };
        if (m as u64).saturating_mul(factor) > u64::from(self.n) {
            let mut all = vec![0i64; self.n as usize];
            decode::nd_i64(&self.root, &mut all)?;
            for (k, &row) in idx.iter().enumerate() {
                self.check_row(row)?;
                dst[k] = all[row as usize];
            }
            return Ok(());
        }
        let mut has_runs = false;
        let mut run_len = 1usize;
        for k in 0..m.saturating_sub(1) {
            if idx[k] < u32::MAX && idx[k + 1] == idx[k] + 1 {
                run_len += 1;
                if run_len >= GATHER_RUN {
                    has_runs = true;
                    break;
                }
            } else {
                run_len = 1;
            }
        }
        if !has_runs {
            for &row in idx {
                self.check_row(row)?;
            }
            return decode::nd_gather(&self.root, idx, &mut dst[..m]);
        }
        let mut k = 0usize;
        while k < m {
            let mut e = k + 1;
            while e < m && idx[e - 1] < u32::MAX && idx[e] == idx[e - 1] + 1 {
                e += 1;
            }
            self.check_row(idx[k])?;
            self.check_row(idx[e - 1])?;
            if e - k > 1 {
                decode::cc_node_range(&self.root, idx[k], &mut dst[k..e])?;
            } else {
                dst[k] = decode::nd_get(&self.root, idx[k])?;
            }
            k = e;
        }
        Ok(())
    }

    #[inline]
    fn check_row(&self, row: u32) -> Result<(), SiftError> {
        if row >= self.n {
            return Err(corrupt(format!(
                "row {row} is past the end of a chunk of {} rows",
                self.n
            )));
        }
        Ok(())
    }

    /// Monotonicity / fast-range classification (`sift_cc_order`).
    pub fn order(&self) -> CcOrder {
        let o = decode::nd_order(&self.root);
        let wide_span = (self.max as u64).wrapping_sub(self.min as u64) > (i64::MAX as u64);
        match o {
            CcOrder::Ascending | CcOrder::Descending if wide_span => CcOrder::FastRange,
            other => other,
        }
    }

    fn check_filter_bitmaps(
        &self,
        live: Option<&[u64]>,
        bits: &[u64],
        prefix: &str,
    ) -> Result<usize, SiftError> {
        let nw = bit_words(self.n);
        if bits.len() < nw {
            return Err(corrupt(format!("{prefix} output bitmap too small")));
        }
        if let Some(l) = live
            && l.len() < nw
        {
            return Err(corrupt(format!("{prefix} live bitmap too small")));
        }
        Ok(nw)
    }

    /// Compressed range filter `[lo, hi]` with optional live-row bitmask (`sift_cc_filter_live`).
    pub fn filter_live(
        &self,
        lo: i64,
        hi: i64,
        live: Option<&[u64]>,
        bits: &mut [u64],
    ) -> Result<(), SiftError> {
        let nw = self.check_filter_bitmaps(live, bits, "filter")?;
        if self.n == 0 {
            return Ok(());
        }
        if lo > hi || hi < self.min || lo > self.max {
            set_zeros(bits, self.n);
            Ok(())
        } else if lo <= self.min && hi >= self.max {
            set_ones(bits, self.n);
            Ok(())
        } else {
            filter::nd_filter(
                &self.root,
                lo,
                hi,
                self.min,
                self.is_off32(),
                live,
                &mut bits[..nw],
            )
        }
    }

    /// Compressed range filter `[lo, hi]` (`sift_cc_filter`).
    pub fn filter(&self, lo: i64, hi: i64, bits: &mut [u64]) -> Result<(), SiftError> {
        self.filter_live(lo, hi, None, bits)
    }

    /// Compressed equality filter `key == val`.
    pub fn filter_eq(
        &self,
        val: i64,
        live: Option<&[u64]>,
        bits: &mut [u64],
    ) -> Result<(), SiftError> {
        self.filter_live(val, val, live, bits)
    }

    /// Compressed membership filter for non-negative keys in `[0, nmember)`
    /// (`sift_cc_filter_member_live`).
    pub fn filter_member_live(
        &self,
        member: &[u64],
        nmember: u32,
        live: Option<&[u64]>,
        bits: &mut [u64],
    ) -> Result<(), SiftError> {
        let nw = self.check_filter_bitmaps(live, bits, "filter_member")?;
        if member.len() < bit_words(nmember) {
            return Err(corrupt("member bitmap too small for nmember"));
        }
        if self.n == 0 {
            return Ok(());
        }
        if self.max < 0 || self.min >= i64::from(nmember) {
            set_zeros(bits, self.n);
            Ok(())
        } else {
            filter::nd_member(&self.root, member, nmember, live, &mut bits[..nw])
        }
    }

    /// Compressed membership filter (`sift_cc_filter_member`).
    pub fn filter_member(
        &self,
        member: &[u64],
        nmember: u32,
        bits: &mut [u64],
    ) -> Result<(), SiftError> {
        self.filter_member_live(member, nmember, None, bits)
    }

    /// Compressed IN-list filter for arbitrary signed 64-bit targets.
    pub fn filter_in_live(
        &self,
        targets: &[i64],
        live: Option<&[u64]>,
        bits: &mut [u64],
    ) -> Result<(), SiftError> {
        let nw = self.check_filter_bitmaps(live, bits, "filter_in")?;
        if self.n == 0 {
            return Ok(());
        }
        set_zeros(bits, self.n);
        let mut sorted: Vec<i64> = targets
            .iter()
            .copied()
            .filter(|&v| v >= self.min && v <= self.max)
            .collect();
        if sorted.is_empty() {
            return Ok(());
        }
        sorted.sort_unstable();
        sorted.dedup();
        if sorted.len() == 1 {
            return self.filter_live(sorted[0], sorted[0], live, bits);
        }
        if let (Some(&first), Some(&last)) = (sorted.first(), sorted.last())
            && first >= 0
            && last < 65_536
        {
            let nmember = (last as u32) + 1;
            let mut mem = vec![0u64; bit_words(nmember)];
            for &v in &sorted {
                let idx = v as usize;
                mem[idx / 64] |= 1u64 << (idx % 64);
            }
            return self.filter_member_live(&mem, nmember, live, bits);
        }
        let nd = self.root.unwrap_node();
        if nd.tag == CcTag::Dict {
            let mut cb = vec![0u64; bit_words(nd.d)];
            let mut any = false;
            for (i, &dv) in nd.dict.iter().enumerate() {
                if sorted.binary_search(&dv).is_ok() {
                    cb[i / 64] |= 1u64 << (i % 64);
                    any = true;
                }
            }
            if !any {
                return Ok(());
            }
            return filter::nd_member(nd.child_b()?, &cb, nd.d, live, &mut bits[..nw]);
        }
        let mut tmp = vec![0u64; nw];
        for &v in &sorted {
            self.filter_live(v, v, live, &mut tmp)?;
            for (dst, &src) in bits[..nw].iter_mut().zip(tmp.iter()) {
                *dst |= src;
            }
        }
        clear_tail(bits, self.n);
        Ok(())
    }

    /// Compressed IN-list filter without a live bitmap.
    pub fn filter_in(&self, targets: &[i64], bits: &mut [u64]) -> Result<(), SiftError> {
        self.filter_in_live(targets, None, bits)
    }

    /// Returns `(selected_count, wrapping_i64_sum)` (`sift_cc_sum`).
    pub fn sum(&self, bits: Option<&[u64]>) -> Result<(u64, i64), SiftError> {
        let n = self.n;
        if n == 0 {
            return Ok((0, 0));
        }
        if let Some(b) = bits
            && b.len() < bit_words(n)
        {
            return Err(corrupt("sum bitmap too small"));
        }
        let nd = self.root.unwrap_node();
        let cnt = match bits {
            Some(b) => count_range(b, 0, n),
            None => u64::from(n),
        };
        let mut s = 0u64;
        match nd.tag {
            CcTag::Const => {
                s = cnt.wrapping_mul(nd.base as u64);
            }
            CcTag::Rle => {
                let mut rv = vec![0i64; nd.nruns as usize];
                decode::nd_i64(nd.child_a()?, &mut rv)?;
                for (r, &val) in rv.iter().enumerate().take(nd.nruns as usize) {
                    let r_cnt = match bits {
                        Some(b) => count_range(b, nd.rstart[r], nd.rstart[r + 1]),
                        None => u64::from(nd.rstart[r + 1] - nd.rstart[r]),
                    };
                    s = s.wrapping_add((val as u64).wrapping_mul(r_cnt));
                }
            }
            _ => {
                let mut all = vec![0i64; n as usize];
                decode::nd_i64(nd, &mut all)?;
                match bits {
                    Some(b) => {
                        for (i, &val) in all.iter().enumerate() {
                            if ((b[i / 64] >> (i % 64)) & 1) != 0 {
                                s = s.wrapping_add(val as u64);
                            }
                        }
                    }
                    None => {
                        for &val in &all {
                            s = s.wrapping_add(val as u64);
                        }
                    }
                }
            }
        }
        Ok((cnt, s as i64))
    }
}
