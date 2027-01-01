use crate::c::CAbiHost;
pub use crate::f2::storage::abi::CSiftChunkRef;

use crate::f2::storage::common::corrupt_data;
use core::ffi::c_int;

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

pub(crate) fn sift_rs_chunk_put_tids(
    tid: &[u64],

    tier: c_int,
    alg: c_int,
    framed: bool,
    framed_large: bool,
    cref: Option<&mut CSiftChunkRef>,
) -> Result<Vec<u8>, sift_host::SiftError> {
    let mut r = cref.as_deref().map_or_else(ChunkRef::default, |c| ChunkRef {
        off: c.off,
        len: c.len,
        enc: c.enc,
        flags: c.flags,
        nnonnull: c.nnonnull,
    });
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
    encode_tids(&mut buf, tid, &mut r, &opt, &CAbiHost)?;
    if let Some(cref) = cref {
        *cref = CSiftChunkRef { off: r.off, len: r.len, enc: r.enc, flags: r.flags, nnonnull: r.nnonnull };
    }
    Ok(buf)
}
pub(crate) fn sift_rs_chunk_tids_head(
    enc: u16,
    body: &[u8],
    n: c_int,
    dst: &mut [u64],
) -> Result<(), sift_host::SiftError> {
    if dst.is_empty() {
        return Ok(());
    }
    if n < 0 {
        return Err(corrupt_data("negative _tid row count"));
    }
    decode_tids_head(enc, body, n as usize, dst.len(), dst, &CAbiHost)
}
