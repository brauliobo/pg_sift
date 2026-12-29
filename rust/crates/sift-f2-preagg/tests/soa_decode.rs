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

#[test]
fn sparse_decode_matches_full_for_all_widths_and_codecs() {
    use sift_f2_preagg::soa::codec::{
        SIFT_SOA_CODEC_DELTA_FOR, decode_u64_sparse, encode_u64,
    };

    // 1. Every bit-width 0..=64 for FOR_BP and DELTA_FOR
    for width in 0usize..=64 {
        for n in [1usize, 7, 8, 9, 33, 64, 130] {
            let mut data = vec![0x81, 0x01, width as u8];
            data.extend((0..(width * n).div_ceil(8)).map(|i| (i * 37 + 173) as u8));
            let mut full = vec![0u64; n];
            assert!(decode_u64(SIFT_SOA_CODEC_FOR_BP, &data, n, false, &mut full));
            let sels: &[Vec<u32>] = &[
                vec![],
                vec![0],
                vec![(n - 1) as u32],
                (0..n as u32).step_by(7).collect(),
                (0..n as u32).collect(),
            ];
            for sel in sels {
                let mut got = vec![0u64; sel.len()];
                assert!(decode_u64_sparse(
                    SIFT_SOA_CODEC_FOR_BP,
                    &data,
                    n,
                    false,
                    sel,
                    &mut got
                ));
                let expected: Vec<u64> = sel.iter().map(|&i| full[i as usize]).collect();
                assert_eq!(got, expected, "FOR_BP width={width} n={n} sel={sel:?}");
            }
            if n >= 2 {
                let mut ddata = vec![1, 5, width as u8];
                ddata.extend((0..(width * (n - 1)).div_ceil(8)).map(|i| (i * 53 + 19) as u8));
                let mut dfull = vec![0u64; n];
                assert!(decode_u64(
                    SIFT_SOA_CODEC_DELTA_FOR,
                    &ddata,
                    n,
                    true,
                    &mut dfull
                ));
                for sel in sels {
                    let mut got = vec![0u64; sel.len()];
                    assert!(decode_u64_sparse(
                        SIFT_SOA_CODEC_DELTA_FOR,
                        &ddata,
                        n,
                        true,
                        sel,
                        &mut got
                    ));
                    let expected: Vec<u64> = sel.iter().map(|&i| dfull[i as usize]).collect();
                    assert_eq!(got, expected, "DELTA_FOR width={width} n={n} sel={sel:?}");
                }
            }
            // Truncated payload must be rejected by sparse decoder too.
            data.pop();
            assert!(!decode_u64_sparse(
                SIFT_SOA_CODEC_FOR_BP,
                &data,
                n,
                false,
                &[0],
                &mut [0]
            ));
        }
    }

    // 2. Round-trip all codecs selected by encode_u64 (OMIT, CONST, RLE, FOR_BP, DELTA_FOR, WIDTH_EXC)
    let cases: &[(&str, bool, Vec<u64>)] = &[
        ("omit", false, vec![0; 80]),
        ("const_u", false, vec![42_000; 80]),
        ("const_s", true, vec![(-777i64) as u64; 80]),
        (
            "rle_u",
            false,
            (0..80).map(|i| ((i / 10) * 13 + 5) as u64).collect(),
        ),
        (
            "rle_s",
            true,
            (0..80)
                .map(|i| (((i / 8) as i64 - 5) * 100) as u64)
                .collect(),
        ),
        (
            "delta_step",
            false,
            (0..80).map(|i| 10_000 + (i as u64) * 3).collect(),
        ),
        (
            "width_exc",
            false,
            (0..80)
                .map(|i| if i % 17 == 3 { 1u64 << 45 } else { (i % 9) as u64 })
                .collect(),
        ),
        (
            "width_exc_s",
            true,
            (0..80)
                .map(|i| {
                    if i % 19 == 5 {
                        (-(1i64 << 40)) as u64
                    } else {
                        ((i % 7) as i64 - 3) as u64
                    }
                })
                .collect(),
        ),
    ];
    let sel = [0u32, 3, 5, 17, 20, 39, 63, 64, 79];
    for (name, is_signed, vals) in cases {
        let mut wire = Vec::new();
        let codec = encode_u64(vals, *is_signed, true, &mut wire);
        let mut full = vec![0u64; vals.len()];
        assert!(
            decode_u64(codec, &wire, vals.len(), *is_signed, &mut full),
            "{name} full"
        );
        assert_eq!(&full, vals, "{name} full values");
        let mut sparse = vec![0u64; sel.len()];
        assert!(
            decode_u64_sparse(codec, &wire, vals.len(), *is_signed, &sel, &mut sparse),
            "{name} sparse"
        );
        let expected: Vec<u64> = sel.iter().map(|&i| vals[i as usize]).collect();
        assert_eq!(sparse, expected, "{name} sparse values");
    }
}

