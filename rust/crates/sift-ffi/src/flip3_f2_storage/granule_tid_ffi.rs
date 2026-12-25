//! C-ABI FFI exports for granule `_tid` block encoding & decoding
//! (`src/col/granule/tid.c`), backed by `sift_granule::tid::{encode_tids, decode_tids_head}`.

use core::ffi::c_int;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::CcAlg;
use sift_granule::tid::{decode_tids_head, encode_tids};
use sift_granule::{ChunkOpts, ChunkRef, CompressTier};

use crate::c_host::CAbiHost;
use crate::ffi_guard;
use crate::flip3_f2_storage::codec_ffi::export_vec_buf;
use crate::flip3_f2_storage::corrupt_data;

/// C-ABI mirror of `SiftChunkRef` in `src/col/granule/granule.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftChunkRef {
    pub off: u32,
    pub len: u32,
    pub enc: u16,
    pub flags: u16,
    pub nnonnull: u32,
}

#[inline]
fn tier_from_c(t: c_int) -> CompressTier {
    match t {
        0 => CompressTier::HotSlab,
        1 => CompressTier::HotL0,
        2 => CompressTier::WarmL1,
        _ => CompressTier::ColdL2,
    }
}

/// Encodes `tid[0..n)` into a `SIFT_CENC_TID_BLOCK` chunk body (`sift_chunk_put_tids`).
///
/// # Safety
/// `tid` holds `n` readable u64s; `cref` and `out_*` are writable.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunk_put_tids(
    tid: *const u64,
    n: c_int,
    tier: c_int,
    alg: c_int,
    framed: bool,
    framed_large: bool,
    cref: *mut CSiftChunkRef,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let tids = if n <= 0 || tid.is_null() {
            &[]
        } else {
            // SAFETY: caller guarantees `tid` holds `n` readable u64s.
            unsafe { slice::from_raw_parts(tid, n as usize) }
        };
        let mut r = if cref.is_null() {
            ChunkRef::default()
        } else {
            // SAFETY: caller guarantees `cref` is readable/writable.
            let c = unsafe { *cref };
            ChunkRef {
                off: c.off,
                len: c.len,
                enc: c.enc,
                flags: c.flags,
                nnonnull: c.nnonnull,
            }
        };
        let opt = ChunkOpts {
            tier: tier_from_c(tier),
            alg: match alg {
                1 => Some(CcAlg::Lz4),
                2 => Some(CcAlg::Zstd),
                _ => None,
            },
            dict: None,
            fsst: None,
            framed,
            framed_large,
        };
        let mut buf = Vec::new();
        encode_tids(&mut buf, tids, &mut r, &opt, &CAbiHost)?;
        if !cref.is_null() {
            // SAFETY: caller guarantees `cref` is writable.
            unsafe {
                *cref = CSiftChunkRef {
                    off: r.off,
                    len: r.len,
                    enc: r.enc,
                    flags: r.flags,
                    nnonnull: r.nnonnull,
                };
            }
        }
        // SAFETY: caller guarantees `out_*` are writable.
        unsafe { export_vec_buf(buf, out_ptr, out_len, out_cap) };
        Ok(())
    })
}

/// Decodes the first `w` TIDs of a `SIFT_CENC_TID_BLOCK` chunk body (`sift_chunk_tids_head`).
///
/// # Safety
/// `body` holds `body_len` readable bytes; `out` holds `w` writable u64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunk_tids_head(
    enc: u16,
    body: *const u8,
    body_len: u32,
    n: c_int,
    w: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if w <= 0 {
            return Ok(());
        }
        if body.is_null() || out.is_null() || n < 0 {
            return Err(corrupt_data("null _tid chunk body or output"));
        }
        // SAFETY: caller guarantees `body` holds `body_len` readable bytes.
        let raw = unsafe { slice::from_raw_parts(body, body_len as usize) };
        // SAFETY: caller guarantees `out` holds `w` writable u64s.
        let dst = unsafe { slice::from_raw_parts_mut(out, w as usize) };
        decode_tids_head(enc, raw, n as usize, w as usize, dst, &CAbiHost)
    })
}
