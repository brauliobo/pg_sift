#![forbid(unsafe_code)]

use sift_f2_preagg::compact::{pack_granule, unpack_granule};
use sift_f2_preagg::distinct::DistinctSet;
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

#[test]
fn cube_layout_matches_pg_cell_offsets() {
    assert_eq!(size_of::<PreaggCubeDesc>(), 152);
    assert_eq!(std::mem::offset_of!(PreaggCubeDesc, cells_off), 8);
    assert_eq!(std::mem::offset_of!(PreaggCubeDesc, bin_cut), 136);
    for flags in 0..=u8::MAX {
        for bin_meas in [0, 1] {
            let cd = PreaggCubeDesc {
                flags,
                bin_meas,
                ..make_full_featured_cube()
            };
            let bins = if bin_meas == 0 { 0 } else { 24 };
            let enums = 48 * usize::from(flags & 16 != 0) + 16 * usize::from(flags & 32 != 0);
            let fact = usize::from(flags & 8 != 0) * (8 + 4 * 48 + bins + enums);
            let refs = 144 + 4 * 48 + bins + fact;
            let ndist = if bin_meas == 0 { 2 } else { 12 };
            assert_eq!(cd.refs_offset(), refs);
            assert_eq!(cd.cell_ndist(), ndist);
            for slot in 0..ndist {
                assert_eq!(cd.dist_offset(slot), refs + 16 + slot * 8);
            }
            assert_eq!(cd.cell_size(), refs + 16 + ndist * 8);
        }
    }
}

#[test]
fn planned_selective_microblock_io_matches_full_decode() -> Result<(), sift_host::SiftError> {
    use sift_f2_preagg::{
        DimBound, PreaggReadSpec, PreaggSoaGran, soa_decode_planned_blocks_into,
        soa_decode_planned_blocks_into_soa, soa_gran_pack, soa_gran_unpack_projected_into_soa,
        soa_plan_blocks,
    };
    use sift_f2_preagg::soa_read::soa_gran_unpack_projected_into;

    let cd = make_full_featured_cube();
    let cells = make_rich_cells(&cd, 400, 4, true, false, true);
    let mut wire = Vec::new();
    soa_gran_pack(&cd, &cells, true, &mut wire);

    let mut spec = PreaggReadSpec {
        bound_mask: 1,
        ..PreaggReadSpec::default()
    };
    spec.dim_bound[0] = DimBound {
        has_lo: true,
        has_hi: true,
        lo: 31 * 5 - 500,
        hi: 31 * 350 - 500,
        require_nonnull: true,
        spans: vec![(31 * 5 - 500, 31 * 5 - 500), (31 * 350 - 500, 31 * 350 - 500)],
        ..DimBound::default()
    };

    // Short peek requests exact directory size.
    let short = soa_plan_blocks(&cd, &wire[..16], wire.len() as u64, &spec)?;
    assert!(short.verdict.need_bytes > 16);
    assert!((short.verdict.need_bytes as usize) < wire.len());

    // Directory-only parse produces surviving micro-block plan without touching payload.
    let plan = soa_plan_blocks(
        &cd,
        &wire[..short.verdict.need_bytes as usize],
        wire.len() as u64,
        &spec,
    )?;
    assert!(!plan.verdict.pruned_all && !plan.verdict.budget_exceeded);
    assert!(plan.kept_blocks.len() > 0 && plan.kept_blocks.len() < plan.verdict.blocks_total as usize);

    // Extract ONLY surviving micro-block byte ranges.
    let payload_off = plan.payload_off as usize;
    let blk_slices: Vec<&[u8]> = plan
        .kept_blocks
        .iter()
        .map(|kb| {
            let s = payload_off + kb.block_off as usize;
            &wire[s..s + kb.block_len as usize]
        })
        .collect();
    let selective_bytes: usize = blk_slices.iter().map(|b| b.len()).sum();
    assert!(selective_bytes * 2 < wire.len());

    // AoS planned decode matches full-wire decode byte-for-byte.
    let mut full_aos = Vec::new();
    let full_res = soa_gran_unpack_projected_into(&cd, &wire, Some(&spec), |n| {
        full_aos.resize(n, 0);
        Some(&mut full_aos)
    })?;
    let mut planned_aos = Vec::new();
    let planned_res =
        soa_decode_planned_blocks_into(&cd, &plan, &blk_slices, Some(&spec), |n| {
            planned_aos.resize(n, 0);
            Some(&mut planned_aos)
        })?;
    assert_eq!(planned_res.ncells, full_res.ncells);
    assert_eq!(planned_res.stats.blocks_decoded, full_res.stats.blocks_decoded);
    assert_eq!(planned_res.stats.blocks_pruned, full_res.stats.blocks_pruned);
    assert_eq!(planned_aos, full_aos);

    // SoA planned decode matches full-wire SoA decode identically.
    let mut soa_spec = spec.clone();
    soa_spec.soa_only = true;
    soa_spec.dim_mask = 0b101;
    soa_spec.meas_mask = 0b011;
    let mut full_soa = PreaggSoaGran::default();
    let f_soa = soa_gran_unpack_projected_into_soa(&cd, &wire, Some(&soa_spec), &mut full_soa)?;
    let mut planned_soa = PreaggSoaGran::default();
    let p_soa = soa_decode_planned_blocks_into_soa(
        &cd,
        &plan,
        &blk_slices,
        Some(&soa_spec),
        &mut planned_soa,
    )?;
    assert_eq!(p_soa.ncells, f_soa.ncells);
    assert_eq!(planned_soa, full_soa);

    // All-pruned case yields empty kept_blocks.
    let mut miss_spec = PreaggReadSpec {
        bound_mask: 1,
        ..PreaggReadSpec::default()
    };
    miss_spec.dim_bound[0] = DimBound::range(999_999, 999_999);
    let miss_plan = soa_plan_blocks(
        &cd,
        &wire[..short.verdict.need_bytes as usize],
        wire.len() as u64,
        &miss_spec,
    )?;
    assert!(miss_plan.verdict.pruned_all);
    assert!(miss_plan.kept_blocks.is_empty());
    Ok(())
}

