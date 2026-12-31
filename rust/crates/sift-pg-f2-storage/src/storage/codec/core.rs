use crate::c::CAbiHost;
use crate::codec_policy::SiftCcPolicy;
use crate::f2::storage::common::corrupt_data;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::{CcChunk, CcInfo, CcKind, CcPolicy, encode_chunk};
use sift_host::SiftError;
#[derive(Debug)]
pub struct RsCcHandle {
    pub chunk: CcChunk<'static>,
}
impl RsCcHandle {
    /// Opens the column chunk at `blob`, which has `nrows` rows when those are given.
    ///
    /// # Safety
    /// `blob` is null, or `len` bytes that stay readable while the handle lives.
    pub unsafe fn open(blob: *const u8, len: usize, verify: bool, nrows: Option<u32>) -> Result<Box<Self>, SiftError> {
        if blob.is_null() || ((blob as usize) & 7) != 0 {
            return Err(corrupt_data("invalid column chunk: bad header or misaligned blob"));
        }
        let raw: &'static [u8] = unsafe { sift_pg_base::guard::opt_slice(blob, len) };
        let chunk = match nrows {
            Some(nrows) => CcChunk::open_rows(raw, verify, nrows, &CAbiHost)?,
            None => CcChunk::open(raw, verify, &CAbiHost)?,
        };
        Ok(Box::new(Self { chunk }))
    }
    pub fn missing() -> SiftError {
        corrupt_data("null column chunk handle")
    }
    /// # Safety
    /// `dst` has room for every row.
    unsafe fn decode_rows<T, R>(
        &self,
        dst: *mut T,
        decode: impl FnOnce(&CcChunk<'static>, &mut [T]) -> Result<R, SiftError>,
    ) -> Result<R, SiftError> {
        decode(&self.chunk, unsafe { sift_pg_base::guard::opt_slice_mut(dst, self.chunk.nrows() as usize) })
    }
    /// # Safety
    /// `dst` has room for `w` rows, or for every row when there are fewer.
    pub unsafe fn decode_head(&self, w: u32, dst: *mut i64) -> Result<(), SiftError> {
        let count = w.min(self.chunk.nrows()) as usize;
        if count == 0 {
            return Ok(());
        }
        self.chunk.decode_head(w, unsafe { sift_pg_base::guard::opt_slice_mut(dst, count) })
    }
    /// # Safety
    /// `dst` has room for every row.
    pub unsafe fn decode_u32(&self, dst: *mut u32) -> Result<(), SiftError> {
        if self.chunk.nrows() == 0 { Ok(()) } else { unsafe { self.decode_rows(dst, CcChunk::decode_u32) } }
    }
    /// # Safety
    /// `dst` has room for every row.
    pub unsafe fn decode_f8(&self, dst: *mut f64) -> Result<(), SiftError> {
        if self.chunk.nrows() == 0 { Ok(()) } else { unsafe { self.decode_rows(dst, CcChunk::decode_f8) } }
    }
    /// The rows as offsets of 32 bits. False when they do not fit.
    ///
    /// # Safety
    /// `dst` has room for every row.
    pub unsafe fn decode_off32(&self, dst: *mut u32) -> Result<bool, SiftError> {
        if self.chunk.nrows() == 0 {
            return Ok(self.chunk.is_off32());
        }
        unsafe { self.decode_rows(dst, CcChunk::decode_off32) }
    }
    /// The number and the sum of the rows set in `bits`, or of all rows when that is null.
    ///
    /// # Safety
    /// `bits` is null, or has a bit for every row.
    pub unsafe fn sum(&self, bits: *const u64) -> Result<(u64, i64), SiftError> {
        let n = self.chunk.nrows();
        let bits = (!bits.is_null() && n != 0).then(|| unsafe { sift_pg_base::guard::opt_slice(bits, bit_words(n)) });
        self.chunk.sum(bits)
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
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn export_vec_buf(buf: Vec<u8>, out_ptr: *mut *mut u8, out_len: *mut usize, out_cap: *mut usize) {
    unsafe { crate::guard::export_vec_parts(buf, out_ptr, out_len, out_cap) };
}
pub unsafe fn sift_rs_cc_buf_free(ptr: *mut u8, len: usize, cap: usize) {
    drop(unsafe { sift_pg_base::guard::reclaim_vec(ptr, len, cap) });
}
#[derive(Debug)]
pub struct SiftRsCcEncodeArgs {
    pub kind: i32,
    pub keys: *const i64,
    pub n: u32,
    pub nulls: *const u64,
    pub pol: *const SiftCcPolicy,
    pub info: *mut CSiftCcInfo,
}
pub unsafe fn sift_rs_cc_encode(
    SiftRsCcEncodeArgs { kind, keys, n, nulls, pol, info }: SiftRsCcEncodeArgs,
) -> Result<Vec<u8>, SiftError> {
    unsafe {
        let cc_kind = kind_from_c(kind)?;
        let key_slice = if n == 0 {
            &[]
        } else if keys.is_null() {
            return Err(SiftError::invalid("sift_cc_encode: null keys pointer"));
        } else {
            sift_pg_base::guard::opt_slice(keys, n as usize)
        };
        let null_slice =
            if nulls.is_null() || n == 0 { None } else { Some(sift_pg_base::guard::opt_slice(nulls, bit_words(n))) };
        let policy = if pol.is_null() { CcPolicy::auto() } else { CcPolicy::from(*pol) };
        let mut out = Vec::new();
        let cc_info = encode_chunk(&mut out, cc_kind, key_slice, null_slice, &policy, &CAbiHost)?;
        if !info.is_null() {
            ptr::write(info, CSiftCcInfo::from(cc_info));
        }
        Ok(out)
    }
}
pub unsafe fn sift_rs_cc_open(
    blob: *const u8,
    len: usize,
    verify: bool,
    check_nrows: bool,
    nrows: u32,
    out_cc: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            if out_cc.is_null() {
                return Err(SiftError::invalid("sift_cc_open: null output pointer"));
            }
            *out_cc = Box::into_raw(RsCcHandle::open(blob, len, verify, check_nrows.then_some(nrows))?).cast();
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_cc_drop(ptr: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(ptr.cast::<RsCcHandle>()) };
}
#[inline]
unsafe fn handle_ref<'a>(p: *const RsCcHandle) -> Result<&'a RsCcHandle, SiftError> {
    if p.is_null() {
        return Err(RsCcHandle::missing());
    }
    Ok(unsafe { &*p })
}
pub unsafe fn sift_rs_cc_min(p: *const RsCcHandle) -> i64 {
    unsafe { p.as_ref() }.map_or(0, |h| h.chunk.min())
}
pub unsafe fn sift_rs_cc_max(p: *const RsCcHandle) -> i64 {
    unsafe { p.as_ref() }.map_or(0, |h| h.chunk.max())
}
pub unsafe fn sift_rs_cc_decode(p: *const c_void, dst: *mut i64) -> Result<(), sift_host::SiftError> {
    let h = unsafe { handle_ref(p.cast())? };
    let n = h.chunk.nrows() as usize;
    if n == 0 {
        return Ok(());
    }
    h.chunk.decode(unsafe { sift_pg_base::guard::opt_slice_mut(dst, n) })
}
pub unsafe fn sift_rs_cc_decode_range(
    p: *const c_void,
    start: u32,
    n: u32,
    dst: *mut i64,
) -> Result<(), sift_host::SiftError> {
    let h = unsafe { handle_ref(p.cast())? };
    if n == 0 {
        if start > h.chunk.nrows() {
            return Err(corrupt_data("invalid column chunk: range of rows out of bounds"));
        }
        return Ok(());
    }
    h.chunk.decode_range(start, unsafe { sift_pg_base::guard::opt_slice_mut(dst, n as usize) })
}
pub unsafe fn sift_rs_cc_decode_sel(
    p: *const c_void,
    idx: *const u32,
    m: u32,
    dst: *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = handle_ref(p.cast())?;
        if m == 0 {
            return Ok(());
        }
        let (idxs, out) =
            (sift_pg_base::guard::opt_slice(idx, m as usize), sift_pg_base::guard::opt_slice_mut(dst, m as usize));
        h.chunk.decode_sel(idxs, out)
    }
}
pub unsafe fn sift_rs_cc_get(p: *const c_void, row: u32, out_key: *mut i64, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let h = handle_ref(p.cast())?;
            let val = h.chunk.get(row)?;
            sift_pg_base::guard::write_opt(out_key, val);
            Ok(())
        })
    }
}
unsafe fn run_cc_filter_live(
    p: *const RsCcHandle,
    live: *const u64,
    bits: *mut u64,
    f: impl FnOnce(&RsCcHandle, Option<&[u64]>, &mut [u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let h = handle_ref(p.cast())?;
        let n = h.chunk.nrows();
        if n == 0 {
            return Ok(());
        }
        let total_w = col_nwords(n);
        let used_w = bit_words(n);
        let out = sift_pg_base::guard::opt_slice_mut(bits, total_w);
        let live_s = (!live.is_null()).then(|| sift_pg_base::guard::opt_slice(live, used_w));
        f(h, live_s, &mut out[..used_w])?;
        if used_w < total_w {
            out[used_w..].fill(0);
        }
        Ok(())
    }
}
pub unsafe fn cc_filter_live_direct(
    p: *const c_void,
    lo: i64,
    hi: i64,
    live: *const u64,
    bits: *mut u64,
) -> Result<(), SiftError> {
    unsafe { run_cc_filter_live(p.cast(), live, bits, |h, live_s, dst| h.chunk.filter_live(lo, hi, live_s, dst)) }
}
pub use self::cc_filter_live_direct as sift_rs_cc_filter_live;
pub unsafe fn sift_rs_cc_filter_member_live(
    p: *const c_void,
    member: *const u64,
    nmember: u32,
    live: *const u64,
    bits: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mem_w = bit_words(nmember);
        let mem_s = crate::guard::opt_slice(member, mem_w);
        run_cc_filter_live(p.cast(), live, bits, |h, live_s, dst| {
            h.chunk.filter_member_live(mem_s, nmember, live_s, dst)
        })
    }
}
