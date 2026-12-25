//! C-ABI FFI exports for the `0xC5` columnar chunk codec
//! (`src/col/codec/{codec,parse,write,cold,filter,get,a}.c`), backed by
//! `sift-codec` + `CAbiHost`.

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::{
    CcChunk, CcInfo, CcKind, CcPolicy, CcScanTerms, encode_chunk, scan_lz4, scan_terms,
};
use sift_host::SiftError;

use crate::c_host::CAbiHost;
use crate::codec_policy::SiftCcPolicy;
use crate::ffi_guard;
use crate::flip3_f2_storage::corrupt_data;

/// Opaque Rust chunk handle held inside C `SiftCc`.
#[derive(Debug)]
pub struct RsCcHandle {
    pub chunk: CcChunk<'static>,
}

/// C-ABI mirror of `SiftCcInfo` in `src/col/codec/codec.h`.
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

/// C-ABI mirror of `SiftCcScanTerms` in `src/col/codec/codec.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCcScanTerms {
    pub zipb: f64,
    pub lipb: f64,
    pub speedup: f64,
    pub growth: f64,
    pub benefit: f64,
    pub cost: f64,
}

#[inline]
const fn col_nwords(n: u32) -> usize {
    ((n as usize).div_ceil(512)) * 8
}

#[inline]
const fn bit_words(n: u32) -> usize {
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

/// Transfers an owned `Vec<u8>` buffer to C via `(ptr, len, cap)` to be freed
/// with [`sift_rs_cc_buf_free`].
pub(crate) unsafe fn export_vec_buf(
    buf: Vec<u8>,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) {
    // SAFETY: caller provides valid writable out pointers.
    unsafe { crate::guard::export_vec_parts(buf, out_ptr, out_len, out_cap) };
}

/// Frees a byte buffer returned by `sift_rs_cc_encode*`.
///
/// # Safety
/// `(ptr, len, cap)` must have been produced by `export_vec_buf` and freed at most once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_buf_free(ptr: *mut u8, len: usize, cap: usize) {
    if !ptr.is_null() && cap > 0 {
        // SAFETY: reconstructs the exact Vec forgotten in `export_vec_buf`.
        drop(unsafe { Vec::from_raw_parts(ptr, len, cap) });
    }
}

/// Computes the LZ4-vs-zstd scan cost terms (`sift_cc_scan_terms`).
///
/// # Safety
/// `t` must point to writable `SiftCcScanTerms`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_scan_terms(z: f64, l: f64, raw: f64, t: *mut CSiftCcScanTerms) {
    if t.is_null() {
        return;
    }
    let st: CcScanTerms = scan_terms(z, l, raw);
    // SAFETY: caller guarantees `t` is writable.
    unsafe {
        ptr::write(
            t,
            CSiftCcScanTerms {
                zipb: st.zipb,
                lipb: st.lipb,
                speedup: st.speedup,
                growth: st.growth,
                benefit: st.benefit,
                cost: st.cost,
            },
        );
    }
}

/// Returns true when LZ4 beats zstd under the string-scan cost rule (`sift_cc_scan_lz4`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_cc_scan_lz4(zlen: usize, llen: usize, rawlen: usize) -> bool {
    scan_lz4(zlen, llen, rawlen)
}

/// Encodes `keys[0..n)` into a newly allocated `0xC5` chunk blob.
///
/// # Safety
/// `keys` holds `n` readable i64s when `n > 0`; `nulls` is null or holds `ceil(n/64)` u64s;
/// `pol` is null or valid `SiftCcPolicy`; `out_ptr`/`out_len`/`out_cap` are valid writable pointers;
/// `info` and `err` are null or valid writable pointers.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_encode(
    kind: i32,
    keys: *const i64,
    n: u32,
    nulls: *const u64,
    pol: *const SiftCcPolicy,
    info: *mut CSiftCcInfo,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cc_kind = kind_from_c(kind)?;
        let key_slice = if n == 0 {
            &[]
        } else if keys.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_cc_encode: null keys pointer".to_owned(),
            });
        } else {
            // SAFETY: caller guarantees `keys` holds `n` readable i64s.
            unsafe { slice::from_raw_parts(keys, n as usize) }
        };
        let null_slice = if nulls.is_null() || n == 0 {
            None
        } else {
            // SAFETY: caller guarantees `nulls` holds `ceil(n/64)` readable u64s.
            Some(unsafe { slice::from_raw_parts(nulls, bit_words(n)) })
        };
        let policy = if pol.is_null() {
            CcPolicy::auto()
        } else {
            // SAFETY: caller guarantees `pol` is valid.
            CcPolicy::from(unsafe { *pol })
        };
        let mut out = Vec::new();
        let cc_info = encode_chunk(&mut out, cc_kind, key_slice, null_slice, &policy, &CAbiHost)?;
        if !info.is_null() {
            // SAFETY: caller guarantees `info` is writable.
            unsafe { ptr::write(info, CSiftCcInfo::from(cc_info)) };
        }
        // SAFETY: caller guarantees `out_ptr`, `out_len`, `out_cap` are writable.
        unsafe { export_vec_buf(out, out_ptr, out_len, out_cap) };
        Ok(())
    })
}

