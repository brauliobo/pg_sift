#![forbid(unsafe_code)]

use sift_f2_preagg::soa_codec::{SIFT_SOA_CODEC_FOR_BP, decode_u64};

#[test]
fn packed_widths_and_tails() {
    for width in 0usize..=64 {
        for n in 1usize..=33 {
            let mut data = vec![0x81, 0x01, width as u8];
            data.extend((0..(width * n).div_ceil(8)).map(|i| (i * 37 + 173) as u8));
            let mut out = vec![0; n];
            assert!(decode_u64(SIFT_SOA_CODEC_FOR_BP, &data, n, false, &mut out));
            for (i, value) in out.into_iter().enumerate() {
                let mut raw = 0u64;
                for bit in 0..width {
                    let pos = i * width + bit;
                    raw |= u64::from((data[3 + pos / 8] >> (pos % 8)) & 1) << bit;
                }
                assert_eq!(value, raw.wrapping_add(129));
            }
            data.pop();
            assert!(!decode_u64(
                SIFT_SOA_CODEC_FOR_BP,
                &data,
                n,
                false,
                &mut vec![0; n]
            ));
        }
    }
}
