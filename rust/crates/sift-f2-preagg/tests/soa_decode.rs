#![forbid(unsafe_code)]

use sift_f2_preagg::soa::codec::SIFT_SOA_CODEC_FOR_BP;
use sift_f2_preagg::soa::codec::decode_u64;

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

#[test]
fn delta_widths_wrap_across_block_boundaries() {
    use sift_f2_preagg::soa::codec::SIFT_SOA_CODEC_DELTA_FOR;

    for width in 0usize..=64 {
        for n in [2usize, 8, 9, 257, 258, 514] {
            let mut data = vec![1, 5, width as u8];
            data.extend((0..(width * (n - 1)).div_ceil(8)).map(|i| (i * 37 + 173) as u8));
            let mut out = vec![0; n];
            assert!(decode_u64(
                SIFT_SOA_CODEC_DELTA_FOR,
                &data,
                n,
                true,
                &mut out
            ));
            let mut expected = u64::MAX;
            assert_eq!(out[0], expected);
            for (i, &value) in out[1..].iter().enumerate() {
                let mut raw = 0u64;
                for bit in 0..width {
                    let pos = i * width + bit;
                    raw |= u64::from((data[3 + pos / 8] >> (pos % 8)) & 1) << bit;
                }
                expected = expected.wrapping_sub(3).wrapping_add(raw);
                assert_eq!(value, expected);
            }
        }
    }
}

#[test]
fn varint_boundaries_and_truncated_spans() {
    use sift_f2_preagg::wire::{Span, put_varint};

    for bits in (0..64).step_by(7) {
        for value in [(1u64 << bits) - 1, 1u64 << bits, u64::MAX >> bits] {
            let mut bytes = Vec::new();
            put_varint(&mut bytes, value);
            for end in 0..bytes.len() {
                let mut span = Span::new(&bytes[..end]);
                assert_eq!(span.read_varint(), None);
                assert_eq!(span.pos(), 0);
            }
            bytes.push(42);
            let mut span = Span::new(&bytes);
            assert_eq!(span.read_varint(), Some(value));
            assert_eq!(span.rest(), &[42]);
        }
    }
}

#[test]
fn dense_float_extrema_round_trip() {
    use sift_f2_preagg::soa::float::pack_float_meas;
    use sift_f2_preagg::soa::float::unpack_float_meas;
    use sift_f2_preagg::wire::{PreaggMeasure, SIFT_PM_IS_FLOAT, Span};

    for spread in [0.0, 0.25] {
        let measures: Vec<_> = (1..=257)
            .map(|i| {
                let x = f64::from(i);
                let mut pm = PreaggMeasure {
                    count_nonnull: 2,
                    flags: SIFT_PM_IS_FLOAT,
                    ..Default::default()
                };
                pm.set_float_parts(x * 2.0, 0.0, x - spread, x + spread);
                pm
            })
            .collect();
        let mut wire = Vec::new();
        pack_float_meas(&measures, None, &mut wire);
        let mut span = Span::new(&wire);
        let mut decoded = vec![PreaggMeasure::default(); measures.len()];
        assert!(unpack_float_meas(
            &mut span,
            measures.len(),
            None,
            &mut decoded
        ));
        assert!(span.is_empty());
        assert_eq!(decoded, measures);
    }
}