/// Opens and validates a `0xC5` chunk blob into an opaque `RsCcHandle`.
///
/// The caller MUST keep `blob[..len]` alive until [`sift_rs_cc_drop`] is called.
///
/// # Safety
/// `blob` must be valid for `len` bytes for the lifetime of the handle;
/// `out_cc` must be writable; `err` is null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_open(
    blob: *const u8,
    len: usize,
    verify: bool,
    check_nrows: bool,
    nrows: u32,
    out_cc: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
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
        // SAFETY: caller guarantees `blob` stays valid for `len` bytes until `sift_rs_cc_drop`.
        let raw: &'static [u8] = unsafe { slice::from_raw_parts(blob, len) };
        let chunk = if check_nrows {
            CcChunk::open_rows(raw, verify, nrows, &CAbiHost)?
        } else {
            CcChunk::open(raw, verify, &CAbiHost)?
        };
        let handle = Box::into_raw(Box::new(RsCcHandle { chunk }));
        // SAFETY: `out_cc` validated non-null.
        unsafe { *out_cc = handle.cast::<c_void>() };
        Ok(())
    })
}

/// Drops an `RsCcHandle` created by [`sift_rs_cc_open`].
///
/// # Safety
/// `ptr` must be null or a live handle returned by `sift_rs_cc_open` and dropped at most once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was produced by `Box::into_raw(Box::new(RsCcHandle { .. }))`.
        drop(unsafe { Box::from_raw(ptr.cast::<RsCcHandle>()) });
    }
}

#[inline]
unsafe fn handle_ref<'a>(p: *const c_void) -> Result<&'a RsCcHandle, SiftError> {
    if p.is_null() {
        return Err(corrupt_data("null column chunk handle"));
    }
    // SAFETY: caller guarantees `p` points to a live `RsCcHandle`.
    Ok(unsafe { &*p.cast::<RsCcHandle>() })
}

/// # Safety
/// `p` must point to a live `RsCcHandle`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_kind(p: *const c_void) -> i32 {
    // SAFETY: caller passes a valid handle.
    unsafe { p.cast::<RsCcHandle>().as_ref() }.map_or(0, |h| h.chunk.kind() as i32)
}

/// # Safety
/// `p` must point to a live `RsCcHandle`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_nrows(p: *const c_void) -> u32 {
    // SAFETY: caller passes a valid handle.
    unsafe { p.cast::<RsCcHandle>().as_ref() }.map_or(0, |h| h.chunk.nrows())
}

/// # Safety
/// `p` must point to a live `RsCcHandle`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_min(p: *const c_void) -> i64 {
    // SAFETY: caller passes a valid handle.
    unsafe { p.cast::<RsCcHandle>().as_ref() }.map_or(0, |h| h.chunk.min())
}

/// # Safety
/// `p` must point to a live `RsCcHandle`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_max(p: *const c_void) -> i64 {
    // SAFETY: caller passes a valid handle.
    unsafe { p.cast::<RsCcHandle>().as_ref() }.map_or(0, |h| h.chunk.max())
}

/// # Safety
/// `p` must point to a live `RsCcHandle`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_tag(p: *const c_void) -> u8 {
    // SAFETY: caller passes a valid handle.
    unsafe { p.cast::<RsCcHandle>().as_ref() }.map_or(0, |h| h.chunk.tag() as u8)
}

/// # Safety
/// `p` must point to a live `RsCcHandle`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_order(p: *const c_void) -> i32 {
    // SAFETY: caller passes a valid handle.
    unsafe { p.cast::<RsCcHandle>().as_ref() }.map_or(0, |h| h.chunk.order().as_i32())
}

