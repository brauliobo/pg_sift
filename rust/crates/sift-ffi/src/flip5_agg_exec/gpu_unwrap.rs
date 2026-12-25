//! Live C-ABI export for `src/col/f2/gpu/chunk.h` (`sift_gpu_blob_unwrap`), replacing
//! `src/col/f2/gpu/unwrap.c` (301 LOC).
//!
//! Thin FFI boundary delegating to `#![forbid(unsafe_code)]` `sift_gpu::unwrap::unwrap_codec_blob`,
//! with zstd decompression and `StringInfo` append routed through `SIFT_HOST_TRY` shims.

use core::ffi::{CStr, c_char, c_void};
use core::slice;
use sift_abi::format::SIFT_CC_ALG_ZSTD;

use sift_abi::SiftErrBuf;
use sift_gpu::unwrap::{BlobUnwrapOutcome, unwrap_codec_blob};

use crate::c_host::{
    sift_host_colz_available, sift_host_stringinfo_append, sift_host_zstd_decompress,
};

#[inline]
const fn unwrap_err_cstr(msg: &str) -> &'static CStr {
    match msg.as_bytes() {
        b"a blob of a chunk is shorter than its header" => {
            c"a blob of a chunk is shorter than its header"
        }
        b"a blob of a chunk has more rows than a chunk holds" => {
            c"a blob of a chunk has more rows than a chunk holds"
        }
        b"a byte plane node of a chunk is shorter than its rows" => {
            c"a byte plane node of a chunk is shorter than its rows"
        }
        b"a byte delta node of a chunk is shorter than its rows" => {
            c"a byte delta node of a chunk is shorter than its rows"
        }
        b"a chunk has a byte node of fewer than two values" => {
            c"a chunk has a byte node of fewer than two values"
        }
        b"a node of a chunk is shorter than its head" => {
            c"a node of a chunk is shorter than its head"
        }
        b"a node of a chunk is longer than its parent says" => {
            c"a node of a chunk is longer than its parent says"
        }
        b"a node of a chunk has a child of more rows than a chunk holds" => {
            c"a node of a chunk has a child of more rows than a chunk holds"
        }
        b"a chunk has a wrapper that is neither LZ4 nor zstd" => {
            c"a chunk has a wrapper that is neither LZ4 nor zstd"
        }
        b"a wrapper of a chunk is longer than its parent says" => {
            c"a wrapper of a chunk is longer than its parent says"
        }
        b"a wrapper of a chunk unwraps to a length out of range" => {
            c"a wrapper of a chunk unwraps to a length out of range"
        }
        b"a chunk is wrapped in zstd and this build has no zstd" => {
            c"a chunk is wrapped in zstd and this build has no zstd"
        }
        b"a zstd wrapper of a chunk does not unwrap" => {
            c"a zstd wrapper of a chunk does not unwrap"
        }
        b"a chunk has a node the device does not know" => {
            c"a chunk has a node the device does not know"
        }
        b"the nodes of a chunk are nested too deep" => c"the nodes of a chunk are nested too deep",
        _ => c"invalid GPU chunk blob",
    }
}

/// Unwraps zstd/DELTA_BYTE/BSS nodes in a codec blob for Vulkan GPU decode (`sift_gpu_blob_unwrap`).
///
/// # Safety
/// `blob` (for `blen` bytes), `out` (`StringInfo`), and `why` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_blob_unwrap(
    blob: *const u8,
    blen: u32,
    out: *mut c_void,
    why: *mut *const c_char,
) -> bool {
    let bytes = if blen == 0 || blob.is_null() {
        &[]
    } else {
        // SAFETY: `blob` has `blen` readable bytes.
        unsafe { slice::from_raw_parts(blob, blen as usize) }
    };
    let res = unwrap_codec_blob(bytes, |src, dst| {
        // SAFETY: queries zstd availability (infallible).
        if !unsafe { sift_host_colz_available(SIFT_CC_ALG_ZSTD) } {
            return Err("a chunk is wrapped in zstd and this build has no zstd");
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `src` and `dst` are valid non-overlapping slices.
        let st = unsafe {
            sift_host_zstd_decompress(
                src.as_ptr(),
                src.len(),
                dst.as_mut_ptr(),
                dst.len(),
                &mut eb,
            )
        };
        if !st.is_ok() {
            return Err("a zstd wrapper of a chunk does not unwrap");
        }
        Ok(())
    });
    match res {
        Ok(BlobUnwrapOutcome::Unchanged) => true,
        Ok(BlobUnwrapOutcome::Rewritten(tmp)) => {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: appends built blob into PG `StringInfo` via `SIFT_HOST_TRY`.
            let st = unsafe { sift_host_stringinfo_append(out, tmp.as_ptr(), tmp.len(), &mut eb) };
            if !st.is_ok() {
                if !why.is_null() {
                    // SAFETY: `why` is writable.
                    unsafe { *why = c"out of memory unwrapping GPU blob".as_ptr() };
                }
                return false;
            }
            true
        }
        Err(msg) => {
            if !why.is_null() {
                // SAFETY: `why` is writable.
                unsafe { *why = unwrap_err_cstr(msg).as_ptr() };
            }
            false
        }
    }
}