#[test]
fn sparse_dist_and_float_aos_decode_matches_full_decode() {
    use sift_f2_preagg::soa::pack::soa_gran_pack;
    use sift_f2_preagg::soa::prune::{DimBound, PreaggReadSpec};
    use sift_f2_preagg::soa_read::soa_gran_unpack_projected_into;
    use sift_f2_preagg::wire::{
        DimKind, MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggDistRef,
        SIFT_PDIST_INLINE_I64, SIFT_PDIST_INLINE_U32, SIFT_PDIST_OVERFLOW,
    };

    let mut cd = PreaggCubeDesc {
        ndims: 2,
        nmeasures: 3,
        ndistinct: 4,
        bin_meas: 1,
        bin_cut: [5.0, 8.0],
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 0;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.dim_leaf[1] = 1;
    cd.dim_kind[1] = DimKind::TsDay as u8;
    for m in 0..3 {
        cd.meas_leaf[m] = (2 + m) as u16;
        cd.meas_kind[m] = MeasKind::F8 as u8;
    }
    for d in 0..4 {
        cd.dist_leaf[d] = (5 + d) as u16;
    }

    let n = 140usize;
    let mut cells = Vec::with_capacity(n);
    for i in 0..n {
        let mut c = PreaggCell::empty_for_cube(&cd);
        c.hdr.row_count = (i as u64 % 5) + 1;
        c.hdr.keys[0] = (i / 20) as i64 + 1;
        c.hdr.keys[1] = 20_000 + (i % 20) as i64;
        // Measure 0: all-present scaled float with extrema
        c.measures[0].add_f8(4.25 + (i % 7) as f64 * 0.5, true);
        if i % 3 == 0 {
            c.measures[0].add_f8(8.75, true);
        }
        // Measure 1: sparse present raw float with sum_lo (Kahan compensation)
        if i % 4 != 0 {
            c.measures[1].add_f8(1e16, true);
            c.measures[1].add_f8(1.0 / 3.0 + (i as f64) * 0.125, true);
        }
        // Measure 2: constant float
        c.measures[2].add_f8(7.5, true);
        // Bins
        let mut bs = PreaggBins::default();
        bs.n[0] = 1;
        bs.n[2] = (c.hdr.row_count - 1) as u32;
        c.bins = Some(bs);
        // Dist 0: all INLINE_U32
        c.dists[0] = PreaggDistRef {
            off: (i as u32) + 100,
            len: 0,
            mode: SIFT_PDIST_INLINE_U32,
            count: 1,
        };
        // Dist 1: all INLINE_I64 (signed offsets)
        c.dists[1] = PreaggDistRef {
            off: (-(i as i32) - 5) as u32,
            len: 0,
            mode: SIFT_PDIST_INLINE_I64,
            count: 1,
        };
        // Dist 2: mixed modes + sparse bitmap
        if i % 3 == 0 {
            c.dists[2] = if i % 6 == 0 {
                PreaggDistRef {
                    off: (i * 11) as u32,
                    len: 16,
                    mode: SIFT_PDIST_OVERFLOW,
                    count: 4,
                }
            } else {
                PreaggDistRef {
                    off: (i * 3) as u32,
                    len: 0,
                    mode: SIFT_PDIST_INLINE_U32,
                    count: 1,
                }
            };
        }
        // Dist 3: very sparse (only present on i == 10 and i == 100, so selective query hits 0!)
        if i == 10 || i == 100 {
            c.dists[3] = PreaggDistRef {
                off: 999,
                len: 0,
                mode: SIFT_PDIST_INLINE_U32,
                count: 1,
            };
        }
        cells.push(c);
    }

    for allow_v9 in [false, true] {
        let mut wire = Vec::new();
        soa_gran_pack(&cd, &cells, allow_v9, &mut wire);

        let mut full_buf = Vec::new();
        let full_res = soa_gran_unpack_projected_into(&cd, &wire, None, |bytes| {
            full_buf.resize(bytes, 0);
            Some(full_buf.as_mut_slice())
        })
        .expect("full decode");
        assert_eq!(full_res.ncells, n);
        let csize = full_buf.len() / n;

        // Test sparse selection that hits 0 cells in dist[3] and a small subset across blocks.
        let mut spec = PreaggReadSpec {
            bound_mask: 1u16 << 1,
            ..PreaggReadSpec::default()
        };
        spec.dim_bound[1] = DimBound {
            has_lo: true,
            has_hi: true,
            lo: 20_002,
            hi: 20_004,
            require_nonnull: true,
            ..DimBound::default()
        };
        let mut sparse_buf = Vec::new();
        let sparse_res = soa_gran_unpack_projected_into(&cd, &wire, Some(&spec), |bytes| {
            sparse_buf.resize(bytes, 0);
            Some(sparse_buf.as_mut_slice())
        })
        .expect("sparse decode");

        let mut expected_buf = Vec::new();
        for (i, c) in cells.iter().enumerate() {
            if (20_002..=20_004).contains(&c.hdr.keys[1]) {
                expected_buf.extend_from_slice(&full_buf[i * csize..(i + 1) * csize]);
            }
        }
        assert_eq!(sparse_res.ncells, expected_buf.len() / csize);
        assert_eq!(
            &sparse_buf[..sparse_res.ncells * csize],
            expected_buf.as_slice(),
            "allow_v9={allow_v9} sparse AoS mismatch"
        );
    }
}
