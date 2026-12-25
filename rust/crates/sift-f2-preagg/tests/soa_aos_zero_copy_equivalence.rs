#![forbid(unsafe_code)]

use sift_f2_preagg::compact::{pack_granule, unpack_granule};
use sift_f2_preagg::distinct::DistinctSet;
use sift_f2_preagg::soa_pack::{
    SIFT_SOA_SLICE_BLOCKS, SIFT_SOA_SLICE_ROW, SIFT_SOA_SLICE_SEEK_BLOCKS, soa_gran_pack,
};
use sift_f2_preagg::soa_prune::{DimBound, PreaggReadSpec};
use sift_f2_preagg::soa_read::{soa_gran_unpack_projected, soa_gran_unpack_projected_into};
use sift_f2_preagg::wire::cube::compact_gran_unpack_into;
use sift_f2_preagg::wire::{
    DimKind, MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggDistRef, PreaggElemEnum,
    PreaggMeasure, PreaggSketchRef, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN,
    SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_LIST, SIFT_PCUBE_PER_FACT, SIFT_PDIST_INLINE_I64,
    SIFT_PDIST_INLINE_U32, SIFT_PDIST_OVERFLOW, SIFT_PGRP_DIST_OVERFLOW, WireLayout, enum_hash,
};

fn make_full_featured_cube() -> PreaggCubeDesc {
    let mut cd = PreaggCubeDesc {
        ndims: 3,
        nmeasures: 4,
        ndistinct: 2,
        flags: SIFT_PCUBE_ELEMENTS
            | SIFT_PCUBE_LIST
            | SIFT_PCUBE_PER_FACT
            | SIFT_PCUBE_ELEM_ENUM
            | SIFT_PCUBE_ELEM_ENUM_NN,
        bin_meas: 1,
        nsketches: 2,
        enum_leaf: 8,
        bin_cut: [10.0, 50.0],
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 0;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.dim_leaf[1] = 1;
    cd.dim_kind[1] = DimKind::Dict32 as u8;
    cd.dim_leaf[2] = 2;
    cd.dim_kind[2] = DimKind::TsDay as u8;

    cd.meas_leaf[0] = 3;
    cd.meas_kind[0] = MeasKind::Int64 as u8;
    cd.meas_leaf[1] = 4;
    cd.meas_kind[1] = MeasKind::F8 as u8;
    cd.meas_leaf[2] = 5;
    cd.meas_kind[2] = MeasKind::Num64 as u8;
    cd.meas_leaf[3] = 6;
    cd.meas_kind[3] = MeasKind::F4 as u8;

    cd.dist_leaf[0] = 7;
    cd.dist_leaf[1] = 9;
    cd
}

fn make_rich_cells(
    cd: &PreaggCubeDesc,
    nentities: usize,
    per_entity: usize,
    elidable_bins: bool,
    alias_fact_count: bool,
    mixed_fact: bool,
) -> Vec<PreaggCell> {
    let mut cells = Vec::with_capacity(nentities * per_entity);
    let mut dist = Vec::new();
    let h_pos = enum_hash(b"positive");
    let h_neg = enum_hash(b"negative");
    let h_neu = enum_hash(b"neutral");

    for e in 0..nentities {
        let eid = (e as i64) * 31 - 500;
        for sub in 0..per_entity {
            let mut c = PreaggCell::empty_for_cube(cd);
            c.hdr.row_count = (sub as u64) + 2;
            c.hdr.keys[0] = eid;
            if (e + sub) % 7 == 0 {
                c.hdr.dim_null_mask |= 1u16 << 1;
            } else {
                c.hdr.keys[1] = (sub as i64) * 3 + 1;
            }
            if (e + sub) % 11 == 0 {
                c.hdr.dim_null_mask |= 1u16 << 2;
            } else {
                c.hdr.keys[2] = 19_000 + (e as i64) + (sub as i64);
            }
            if (e + sub) % 9 == 0 {
                c.hdr.flags |= SIFT_PGRP_DIST_OVERFLOW;
            }

            // Measure 0: Int64 (singleton + multi-row + wide 128-bit sum)
            if sub % 5 != 0 {
                c.measures[0].add_i64(eid * 1000 + (sub as i64));
                if sub % 2 == 0 {
                    c.measures[0].add_i64(i64::MAX / 2);
                    c.measures[0].add_i64(i64::MAX / 2);
                }
            }

            // Measure 1: F8 (exact int, scaled, fractional, -0.0, Inf, NaN)
            let fv = match (e + sub) % 6 {
                0 => 12.0,
                1 => 12.25,
                2 => 2.345_678_901_2,
                3 => -0.0,
                4 => f64::INFINITY,
                _ => -42.5,
            };
            c.measures[1].add_f8(fv, true);
            if sub % 2 == 0 {
                c.measures[1].add_f8(fv + 1.5, true);
            }

            // Measure 2: Num64 with scale
            c.measures[2].scale_or_special = 2;
            c.measures[2].add_i64(1050 + (e as i64) * 3);

            // Measure 3: F4 (aliased in fact_measures when alias mode)
            c.measures[3].add_f8(3.5 + (sub as f64), true);

            // Bins
            let mut bs = PreaggBins::default();
            if elidable_bins {
                bs.n[1] = 1;
                bs.n[2] = (c.hdr.row_count - 1) as u32;
            } else {
                bs.n[0] = 1;
                bs.n[3] = 2;
                bs.n[4] = 1;
            }
            c.bins = Some(bs);

            // Per-fact fields
            c.fact_count = if alias_fact_count {
                c.hdr.row_count
            } else {
                c.hdr.row_count + 3
            };
            // fact_measures[0]: FULL
            c.fact_measures[0].add_f8((eid as f64) * 0.5, true);
            // fact_measures[1]: MIXED or FULL
            c.fact_measures[1] = if mixed_fact && sub % 2 == 0 {
                c.measures[1]
            } else {
                let mut fm = PreaggMeasure::default_for_kind(MeasKind::F8);
                fm.add_f8(7.5 + (sub as f64) * 0.25, true);
                fm
            };
            // fact_measures[2]: OMIT (leave default F8)
            // fact_measures[3]: ALIAS_ELEM
            c.fact_measures[3] = c.measures[3];

            // fact_bins: MIXED or ALIAS or FULL
            c.fact_bins = Some(if mixed_fact && sub % 2 == 1 {
                let mut fb = PreaggBins::default();
                fb.n[0] = 1;
                fb.n[4] = c.fact_count.saturating_sub(1) as u32;
                fb
            } else {
                bs
            });

            // fact_enum + fact_enum_nn (mix nn == cnt on slot 0, nn != cnt on slot 1)
            let mut ee = PreaggElemEnum::default();
            ee.hash[0] = h_pos;
            ee.cnt[0] = 1;
            ee.hash[1] = if sub % 2 == 0 { h_neg } else { h_neu };
            ee.cnt[1] = (c.hdr.row_count - 1) as u32;
            c.fact_enum = Some(ee);
            c.fact_enum_nn = Some([1, ee.cnt[1].saturating_add(1), 0, 0]);

            // Sketches
            c.sketches[0] = PreaggSketchRef {
                off: (e * 16 + sub) as u32,
                len: if sub % 2 == 0 { 64 } else { 0 },
            };
            c.sketches[1] = PreaggSketchRef {
                off: (e * 32 + sub) as u32,
                len: 128,
            };

            // Distinct sets across multiple slots & modes:
            // slot 0: general mixed modes via DistinctSet
            let mut ds = DistinctSet::new(true);
            ds.add_i64(eid * 10 + 1, 1);
            if sub % 3 == 0 {
                ds.add_i64(eid * 10 + 2, 2);
            }
            c.dists[0] = ds.write_to(&mut dist, None);

            // slot 1: all INLINE_I64
            c.dists[1] = PreaggDistRef {
                off: ((eid + sub as i64) as i32) as u32,
                len: 0,
                mode: SIFT_PDIST_INLINE_I64,
                count: 2,
            };
            // slot 2: all INLINE_U32
            c.dists[2] = PreaggDistRef {
                off: (e * 10 + sub) as u32,
                len: 0,
                mode: SIFT_PDIST_INLINE_U32,
                count: 1,
            };
            // slot 6 (second distinct leaf, bin 0): OVERFLOW on alternating cells
            if sub % 2 == 0 {
                c.dists[6] = PreaggDistRef {
                    off: 0,
                    len: 0,
                    mode: SIFT_PDIST_OVERFLOW,
                    count: 0,
                };
            }

            cells.push(c);
        }
    }
    cells
}

fn assert_aos_byte_exact(
    cd: &PreaggCubeDesc,
    wire: &[u8],
    spec: Option<&PreaggReadSpec>,
) -> Result<(), Box<dyn std::error::Error>> {
    let ref_res = soa_gran_unpack_projected(cd, wire, spec)?;
    let mut ref_aos = Vec::with_capacity(ref_res.cells.len() * cd.cell_size());
    for cell in &ref_res.cells {
        cell.encode_aos_into(cd, WireLayout::Compact, &mut ref_aos);
    }

    // Pre-fill target buffer with sentinel 0xAA to prove zero stale bytes survive.
    let mut fast_aos = Vec::new();
    let mut alloc_calls = 0usize;
    let fast_res = soa_gran_unpack_projected_into(cd, wire, spec, |total_bytes| {
        alloc_calls += 1;
        fast_aos.resize(total_bytes, 0xAA);
        Some(fast_aos.as_mut_slice())
    })?;

    assert_eq!(fast_res.ncells, ref_res.ncells);
    assert_eq!(fast_res.pruned_all, ref_res.pruned_all);
    assert_eq!(fast_res.budget_exceeded, ref_res.budget_exceeded);
    assert_eq!(fast_res.stats, ref_res.stats);
    if ref_res.ncells == 0 {
        assert_eq!(alloc_calls, 0);
        assert!(fast_aos.is_empty());
    } else {
        assert_eq!(alloc_calls, 1);
    }
    assert_eq!(fast_aos.len(), ref_aos.len());
    assert_eq!(fast_aos, ref_aos);
    Ok(())
}

#[test]
fn flat_aos_decoder_matches_reference_byte_for_byte_across_layouts_and_projections()
-> Result<(), Box<dyn std::error::Error>> {
    let cd = make_full_featured_cube();

    let datasets = [
        // Tiny slice (< 32 cells) -> SIFT_SOA_SLICE_ROW
        (
            make_rich_cells(&cd, 4, 4, true, true, true),
            true,
            SIFT_SOA_SLICE_ROW,
        ),
        // v8 large SoA blocks (elided bins, aliased fact_count, mixed fact)
        (
            make_rich_cells(&cd, 96, 8, true, true, true),
            false,
            SIFT_SOA_SLICE_BLOCKS,
        ),
        // v9 64-cell seek micro-blocks (non-elided RAW bins, non-aliased fact_count, full fact)
        (
            make_rich_cells(&cd, 128, 8, false, false, false),
            true,
            SIFT_SOA_SLICE_SEEK_BLOCKS,
        ),
        // v9 64-cell seek micro-blocks (elided bins + mixed fact + aliased fact_count)
        (
            make_rich_cells(&cd, 160, 8, true, true, true),
            true,
            SIFT_SOA_SLICE_SEEK_BLOCKS,
        ),
    ];

    for (cells, enable_seek, expected_kind) in datasets {
        let mut wire = Vec::new();
        soa_gran_pack(&cd, &cells, enable_seek, &mut wire);
        assert_eq!(wire[0], expected_kind);

        // Full unpack (spec = None)
        assert_aos_byte_exact(&cd, &wire, None)?;

        // Partial projections (dims, measures, bins, fact, sketches, dists)
        let specs = [
            PreaggReadSpec::default(),
            PreaggReadSpec {
                dim_mask: 0b001,
                meas_mask: 0b0101,
                dist_mask: 0b101,
                sketch_mask: 0,
                need_bins: false,
                need_fact: false,
                ..PreaggReadSpec::default()
            },
            // Lazy ensure_aos_meas_flat + ensure_aos_bins_flat triggered by ALIAS/MIXED fact!
            PreaggReadSpec {
                dim_mask: 0b010,
                meas_mask: 0,
                dist_mask: 0,
                sketch_mask: 1,
                need_bins: false,
                need_fact: true,
                ..PreaggReadSpec::default()
            },
            PreaggReadSpec {
                dim_mask: 0,
                meas_mask: 0b1010,
                dist_mask: 1u64 << 6,
                sketch_mask: 0,
                need_bins: true,
                need_fact: false,
                ..PreaggReadSpec::default()
            },
            // Selective block pruning via range + in_keys
            PreaggReadSpec::default().with_dim_bound(0, DimBound::range(-100, 1500)),
            PreaggReadSpec::default().with_dim_bound(0, DimBound::in_keys(&[-500, 120, 430, 2600])),
            // Total pruning (pruned_all == true)
            PreaggReadSpec::default().with_dim_bound(0, DimBound::eq_key(999_999_999)),
            // Work budget exceeded
            PreaggReadSpec {
                max_stored_work: 1.0,
                cell_work: 1.0,
                ..PreaggReadSpec::default()
            },
        ];

        for spec in &specs {
            assert_aos_byte_exact(&cd, &wire, Some(spec))?;
        }
    }

    // Empty wire
    assert_aos_byte_exact(&cd, &[], None)?;
    Ok(())
}

#[test]
fn flat_aos_decoder_simple_cube_without_bins_fact_or_dist() -> Result<(), Box<dyn std::error::Error>>
{
    let mut cd = PreaggCubeDesc {
        ndims: 2,
        nmeasures: 2,
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 0;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.dim_leaf[1] = 1;
    cd.dim_kind[1] = DimKind::Int64 as u8;
    cd.meas_leaf[0] = 2;
    cd.meas_kind[0] = MeasKind::Int64 as u8;
    cd.meas_leaf[1] = 3;
    cd.meas_kind[1] = MeasKind::F8 as u8;

    let mut cells = Vec::with_capacity(1024);
    for e in 0..256i64 {
        for s in 0..4i64 {
            let mut c = PreaggCell::empty_for_cube(&cd);
            c.hdr.row_count = (s as u64) + 1;
            c.hdr.keys[0] = e * 10;
            c.hdr.keys[1] = s;
            c.measures[0].add_i64(e + s);
            c.measures[1].add_f8((e as f64) * 0.125, true);
            cells.push(c);
        }
    }

    let mut wire_v9 = Vec::new();
    soa_gran_pack(&cd, &cells, true, &mut wire_v9);
    assert_eq!(wire_v9[0], SIFT_SOA_SLICE_SEEK_BLOCKS);
    assert_aos_byte_exact(&cd, &wire_v9, None)?;
    let spec = PreaggReadSpec {
        dim_mask: 0b01,
        meas_mask: 0b01,
        ..PreaggReadSpec::default()
    }
    .with_dim_bound(0, DimBound::in_keys(&[100, 350, 990]));
    assert_aos_byte_exact(&cd, &wire_v9, Some(&spec))?;
    Ok(())
}

#[test]
fn compact_granules_decode_in_place_like_the_cell_by_cell_encoding()
-> Result<(), Box<dyn std::error::Error>> {
    let full = make_full_featured_cube();
    let bare = PreaggCubeDesc {
        ndims: 1,
        ..PreaggCubeDesc::default()
    };
    let cases = [
        (full, make_rich_cells(&full, 4, 4, true, true, true)),
        (full, make_rich_cells(&full, 16, 8, false, false, false)),
        (full, vec![PreaggCell::empty_for_cube(&full); 3]),
        (bare, vec![PreaggCell::empty_for_cube(&bare); 2]),
    ];
    for (cd, cells) in cases {
        let mut wire = Vec::new();
        pack_granule(&cd, &cells, &mut wire);
        let mut reference = Vec::new();
        for cell in unpack_granule(&cd, &wire)? {
            cell.encode_aos_into(&cd, WireLayout::Compact, &mut reference);
        }
        let mut aos = vec![0xAAu8; reference.len()];
        assert_eq!(
            compact_gran_unpack_into(&cd, &wire, |n| aos.get_mut(..n))?,
            cells.len()
        );
        assert_eq!(aos, reference);
    }
    Ok(())
}

#[test]
fn compact_in_place_decode_rejects_damaged_wire_and_short_buffers() {
    let cd = make_full_featured_cube();
    let mut wire = Vec::new();
    pack_granule(
        &cd,
        &make_rich_cells(&cd, 2, 2, true, true, true),
        &mut wire,
    );
    let mut aos = vec![0u8; 4 * cd.cell_size()];
    let trailing = [wire.as_slice(), &[0]].concat();
    for damaged in [&wire[..wire.len() - 1], &trailing, &[0]] {
        assert!(compact_gran_unpack_into(&cd, damaged, |n| aos.get_mut(..n)).is_err());
    }
    assert!(compact_gran_unpack_into(&cd, &wire, |_| None).is_err());
    assert!(compact_gran_unpack_into(&cd, &wire, |n| aos.get_mut(..n - 1)).is_err());
    assert!(matches!(
        compact_gran_unpack_into(&cd, &[], |_| None),
        Ok(0)
    ));
}
