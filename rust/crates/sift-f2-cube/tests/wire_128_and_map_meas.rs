#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::TestLz4Host;
use sift_f2_cube::SiftMeasMask;
use sift_f2_cube::dayblock::{
    SIFT_DAYBLOCK_KEY_PACK, SIFT_DAYBLOCK_SPARSE, SiftScopeDayTable, pack_dayblock_key,
    pack_dayblock_month, unpack_dayblock_to_table,
};
use sift_f2_cube::map_meas::{
    SiftScopeMapMeasure, SiftScopeMapMeasures, base_bins_of, decode_base_bins, decode_map_meas,
    encode_base_bins, encode_map_meas, fit_cube_to_map_measures,
};
use sift_f2_cube::shape::{
    SIFT_SCOPE_ROLLUPS_CAP, ScopeRowInput, SiftScopeCubeAcc, SiftScopeRollupDef, SiftScopeShape,
    USECS_PER_DAY, scope_day_start, scope_month_of,
};
use sift_f2_cube::wire::{decode_cube, encode_cube};

fn build_shape(nmeas: u16, ndims: u16, with_rollup: bool, ndsets: u8) -> SiftScopeShape {
    let mut float_meas = SiftMeasMask::ZERO;
    let mut bin_meas = SiftMeasMask::ZERO;
    for m in 0..u32::from(nmeas) {
        if m % 3 == 1 {
            float_meas.set(m);
        }
        if m % 5 == 0 {
            bin_meas.set(m);
        }
    }
    let mut rollup = [SiftScopeRollupDef::default(); SIFT_SCOPE_ROLLUPS_CAP];
    let nrollups = if with_rollup && ndims >= 2 {
        rollup[0] = SiftScopeRollupDef {
            nd: 2,
            dim: [0, 1, 0, 0, 0, 0],
        };
        1
    } else {
        0
    };
    SiftScopeShape {
        nmeas,
        ndims,
        float_meas,
        bin_meas,
        nrollups,
        ndsets,
        minmax: true,
        dim_bins: bin_meas.any() && ndims > 0,
        rollup,
    }
}

fn make_cuts(nmeas: usize) -> Vec<[f64; 2]> {
    (0..nmeas)
        .map(|m| {
            let base = (m as f64) * 2.0 + 10.0;
            [base, base + 20.0]
        })
        .collect()
}

fn populate_cube(shape: SiftScopeShape, nrows: usize) -> SiftScopeCubeAcc {
    let cuts = make_cuts(usize::from(shape.nmeas));
    let mut acc = SiftScopeCubeAcc::new(shape).unwrap();
    for r in 0..nrows {
        let mut meas = Vec::with_capacity(usize::from(shape.nmeas));
        for m in 0..usize::from(shape.nmeas) {
            if (r + m) % 7 == 0 {
                meas.push(None);
            } else if shape.float_meas.test(m as u32) {
                let v = (r as f64) * 1.25 + (m as f64) * 0.5;
                meas.push(Some(Ok(v.to_bits() as i64)));
            } else {
                let v = (r as i64) * 3 - (m as i64) * 2 + 15;
                meas.push(Some(Ok(v)));
            }
        }
        let dims: Vec<i64> = (0..usize::from(shape.ndims))
            .map(|d| ((r + d) % 4) as i64)
            .collect();
        let dsets: Vec<Option<i64>> = (0..usize::from(shape.ndsets))
            .map(|ds| Some((r as i64) * 10 + ds as i64 - 50))
            .collect();
        let row = ScopeRowInput {
            time: Some(USECS_PER_DAY * (1000 + (r as i64 % 5))),
            meas: &meas,
            dims: &dims,
            dsets: &dsets,
        };
        acc.add_row(&row, Some(&cuts));
    }
    acc.sort();
    acc
}

fn assert_cubes_equal(a: &SiftScopeCubeAcc, b: &SiftScopeCubeAcc) {
    assert!(a.shape.shape_equal(&b.shape));
    assert_eq!(a.row_count, b.row_count);
    assert_eq!(a.has_time, b.has_time);
    assert_eq!(a.time_min, b.time_min);
    assert_eq!(a.time_max, b.time_max);
    assert_eq!(a.time_nn, b.time_nn);
    assert_eq!(a.time_min_cnt, b.time_min_cnt);
    assert_eq!(a.time_max_cnt, b.time_max_cnt);
    assert_eq!(a.leaf.len(), b.leaf.len());
    for (m, (la, lb)) in a.leaf.iter().zip(&b.leaf).enumerate() {
        assert!(
            la.equal_wire(lb, a.shape.float_meas.test(m as u32)),
            "leaf {m} mismatch: {la:?} vs {lb:?}"
        );
    }
    assert_eq!(a.dims.len(), b.dims.len());
    for (da, db) in a.dims.iter().zip(&b.dims) {
        assert_eq!(da.groups.len(), db.groups.len());
        for (ga, gb) in da.groups.iter().zip(&db.groups) {
            assert_eq!(ga.keys, gb.keys);
            assert_eq!(ga.cnt, gb.cnt);
            for m in 0..usize::from(a.shape.nmeas) {
                assert_eq!(ga.m[m].nn, gb.m[m].nn);
                if a.shape.float_meas.test(m as u32) {
                    assert_eq!(ga.m[m].sum_f.to_bits(), gb.m[m].sum_f.to_bits());
                } else {
                    assert_eq!(ga.m[m].sum, gb.m[m].sum);
                }
                if a.shape.minmax {
                    assert_eq!(ga.ext[m], gb.ext[m]);
                }
            }
            assert_eq!(ga.bins, gb.bins);
        }
    }
    assert_eq!(a.dsets, b.dsets);
}

