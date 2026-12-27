use crate::c::CAbiHost;
use crate::codec_policy::SiftCcPolicy;
use crate::f2::storage::common::corrupt_data;
use core::ffi::c_void;
use core::{ptr, slice};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::{CcChunk, CcInfo, CcKind, CcPolicy, encode_chunk};
use sift_host::SiftError;
#[derive(Debug)]
pub struct RsCcHandle {
    pub chunk: CcChunk<'static>,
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
        Self {
            n: i.n,
            min: i.min,
            max: i.max,
            nnull: i.nnull,
            tag: i.tag,
            inner: i.inner,
            bytes: i.bytes,
        }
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
        .ok_or_else(|| SiftError::InvalidParam {
            msg: format!("invalid column chunk kind {kind}"),
        })
}
pub(crate) unsafe fn export_vec_buf(
    buf: Vec<u8>,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) {
    unsafe { crate::guard::export_vec_parts(buf, out_ptr, out_len, out_cap) };
}
pub unsafe fn sift_rs_cc_buf_free(ptr: *mut u8, len: usize, cap: usize) {
    if !ptr.is_null() && cap > 0 {
        drop(unsafe { Vec::from_raw_parts(ptr, len, cap) });
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_cc_encode(
    kind: i32,
    keys: *const i64,
    n: u32,
    nulls: *const u64,
    pol: *const SiftCcPolicy,
    info: *mut CSiftCcInfo,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cc_kind = kind_from_c(kind)?;
        let key_slice = if n == 0 {
            &[]
        } else if keys.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_cc_encode: null keys pointer".to_owned(),
            });
        } else {
            slice::from_raw_parts(keys, n as usize)
        };
        let null_slice = if nulls.is_null() || n == 0 {
            None
        } else {
            Some(slice::from_raw_parts(nulls, bit_words(n)))
        };
        let policy = if pol.is_null() {
            CcPolicy::auto()
        } else {
            CcPolicy::from(*pol)
        };
        let mut out = Vec::new();
        let cc_info = encode_chunk(&mut out, cc_kind, key_slice, null_slice, &policy, &CAbiHost)?;
        if !info.is_null() {
            ptr::write(info, CSiftCcInfo::from(cc_info));
        }
        export_vec_buf(out, out_ptr, out_len, out_cap);
        Ok(())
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
        let _f = || {
            if out_cc.is_null() {
                return Err(SiftError::InvalidParam {
                    msg: "sift_cc_open: null output pointer".to_owned(),
                });
            }
            if blob.is_null() || ((blob as usize) & 7) != 0 {
                return Err(corrupt_data(
                    "invalid column chunk: bad header or misaligned blob",
                ));
            }
            let raw: &'static [u8] = slice::from_raw_parts(blob, len);
            let chunk = if check_nrows {
                CcChunk::open_rows(raw, verify, nrows, &CAbiHost)?
            } else {
                CcChunk::open(raw, verify, &CAbiHost)?
            };
            let handle = Box::into_raw(Box::new(RsCcHandle { chunk }));
            *out_cc = handle.cast::<c_void>();
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_cc_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        drop(unsafe { Box::from_raw(ptr.cast::<RsCcHandle>()) });
    }
}
#[inline]
unsafe fn handle_ref<'a>(p: *const c_void) -> Result<&'a RsCcHandle, SiftError> {
    if p.is_null() {
        return Err(corrupt_data("null column chunk handle"));
    }
    Ok(unsafe { &*p.cast::<RsCcHandle>() })
}
pub unsafe fn sift_rs_cc_kind(p: *const c_void) -> i32 {
    unsafe { p.cast::<RsCcHandle>().as_ref() }.map_or(0, |h| h.chunk.kind() as i32)
}
pub unsafe fn sift_rs_cc_nrows(p: *const c_void) -> u32 {
    unsafe { p.cast::<RsCcHandle>().as_ref() }.map_or(0, |h| h.chunk.nrows())
}
pub unsafe fn sift_rs_cc_min(p: *const c_void) -> i64 {
    unsafe { p.cast::<RsCcHandle>().as_ref() }.map_or(0, |h| h.chunk.min())
}
pub unsafe fn sift_rs_cc_max(p: *const c_void) -> i64 {
    unsafe { p.cast::<RsCcHandle>().as_ref() }.map_or(0, |h| h.chunk.max())
}
pub unsafe fn sift_rs_cc_tag(p: *const c_void) -> u8 {
    unsafe { p.cast::<RsCcHandle>().as_ref() }.map_or(0, |h| h.chunk.tag() as u8)
}
pub unsafe fn sift_rs_cc_order(p: *const c_void) -> i32 {
    unsafe { p.cast::<RsCcHandle>().as_ref() }.map_or(0, |h| h.chunk.order().as_i32())
}
pub unsafe fn sift_rs_cc_decode(
    p: *const c_void,
    dst: *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = handle_ref(p)?;
        let n = h.chunk.nrows() as usize;
        if n == 0 {
            return Ok(());
        }
        h.chunk.decode(slice::from_raw_parts_mut(dst, n))
    }
}
pub unsafe fn sift_rs_cc_decode_head(
    p: *const c_void,
    w: u32,
    dst: *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = handle_ref(p)?;
        let count = w.min(h.chunk.nrows()) as usize;
        if count == 0 {
            return Ok(());
        }
        h.chunk
            .decode_head(w, slice::from_raw_parts_mut(dst, count))
    }
}
pub unsafe fn sift_rs_cc_decode_u32(
    p: *const c_void,
    dst: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = handle_ref(p)?;
        let n = h.chunk.nrows() as usize;
        if n == 0 {
            return Ok(());
        }
        h.chunk.decode_u32(slice::from_raw_parts_mut(dst, n))
    }
}
pub unsafe fn sift_rs_cc_decode_f8(
    p: *const c_void,
    dst: *mut f64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = handle_ref(p)?;
        let n = h.chunk.nrows() as usize;
        if n == 0 {
            return Ok(());
        }
        h.chunk.decode_f8(slice::from_raw_parts_mut(dst, n))
    }
}
pub unsafe fn sift_rs_cc_decode_off32(
    p: *const c_void,
    dst: *mut u32,
    fits_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = handle_ref(p)?;
        let n = h.chunk.nrows() as usize;
        let fits = if n == 0 {
            h.chunk.is_off32()
        } else {
            let out = slice::from_raw_parts_mut(dst, n);
            h.chunk.decode_off32(out)?
        };
        sift_pg_base::guard::write_opt(fits_out, fits);
        Ok(())
    }
}
pub unsafe fn sift_rs_cc_decode_range(
    p: *const c_void,
    start: u32,
    n: u32,
    dst: *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = handle_ref(p)?;
        if n == 0 {
            if start > h.chunk.nrows() {
                return Err(corrupt_data(
                    "invalid column chunk: range of rows out of bounds",
                ));
            }
            return Ok(());
        }
        h.chunk
            .decode_range(start, slice::from_raw_parts_mut(dst, n as usize))
    }
}
pub unsafe fn sift_rs_cc_decode_sel(
    p: *const c_void,
    idx: *const u32,
    m: u32,
    dst: *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = handle_ref(p)?;
        if m == 0 {
            return Ok(());
        }
        let (idxs, out) = (
            slice::from_raw_parts(idx, m as usize),
            slice::from_raw_parts_mut(dst, m as usize),
        );
        h.chunk.decode_sel(idxs, out)
    }
}
pub unsafe fn sift_rs_cc_get(
    p: *const c_void,
    row: u32,
    out_key: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let h = handle_ref(p)?;
            let val = h.chunk.get(row)?;
            sift_pg_base::guard::write_opt(out_key, val);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
unsafe fn run_cc_filter_live(
    p: *const c_void,
    live: *const u64,
    bits: *mut u64,
    f: impl FnOnce(&RsCcHandle, Option<&[u64]>, &mut [u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let h = handle_ref(p)?;
        let n = h.chunk.nrows();
        if n == 0 {
            return Ok(());
        }
        let total_w = col_nwords(n);
        let used_w = bit_words(n);
        let out = slice::from_raw_parts_mut(bits, total_w);
        let live_s = (!live.is_null()).then(|| slice::from_raw_parts(live, used_w));
        f(h, live_s, &mut out[..used_w])?;
        if used_w < total_w {
            out[used_w..].fill(0);
        }
        Ok(())
    }
}
pub(crate) unsafe fn cc_filter_live_direct(
    p: *const c_void,
    lo: i64,
    hi: i64,
    live: *const u64,
    bits: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        run_cc_filter_live(p, live, bits, |h, live_s, dst| {
            h.chunk.filter_live(lo, hi, live_s, dst)
        })
    }
}
pub unsafe fn sift_rs_cc_filter_live(
    p: *const c_void,
    lo: i64,
    hi: i64,
    live: *const u64,
    bits: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { cc_filter_live_direct(p, lo, hi, live, bits) }
}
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
        run_cc_filter_live(p, live, bits, |h, live_s, dst| {
            h.chunk.filter_member_live(mem_s, nmember, live_s, dst)
        })
    }
}
pub unsafe fn sift_rs_cc_sum(
    p: *const c_void,
    bits: *const u64,
    sum_out: &mut i64,
    count_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = handle_ref(p)?;
        let n = h.chunk.nrows();
        let bit_s = if bits.is_null() || n == 0 {
            None
        } else {
            Some(slice::from_raw_parts(bits, bit_words(n)))
        };
        let (cnt, sum) = h.chunk.sum(bit_s)?;
        *sum_out = sum;
        *count_out = cnt;
        Ok(())
    }
}
