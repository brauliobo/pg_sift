//! Format 1 global-order chunk encoders (`plain`, `compact`, `compact_group`, `seek`, `pos`).

use sift_codec::CcPolicy;
use sift_col_am::gorder_seek::GordChunkEncoded;

use crate::col::gorder::seek::SiftCGOrdDirC;
use crate::host_helpers::host_limit;
use sift_pg_base::c::CAbiHost;

#[cfg(feature = "testing")]
use crate::col::gorder::meta::sift_test_col_gorder_seek;

pub use sift_abi::align::pad8;
pub use sift_col_am::gorder_chunks::{
    OrdEnt, SIFT_CGORD_POS_MAX_GAP_DEFAULT as SIFT_CGORD_POS_MAX_GAP, cpoint_tid_code,
};

const SIFT_CGORD_SEEK_MAX_PCT: i64 = 115;
const SIFT_CGORD_POS_MAX_PCT: i64 = 75;

fn seek_pct() -> i64 {
    #[cfg(feature = "testing")]
    {
        if sift_test_col_gorder_seek.load(core::sync::atomic::Ordering::Relaxed) {
            return 1_000_000;
        }
    }
    host_limit(c"gord_seek_pct", SIFT_CGORD_SEEK_MAX_PCT)
}

#[inline]
fn to_enc(d: &SiftCGOrdDirC) -> GordChunkEncoded {
    GordChunkEncoded {
        klen: d.klen,
        alen: d.alen,
        pad: d.pad,
    }
}

#[inline]
fn apply_enc(d: &mut SiftCGOrdDirC, enc: GordChunkEncoded) {
    d.klen = enc.klen;
    d.alen = enc.alen;
    d.pad = enc.pad;
}

pub fn encode_plain_chunk(
    body: &mut Vec<u8>,
    d: &mut SiftCGOrdDirC,
    kv: &[i64],
    av: &[i64],
    dense: bool,
    pol: CcPolicy,
) {
    let mut enc = to_enc(d);
    sift_col_am::gorder_chunks::encode_plain_chunk(body, &mut enc, kv, av, dense, pol, &CAbiHost);
    apply_enc(d, enc);
}

pub fn seek_upgrade(pb: &mut Vec<u8>, d: &mut SiftCGOrdDirC, kv: &[i64], av: &[i64], dense: bool) {
    let mut enc = to_enc(d);
    sift_col_am::gorder_chunks::seek_upgrade(pb, &mut enc, kv, av, dense, seek_pct());
    apply_enc(d, enc);
}

pub fn compact_smaller(
    body: &mut Vec<u8>,
    d: &mut SiftCGOrdDirC,
    e: Option<&[OrdEnt]>,
    kv: &[i64],
    av: &[i64],
    flags: (bool, bool),
    pol: CcPolicy,
) -> bool {
    let mut enc = to_enc(d);
    let smaller = sift_col_am::gorder_chunks::compact_smaller(
        body,
        &mut enc,
        e,
        kv,
        av,
        flags,
        pol,
        seek_pct(),
        &CAbiHost,
    );
    apply_enc(d, enc);
    smaller
}

pub fn pos_smaller(body: &mut Vec<u8>, d: &mut SiftCGOrdDirC, e: &[OrdEnt], pv: &[i64]) -> bool {
    let max_gap = host_limit(c"gord_pos_gap", SIFT_CGORD_POS_MAX_GAP).max(0) as u64;
    let max_pct = host_limit(c"gord_pos_pct", SIFT_CGORD_POS_MAX_PCT).max(0) as u64;
    let mut enc = to_enc(d);
    let smaller = sift_col_am::gorder_chunks::pos_smaller(body, &mut enc, e, pv, max_gap, max_pct);
    apply_enc(d, enc);
    smaller
}
