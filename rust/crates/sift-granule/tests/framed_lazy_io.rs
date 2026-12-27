#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{TestCompHost, make_tids};
use sift_codec::CcAlg;
use sift_granule::enc_str::fsst_beats_block;
use sift_granule::{
    CENC_FLOAT_BSS, CENC_INT_FOR, CENC_STR_BLOCK, ColIn, CompressTier, ENC_FRAMED, GranuleIn,
    GranuleView, encode_granule,
};

#[test]
fn framed_large_bloat_guard_and_fsst_5pct_margin() {
    let host = TestCompHost::new();
    let n = 4096usize;
    let tids = make_tids(n, 0);

    // Random-spread 64-bit ints (> 16 KiB) encode well framed with <= 115% bloat
    let ints: Vec<i64> = (0..n as u64)
        .map(|i| (i.wrapping_mul(0xD6E8_FEB8_6659_FD93) >> 12) as i64)
        .collect();
    let cols = [ColIn::int(&ints, None)];

    let mut plain_in = GranuleIn::new(&tids, &cols);
    plain_in.tier = CompressTier::WarmL1;
    let mut plain_rec = Vec::new();
    let plain_desc = encode_granule(&mut plain_rec, &plain_in, &host).unwrap();
    let plain_len = GranuleView::open(&plain_rec, Some(&plain_desc), None)
        .unwrap()
        .col_ref(0)
        .unwrap()
        .len;

    let mut fl_in = GranuleIn::new(&tids, &cols);
    fl_in.tier = CompressTier::WarmL1;
    fl_in.framed_large = true;
    let mut fl_rec = Vec::new();
    let fl_desc = encode_granule(&mut fl_rec, &fl_in, &host).unwrap();
    let fl_view = GranuleView::open(&fl_rec, Some(&fl_desc), None).unwrap();
    let fl_ref = fl_view.col_ref(0).unwrap();
    assert_ne!(
        fl_ref.enc & ENC_FRAMED,
        0,
        "framed_large should frame >=16KiB int chunk"
    );
    assert!(
        u64::from(fl_ref.len) * 100 <= u64::from(plain_len) * 115,
        "framed_large must honor <= 115% bloat guard (framed={} vs plain={})",
        fl_ref.len,
        plain_len
    );
    let (decoded, _) = fl_view.decode_ints(0, &host).unwrap();
    assert_eq!(decoded, ints);

    // Verify exact 5% FSST margin over framed STR_BLOCK on ColdL2
    assert!(fsst_beats_block(105, 100, CompressTier::ColdL2, true));
    assert!(!fsst_beats_block(106, 100, CompressTier::ColdL2, true));
    assert!(fsst_beats_block(100, 100, CompressTier::ColdL2, false));
    assert!(!fsst_beats_block(101, 100, CompressTier::ColdL2, false));
}