/// # Safety
/// `p` must point to a live `RsCcHandle`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_off32_bound(p: *const c_void) -> u32 {
    // SAFETY: caller passes a valid handle.
    unsafe { p.cast::<RsCcHandle>().as_ref() }.map_or(u32::MAX, |h| h.chunk.off32_bound())
}

/// # Safety
/// `p` is a live `RsCcHandle`; `dst` holds `nrows` writable i64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_decode(
    p: *const c_void,
    dst: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validated by `handle_ref`.
        let h = unsafe { handle_ref(p)? };
        let n = h.chunk.nrows() as usize;
        if n == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees `dst` has at least `n` writable slots.
        h.chunk.decode(unsafe { slice::from_raw_parts_mut(dst, n) })
    })
}

/// # Safety
/// `p` is a live `RsCcHandle`; `dst` holds `min(w, nrows)` writable i64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_decode_head(
    p: *const c_void,
    w: u32,
    dst: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validated by `handle_ref`.
        let h = unsafe { handle_ref(p)? };
        let count = w.min(h.chunk.nrows()) as usize;
        if count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees `dst` has at least `count` writable slots.
        h.chunk
            .decode_head(w, unsafe { slice::from_raw_parts_mut(dst, count) })
    })
}

/// # Safety
/// `p` is a live `RsCcHandle`; `dst` holds `nrows` writable u32s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_decode_u32(
    p: *const c_void,
    dst: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validated by `handle_ref`.
        let h = unsafe { handle_ref(p)? };
        let n = h.chunk.nrows() as usize;
        if n == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees `dst` has at least `n` writable slots.
        h.chunk
            .decode_u32(unsafe { slice::from_raw_parts_mut(dst, n) })
    })
}

/// # Safety
/// `p` is a live `RsCcHandle`; `dst` holds `nrows` writable f64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_decode_f8(
    p: *const c_void,
    dst: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validated by `handle_ref`.
        let h = unsafe { handle_ref(p)? };
        let n = h.chunk.nrows() as usize;
        if n == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees `dst` has at least `n` writable slots.
        h.chunk
            .decode_f8(unsafe { slice::from_raw_parts_mut(dst, n) })
    })
}

/// # Safety
/// `p` is a live `RsCcHandle`; `dst` holds `nrows` writable u32s; `fits_out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_decode_off32(
    p: *const c_void,
    dst: *mut u32,
    fits_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validated by `handle_ref`.
        let h = unsafe { handle_ref(p)? };
        let n = h.chunk.nrows() as usize;
        let fits = if n == 0 {
            h.chunk.is_off32()
        } else {
            // SAFETY: caller guarantees `dst` has at least `n` writable slots.
            let out = unsafe { slice::from_raw_parts_mut(dst, n) };
            h.chunk.decode_off32(out)?
        };
        if !fits_out.is_null() {
            // SAFETY: caller guarantees `fits_out` is writable.
            unsafe { *fits_out = fits };
        }
        Ok(())
    })
}

/// # Safety
/// `p` is a live `RsCcHandle`; `dst` holds `n` writable i64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_decode_range(
    p: *const c_void,
    start: u32,
    n: u32,
    dst: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validated by `handle_ref`.
        let h = unsafe { handle_ref(p)? };
        if n == 0 {
            if start > h.chunk.nrows() {
                return Err(corrupt_data(
                    "invalid column chunk: range of rows out of bounds",
                ));
            }
            return Ok(());
        }
        // SAFETY: caller guarantees `dst` holds `n` writable i64s.
        h.chunk
            .decode_range(start, unsafe { slice::from_raw_parts_mut(dst, n as usize) })
    })
}

/// # Safety
/// `p` is a live `RsCcHandle`; `idx` and `dst` hold `m` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_decode_sel(
    p: *const c_void,
    idx: *const u32,
    m: u32,
    dst: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validated by `handle_ref`.
        let h = unsafe { handle_ref(p)? };
        if m == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees `idx` and `dst` hold `m` entries.
        let idxs = unsafe { slice::from_raw_parts(idx, m as usize) };
        // SAFETY: caller guarantees `dst` holds `m` writable i64s.
        let out = unsafe { slice::from_raw_parts_mut(dst, m as usize) };
        h.chunk.decode_sel(idxs, out)
    })
}

