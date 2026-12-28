use crate::c::CAbiHost;
pub use crate::f2::storage::abi::CSiftChunkRef;
use crate::f2::storage::codec::core::export_vec_buf;
use crate::f2::storage::common::corrupt_data;
use core::ffi::c_int;
use core::slice;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::CcAlg;
use sift_granule::tid::{decode_tids_head, encode_tids};
use sift_granule::{ChunkOpts, ChunkRef, CompressTier};
#[inline]
fn tier_from_c(t: c_int) -> CompressTier {
    match t {
        0 => CompressTier::HotSlab,
        1 => CompressTier::HotL0,
        2 => CompressTier::WarmL1,
        _ => CompressTier::ColdL2,
    }
}
pub(crate) struct SiftRsChunkPutTidsArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) tid: &'a0 [u64],
    pub(crate) _n: c_int,
    pub(crate) tier: c_int,
    pub(crate) alg: c_int,
    pub(crate) framed: bool,
    pub(crate) framed_large: bool,
    pub(crate) cref: *mut CSiftChunkRef,
    pub(crate) out_ptr: &'a1 mut *mut u8,
    pub(crate) out_len: &'a2 mut usize,
    pub(crate) out_cap: &'a3 mut usize,
}
pub(crate) unsafe fn sift_rs_chunk_put_tids(
    SiftRsChunkPutTidsArgs {
        tid,
        _n,
        tier,
        alg,
        framed,
        framed_large,
        cref,
        out_ptr,
        out_len,
        out_cap,
    }: SiftRsChunkPutTidsArgs<'_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let tids = tid;
        let mut r = if cref.is_null() {
            ChunkRef::default()
        } else {
            let c = *cref;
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
            framed,
            framed_large,
        };
        let mut buf = Vec::new();
        encode_tids(&mut buf, tids, &mut r, &opt, &CAbiHost)?;
        if !cref.is_null() {
            *cref = CSiftChunkRef {
                off: r.off,
                len: r.len,
                enc: r.enc,
                flags: r.flags,
                nnonnull: r.nnonnull,
            };
        }
        export_vec_buf(buf, out_ptr, out_len, out_cap);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_chunk_tids_head(
    enc: u16,
    body: *const u8,
    body_len: u32,
    n: c_int,
    w: c_int,
    out: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if w <= 0 {
                return Ok(());
            }
            if body.is_null() || out.is_null() || n < 0 {
                return Err(corrupt_data("null _tid chunk body or output"));
            }
            let (raw, dst) = (
                slice::from_raw_parts(body, body_len as usize),
                slice::from_raw_parts_mut(out, w as usize),
            );
            decode_tids_head(enc, raw, n as usize, w as usize, dst, &CAbiHost)
        };
        crate::guard::run_ffi(err, _f)
    }
}