#[test]
fn cube_wire_roundtrip_legacy_le32_and_wide_48_to_128_measures() {
    let host = TestLz4Host::default();
    for &nmeas in &[4u16, 16, 32, 48, 64, 65, 96, 128] {
        let shape = build_shape(nmeas, 2, true, 2);
        let cube = populate_cube(shape, 25);

        // Raw round-trip (no LZ4).
        let mut raw = Vec::new();
        encode_cube(&cube, None, &mut raw).unwrap();
        let dec_raw = decode_cube(&raw, None).unwrap();
        assert_cubes_equal(&cube, &dec_raw);

        // LZ4-compressed round-trip.
        let mut packed = Vec::new();
        encode_cube(&cube, Some(&host), &mut packed).unwrap();
        let dec_lz4 = decode_cube(&packed, Some(&host)).unwrap();
        assert_cubes_equal(&cube, &dec_lz4);
    }
}

#[test]
fn meas_mask_wire_is_single_varint_for_le64_and_two_varints_for_gt64() {
    let m32 = SiftMeasMask::from_u32(0x1055);
    let mut b32 = Vec::new();
    m32.encode_wire(32, &mut b32);
    let mut b64 = Vec::new();
    m32.encode_wire(64, &mut b64);
    assert_eq!(b32, b64);
    assert_eq!(b32.len(), m32.wire_len(32));

    let mut m128 = m32;
    m128.set(65);
    m128.set(127);
    let mut b128 = Vec::new();
    m128.encode_wire(128, &mut b128);
    assert!(b128.len() > b32.len());
    let (dec, used) = SiftMeasMask::decode_wire(&b128, 128).unwrap();
    assert_eq!(used, b128.len());
    assert_eq!(dec, m128);
}

#[test]
fn base_bins_pad_zero_below_32_and_pad_two_at_or_above_32() {
    // Below 32 measures -> pad == 0 (8-byte header + cuts only).
    let mut mask_lo = SiftMeasMask::ZERO;
    mask_lo.set(0);
    mask_lo.set(31);
    let cuts = make_cuts(128);
    let bins_lo = base_bins_of(mask_lo, Some(&cuts), None);
    let wire_lo = encode_base_bins(&bins_lo);
    let hdr_mask = u32::from_le_bytes(wire_lo[0..4].try_into().unwrap());
    let hdr_pad = u32::from_le_bytes(wire_lo[4..8].try_into().unwrap());
    assert_eq!(hdr_mask, (1u32 << 0) | (1u32 << 31));
    assert_eq!(hdr_pad, 0);
    assert_eq!(wire_lo.len(), 8 + 2 * 16);
    let dec_lo = decode_base_bins(&wire_lo, None).unwrap();
    assert_eq!(dec_lo.bin_meas, mask_lo);
    assert_eq!(dec_lo.bin_cut[31], cuts[31]);

    // At/above 32 measures -> bin_meas == 0, pad == 2 (SIFT_SCOPE_MEAS_WORDS), followed by w[0..2].
    let mut mask_hi = SiftMeasMask::ZERO;
    mask_hi.set(3);
    mask_hi.set(32);
    mask_hi.set(99);
    let bins_hi = base_bins_of(mask_hi, Some(&cuts), None);
    let wire_hi = encode_base_bins(&bins_hi);
    let hi_hdr_mask = u32::from_le_bytes(wire_hi[0..4].try_into().unwrap());
    let hi_hdr_pad = u32::from_le_bytes(wire_hi[4..8].try_into().unwrap());
    assert_eq!(hi_hdr_mask, 0);
    assert_eq!(hi_hdr_pad, 2);
    assert_eq!(wire_hi.len(), 8 + 16 + 3 * 16);
    let dec_hi = decode_base_bins(&wire_hi, None).unwrap();
    assert_eq!(dec_hi.bin_meas, mask_hi);
    assert_eq!(dec_hi.bin_cut[32], cuts[32]);
    assert_eq!(dec_hi.bin_cut[99], cuts[99]);
}