/// # Safety
/// `p` is a live `RsCcHandle`; `out_key` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_get(
    p: *const c_void,
    row: u32,
    out_key: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validated by `handle_ref`.
        let h = unsafe { handle_ref(p)? };
        let val = h.chunk.get(row)?;
        if !out_key.is_null() {
            // SAFETY: caller guarantees `out_key` is writable.
            unsafe { *out_key = val };
        }
        Ok(())
    })
}

unsafe fn run_cc_filter_live(
    p: *const c_void,
    live: *const u64,
    bits: *mut u64,
    f: impl FnOnce(&RsCcHandle, Option<&[u64]>, &mut [u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    // SAFETY: validated by `handle_ref`.
    let h = unsafe { handle_ref(p)? };
    let n = h.chunk.nrows();
    if n == 0 {
        return Ok(());
    }
    let total_w = col_nwords(n);
    let used_w = bit_words(n);
    // SAFETY: caller guarantees `bits` holds `SIFT_COL_NWORDS(n)` writable u64s.
    let out = unsafe { slice::from_raw_parts_mut(bits, total_w) };
    let live_s = (!live.is_null()).then(|| {
        // SAFETY: caller guarantees `live` holds `ceil(n/64)` readable u64s.
        unsafe { slice::from_raw_parts(live, used_w) }
    });
    f(h, live_s, &mut out[..used_w])?;
    if used_w < total_w {
        out[used_w..].fill(0);
    }
    Ok(())
}

/// Direct in-crate `CcChunk::filter_live` without FFI `catch_unwind` or `SiftErrBuf`.
///
/// # Safety
/// `p` is a live `RsCcHandle`; `live` is null or has `ceil(n/64)` words; `bits` has `SIFT_COL_NWORDS(n)` words.
pub(crate) unsafe fn cc_filter_live_direct(
    p: *const c_void,
    lo: i64,
    hi: i64,
    live: *const u64,
    bits: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: forwarded to `run_cc_filter_live`.
    unsafe {
        run_cc_filter_live(p, live, bits, |h, live_s, dst| {
            h.chunk.filter_live(lo, hi, live_s, dst)
        })
    }
}

/// # Safety
/// `p` is a live `RsCcHandle`; `live` is null or has `ceil(n/64)` words; `bits` has `SIFT_COL_NWORDS(n)` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_filter_live(
    p: *const c_void,
    lo: i64,
    hi: i64,
    live: *const u64,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: forwarded to `cc_filter_live_direct`.
        unsafe { cc_filter_live_direct(p, lo, hi, live, bits) }
    })
}

/// # Safety
/// `p` is a live `RsCcHandle`; `member` has `ceil(nmember/64)` words; `live` is null or has `ceil(n/64)` words;
/// `bits` has `SIFT_COL_NWORDS(n)` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_filter_member_live(
    p: *const c_void,
    member: *const u64,
    nmember: u32,
    live: *const u64,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mem_w = bit_words(nmember);
        // SAFETY: caller guarantees `member` holds `mem_w` readable elements when non-null.
        let mem_s = unsafe { crate::guard::opt_slice(member, mem_w) };
        // SAFETY: forwarded to `run_cc_filter_live`.
        unsafe {
            run_cc_filter_live(p, live, bits, |h, live_s, dst| {
                h.chunk.filter_member_live(mem_s, nmember, live_s, dst)
            })
        }
    })
}

/// # Safety
/// `p` is a live `RsCcHandle`; `bits` is null or holds `ceil(n/64)` words; `sum_out` and `count_out` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_sum(
    p: *const c_void,
    bits: *const u64,
    sum_out: *mut i64,
    count_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validated by `handle_ref`.
        let h = unsafe { handle_ref(p)? };
        let n = h.chunk.nrows();
        let bit_s = if bits.is_null() || n == 0 {
            None
        } else {
            // SAFETY: caller guarantees `bits` holds `ceil(n/64)` readable u64s.
            Some(unsafe { slice::from_raw_parts(bits, bit_words(n)) })
        };
        let (cnt, sum) = h.chunk.sum(bit_s)?;
        if !sum_out.is_null() {
            // SAFETY: caller guarantees `sum_out` is writable.
            unsafe { *sum_out = sum };
        }
        if !count_out.is_null() {
            // SAFETY: caller guarantees `count_out` is writable.
            unsafe { *count_out = cnt };
        }
        Ok(())
    })
}
