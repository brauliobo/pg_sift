use crate::c::CAbiHost;
use crate::codec_policy::SiftCcPolicy;
use crate::f2::storage::common::corrupt_data;

use sift_codec::{CcChunk, CcInfo, CcKind, CcPolicy, encode_chunk};
use sift_host::SiftError;
#[derive(Debug)]
pub struct RsCcHandle {
    pub chunk: CcChunk<'static>,
}
impl RsCcHandle {
    pub fn open(raw: &'static [u8], verify: bool, nrows: Option<u32>) -> Result<Box<Self>, SiftError> {
        if raw.is_empty() || (raw.as_ptr() as usize) & 7 != 0 {
            return Err(corrupt_data("invalid column chunk: bad header or misaligned blob"));
        }
        let chunk = match nrows {
            Some(nrows) => CcChunk::open_rows(raw, verify, nrows, &CAbiHost)?,
            None => CcChunk::open(raw, verify, &CAbiHost)?,
        };
        Ok(Box::new(Self { chunk }))
    }
    pub fn missing() -> SiftError {
        corrupt_data("null column chunk handle")
    }
    pub fn rows(&self) -> usize {
        self.chunk.nrows() as usize
    }
    pub fn filter_words(&self) -> usize {
        col_nwords(self.chunk.nrows())
    }
    pub fn decode_head(&self, w: u32, dst: &mut [i64]) -> Result<(), SiftError> {
        if dst.is_empty() {
            return Ok(());
        }
        self.chunk.decode_head(w, dst)
    }
    pub fn decode_u32(&self, dst: &mut [u32]) -> Result<(), SiftError> {
        if self.rows() == 0 { Ok(()) } else { self.chunk.decode_u32(dst) }
    }
    pub fn decode_f8(&self, dst: &mut [f64]) -> Result<(), SiftError> {
        if self.rows() == 0 { Ok(()) } else { self.chunk.decode_f8(dst) }
    }
    pub fn decode_off32(&self, dst: &mut [u32]) -> Result<bool, SiftError> {
        if self.rows() == 0 { Ok(self.chunk.is_off32()) } else { self.chunk.decode_off32(dst) }
    }
}
/// C-ABI mirror of `SiftCcInfo` in `src/col/hll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCcInfo {
    pub n: u32,
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub tag: u8,
    pub inner: u8,
    pub bytes: u32,
}
impl From<CcInfo> for CSiftCcInfo {
    fn from(i: CcInfo) -> Self {
        Self { n: i.n, min: i.min, max: i.max, nnull: i.nnull, tag: i.tag, inner: i.inner, bytes: i.bytes }
    }
}
#[inline]
pub(crate) const fn col_nwords(n: u32) -> usize {
    ((n as usize).div_ceil(512)) * 8
}
#[inline]
pub(crate) const fn bit_words(n: u32) -> usize {
    (n as usize).div_ceil(64)
}
#[inline]
fn kind_from_c(kind: i32) -> Result<CcKind, SiftError> {
    u8::try_from(kind)
        .ok()
        .and_then(CcKind::from_u8)
        .ok_or_else(|| SiftError::invalid(format!("invalid column chunk kind {kind}")))
}
pub fn sift_rs_cc_encode(
    kind: i32,
    keys: &[i64],
    nulls: Option<&[u64]>,
    pol: Option<&SiftCcPolicy>,
) -> Result<(Vec<u8>, CSiftCcInfo), SiftError> {
    let cc_kind = kind_from_c(kind)?;
    let policy = pol.copied().map_or_else(CcPolicy::auto, CcPolicy::from);
    let mut out = Vec::new();
    let info = encode_chunk(&mut out, cc_kind, keys, nulls, &policy, &CAbiHost)?;
    Ok((out, info.into()))
}
pub fn sift_rs_cc_decode(h: &RsCcHandle, dst: &mut [i64]) -> Result<(), SiftError> {
    if h.rows() == 0 {
        return Ok(());
    }
    h.chunk.decode(dst)
}
pub fn sift_rs_cc_decode_range(h: &RsCcHandle, start: u32, dst: &mut [i64]) -> Result<(), SiftError> {
    if dst.is_empty() {
        if start > h.chunk.nrows() {
            return Err(corrupt_data("invalid column chunk: range of rows out of bounds"));
        }
        return Ok(());
    }
    h.chunk.decode_range(start, dst)
}
pub fn sift_rs_cc_decode_sel(h: &RsCcHandle, idx: &[u32], dst: &mut [i64]) -> Result<(), SiftError> {
    if idx.is_empty() {
        return Ok(());
    }
    h.chunk.decode_sel(idx, dst)
}
fn run_cc_filter_live(
    h: &RsCcHandle,
    bits: &mut [u64],
    f: impl FnOnce(&mut [u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    if h.rows() == 0 {
        return Ok(());
    }
    let (used, padding) = bits.split_at_mut(bit_words(h.chunk.nrows()));
    f(used)?;
    padding.fill(0);
    Ok(())
}
pub fn sift_rs_cc_filter_live(h: &RsCcHandle, lo: i64, hi: i64, bits: &mut [u64]) -> Result<(), SiftError> {
    run_cc_filter_live(h, bits, |dst| h.chunk.filter_live(lo, hi, None, dst))
}
pub fn sift_rs_cc_filter_member_live(
    h: &RsCcHandle,
    member: &[u64],
    nmember: u32,
    bits: &mut [u64],
) -> Result<(), SiftError> {
    run_cc_filter_live(h, bits, |dst| h.chunk.filter_member_live(member, nmember, None, dst))
}