#[test]
fn map_meas_roundtrip_and_cube_growth_widening() {
    let mut maps = SiftScopeMapMeasures {
        built_n: 2,
        ..Default::default()
    };
    for i in 0..4u16 {
        maps.entries.push(SiftScopeMapMeasure {
            slot: 2 + i,
            val_leaf: 10,
            key_leaf: 11,
            key: format!("metric_{i}"),
            has_bins: true,
            complete: true,
            bin_cut: [1.0 + f64::from(i), 5.0 + f64::from(i)],
        });
    }
    let wire = encode_map_meas(&maps).unwrap();
    let dec = decode_map_meas(&wire).unwrap();
    assert_eq!(dec.entries.len(), 4);
    assert_eq!(dec.built_n, 2);
    assert_eq!(dec.entries[3].key, "metric_3");
    assert_eq!(dec.slot_cut[5], [4.0, 8.0]);

    // Cube written before map_meas grew (4 measures: 2 base + 2 map) widens to 6 measures.
    let mut old_shape = build_shape(4, 1, false, 0);
    old_shape.float_meas.set(2);
    old_shape.bin_meas.set(2);
    let mut cube = populate_cube(old_shape, 5);
    fit_cube_to_map_measures(&dec, false, &mut cube).unwrap();
    assert_eq!(cube.shape.nmeas, 6);
    assert!(cube.shape.float_meas.test(4));
    assert!(cube.shape.float_meas.test(5));
    assert_eq!(cube.leaf[4].nnull, cube.row_count);
    assert_eq!(cube.leaf[5].nnull, cube.row_count);
}

#[test]
fn dayblock_sparse_key_pack_and_widen_over_64_measures() {
    let host = TestLz4Host::default();
    let narrow_shape = build_shape(16, 0, false, 0);
    let wide_shape = build_shape(80, 0, false, 0);
    let narrow_cuts = make_cuts(16);
    let wide_cuts = make_cuts(80);

    let mut dt = SiftScopeDayTable::new(narrow_shape);
    // Add singleton days across 3 different months.
    let day_ids = [1000i32, 1002, 1035, 1070];
    for (idx, &day_id) in day_ids.iter().enumerate() {
        let ts = scope_day_start(day_id) + (idx as i64) * 1_000_000;
        if idx < 2 {
            let meas: Vec<_> = (0..16)
                .map(|m| {
                    if narrow_shape.float_meas.test(m as u32) {
                        Some(Ok(((m as f64) + 1.5).to_bits() as i64))
                    } else {
                        Some(Ok((m as i64) * 10 + idx as i64))
                    }
                })
                .collect();
            let row = ScopeRowInput {
                time: Some(ts),
                meas: &meas,
                dims: &[],
                dsets: &[],
            };
            dt.add_row(narrow_shape, &row, Some(&narrow_cuts));
        } else {
            // Triggers `dayblock_widen` from 16 -> 80 measures!
            let meas: Vec<_> = (0..80)
                .map(|m| {
                    if wide_shape.float_meas.test(m as u32) {
                        Some(Ok(((m as f64) + 2.5).to_bits() as i64))
                    } else {
                        Some(Ok((m as i64) * 7 + idx as i64))
                    }
                })
                .collect();
            let row = ScopeRowInput {
                time: Some(ts),
                meas: &meas,
                dims: &[],
                dsets: &[],
            };
            dt.add_row(wide_shape, &row, Some(&wide_cuts));
        }
    }
    dt.sort();
    assert_eq!(dt.shape.nmeas, 80);
    // Early days gained trailing measures as all-NULL.
    assert_eq!(dt.entries[0].leaves[79].nnull, 1);
    assert_eq!(dt.entries[3].leaves[79].nnull, 0);

    // Pack first month as single-month sparse DayBlock.
    let m0 = scope_month_of(scope_day_start(day_ids[0]));
    let (m_bytes, m_entry) = pack_dayblock_month(0, m0, &dt, 0, 2, Some(&host)).unwrap();
    assert_ne!(m_entry.flags & SIFT_DAYBLOCK_SPARSE, 0);
    let mut unpacked_m = SiftScopeDayTable::default();
    unpack_dayblock_to_table(&m_bytes, &m_entry, &mut unpacked_m, Some(&host)).unwrap();
    assert_eq!(unpacked_m.entries.len(), 2);
    assert_eq!(unpacked_m.shape.nmeas, 80);

    // Pack all 3 months into one multi-month key-packed DayBlock.
    let (kp_bytes, kp_entry) = pack_dayblock_key(0, &dt, Some(&host)).unwrap().unwrap();
    assert_ne!(kp_entry.flags & SIFT_DAYBLOCK_KEY_PACK, 0);
    let mut unpacked_kp = SiftScopeDayTable::default();
    unpack_dayblock_to_table(&kp_bytes, &kp_entry, &mut unpacked_kp, Some(&host)).unwrap();
    unpacked_kp.sort();
    assert_eq!(unpacked_kp.entries.len(), 4);
    assert_eq!(
        unpacked_kp.entries[3].leaves[70].sum,
        dt.entries[3].leaves[70].sum
    );
}