#[test]
fn predicate_first_prefilter_matches_post_filter_and_skips_unprojected_fact_streams()
-> Result<(), sift_host::SiftError> {
    use sift_f2_preagg::soa_read::soa_gran_unpack_projected_into;
    use sift_f2_preagg::{DimBound, PreaggReadSpec, soa_gran_pack};

    let cd = make_full_featured_cube();
    let cells = make_rich_cells(&cd, 40, 8, true, false, true);
    let mut wire = Vec::new();
    soa_gran_pack(&cd, &cells, true, &mut wire);
    let csize = cd.cell_size();

    let mut full_aos = Vec::new();
    let full_res = soa_gran_unpack_projected_into(&cd, &wire, None, |n| {
        full_aos.resize(n, 0);
        Some(&mut full_aos)
    })?;
    assert_eq!(full_res.ncells, cells.len());

    // 1. Multi-dim range + multi-span + non-null filter (partial match inside blocks).
    let mut spec = PreaggReadSpec {
        bound_mask: 0b101,
        ..PreaggReadSpec::default()
    };
    spec.dim_bound[0] = DimBound {
        has_lo: true,
        has_hi: true,
        lo: 31 * 3 - 500,
        hi: 31 * 28 - 500,
        require_nonnull: true,
        spans: vec![
            (31 * 3 - 500, 31 * 4 - 500),
            (31 * 27 - 500, 31 * 28 - 500),
        ],
        ..DimBound::default()
    };
    spec.dim_bound[2] = DimBound::range(19_005, 19_035);

    let mut filt_aos = Vec::new();
    let filt_res = soa_gran_unpack_projected_into(&cd, &wire, Some(&spec), |n| {
        filt_aos.resize(n, 0);
        Some(&mut filt_aos)
    })?;
    let expected: Vec<u8> = cells
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            let k0 = c.hdr.keys[0];
            let k0_ok = (c.hdr.dim_null_mask & 1) == 0
                && ((k0 >= 31 * 3 - 500 && k0 <= 31 * 4 - 500)
                    || (k0 >= 31 * 27 - 500 && k0 <= 31 * 28 - 500));
            let k2_ok = (c.hdr.dim_null_mask & 4) == 0
                && c.hdr.keys[2] >= 19_005
                && c.hdr.keys[2] <= 19_035;
            k0_ok && k2_ok
        })
        .flat_map(|(i, _)| full_aos[i * csize..(i + 1) * csize].iter().copied())
        .collect();
    assert!(filt_res.ncells > 0 && filt_res.ncells < cells.len());
    assert_eq!(filt_res.ncells * csize, expected.len());
    assert_eq!(&filt_aos[..filt_res.ncells * csize], expected.as_slice());

    // 2. require_null on dim 1.
    let mut null_spec = PreaggReadSpec {
        bound_mask: 0b010,
        ..PreaggReadSpec::default()
    };
    null_spec.dim_bound[1] = DimBound {
        require_null: true,
        ..DimBound::default()
    };
    let mut null_aos = Vec::new();
    let null_res = soa_gran_unpack_projected_into(&cd, &wire, Some(&null_spec), |n| {
        null_aos.resize(n, 0);
        Some(&mut null_aos)
    })?;
    let expected_null: Vec<u8> = cells
        .iter()
        .enumerate()
        .filter(|(_, c)| (c.hdr.dim_null_mask & 2) != 0)
        .flat_map(|(i, _)| full_aos[i * csize..(i + 1) * csize].iter().copied())
        .collect();
    assert_eq!(null_res.ncells * csize, expected_null.len());
    assert_eq!(
        &null_aos[..null_res.ncells * csize],
        expected_null.as_slice()
    );

    // 3. Narrow projection with need_fact=true, need_bins=false, meas_mask=0b0010 skips
    // unprojected elem/fact measures & bins streams (strictly fewer stream_bytes_decoded)
    // while matching full decode on projected fact_count, fact_measures[1], and fact_enum.
    let narrow_spec = PreaggReadSpec {
        dim_mask: 0b001,
        meas_mask: 0b0010,
        dist_mask: 0,
        sketch_mask: 0,
        need_bins: false,
        need_fact: true,
        ..PreaggReadSpec::default()
    };
    let mut narrow_aos = Vec::new();
    let narrow_res = soa_gran_unpack_projected_into(&cd, &wire, Some(&narrow_spec), |n| {
        narrow_aos.resize(n, 0);
        Some(&mut narrow_aos)
    })?;
    assert_eq!(narrow_res.ncells, cells.len());
    assert!(narrow_res.stats.stream_bytes_decoded < full_res.stats.stream_bytes_decoded);
    let m1_off = 144 + 48;
    let fact_off = 144 + 4 * 48 + 24;
    let fm1_off = fact_off + 8 + 48;
    let fenum_off = fact_off + 8 + 4 * 48 + 24;
    for i in 0..cells.len() {
        let a = &narrow_aos[i * csize..(i + 1) * csize];
        let b = &full_aos[i * csize..(i + 1) * csize];
        assert_eq!(&a[m1_off..m1_off + 48], &b[m1_off..m1_off + 48]);
        assert_eq!(&a[fact_off..fact_off + 8], &b[fact_off..fact_off + 8]);
        assert_eq!(&a[fm1_off..fm1_off + 48], &b[fm1_off..fm1_off + 48]);
        assert_eq!(&a[fenum_off..fenum_off + 64], &b[fenum_off..fenum_off + 64]);
    }
    Ok(())
}
