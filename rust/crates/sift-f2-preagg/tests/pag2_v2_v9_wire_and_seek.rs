#![forbid(unsafe_code)]

use sift_f2_preagg::assemble::{assemble_section, assemble_section_legacy};
use sift_f2_preagg::cond_stream::{
    CondColData, CondOp, CondPred, CondTerm, CondValKind, eval_cond_batch,
};
use sift_f2_preagg::distinct::DistinctSet;
use sift_f2_preagg::family_meta::{
    PreaggCellCounts, PreaggCellCountsHdr, PreaggCubeMeta, PreaggFamilyMeta, PreaggFamilyMetaHdr,
    PreaggGranCount, PreaggRouteInput, serialize_cell_counts, serialize_family_meta,
};
use sift_f2_preagg::reader::PreaggPartReader;
use sift_f2_preagg::soa_codec::{decode_u64, encode_u64, get_bitmap, put_bitmap};
use sift_f2_preagg::soa_pack::{
    SIFT_SOA_SLICE_BLOCKS, SIFT_SOA_SLICE_ROW, SIFT_SOA_SLICE_SEEK_BLOCKS, SoaPackOptions,
    soa_gran_pack,
};
use sift_f2_preagg::soa_prune::{DimBound, PreaggReadSpec};
use sift_f2_preagg::soa_read::{soa_gran_lead_keys, soa_gran_unpack_projected};
use sift_f2_preagg::spec::{SIFT_CFAM_CAP_MEASURES, SIFT_CFAM_CAP_ROW_COUNT};
use sift_f2_preagg::wire::{
    DimKind, MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggDistRef, PreaggElemEnum,
    PreaggGranNulls, PreaggGroupHdr, PreaggMeasure, PreaggSecHdr, PreaggSketchRef,
    PreaggSketchSpec, SIFT_PAG_HAS_DISTINCT, SIFT_PAG_HAS_FLOAT, SIFT_PAG_HAS_PACKED_DIST,
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_LIST,
    SIFT_PCUBE_PER_FACT, SIFT_PREAGG_SEEK_VERSION, SIFT_PREAGG_SOA_VERSION, SIFT_PREAGG_V2_VERSION,
    SIFT_PREAGG_VERSION, Span, WireLayout, detect_wire_layout, enum_hash, lead_bloom_bits,
};

fn make_rich_cube() -> PreaggCubeDesc {
    let mut cd = PreaggCubeDesc {
        ndims: 2,
        nmeasures: 3,
        ndistinct: 1,
        flags: SIFT_PCUBE_ELEMENTS
            | SIFT_PCUBE_LIST
            | SIFT_PCUBE_PER_FACT
            | SIFT_PCUBE_ELEM_ENUM
            | SIFT_PCUBE_ELEM_ENUM_NN,
        bin_meas: 1,
        nsketches: 0,
        enum_leaf: 5,
        bin_cut: [10.0, 50.0],
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 0;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.dim_leaf[1] = 1;
    cd.dim_kind[1] = DimKind::Dict32 as u8;
    cd.meas_leaf[0] = 2;
    cd.meas_kind[0] = MeasKind::Int64 as u8;
    cd.meas_leaf[1] = 3;
    cd.meas_kind[1] = MeasKind::F8 as u8;
    cd.meas_leaf[2] = 4;
    cd.meas_kind[2] = MeasKind::Num64 as u8;
    cd.dist_leaf[0] = 6;
    cd
}

fn make_cells(
    cd: &PreaggCubeDesc,
    nentities: usize,
    per_entity: usize,
) -> (Vec<PreaggCell>, Vec<u8>) {
    let mut cells = Vec::with_capacity(nentities * per_entity);
    let mut dist = Vec::new();
    let h_pos = enum_hash(b"positive");
    let h_neg = enum_hash(b"negative");

    for e in 0..nentities {
        let entity_id = (e as i64) * 17 + 100;
        for sub in 0..per_entity {
            let mut c = PreaggCell::empty_for_cube(cd);
            c.hdr.row_count = (sub as u64) + 2;
            c.hdr.keys[0] = entity_id;
            c.hdr.keys[1] = sub as i64;

            // Int64 measure
            c.measures[0].add_i64(entity_id + (sub as i64) * 5);
            c.measures[0].add_i64(entity_id + (sub as i64) * 5 + 3);

            // Float8 measure (mix exact int, scaled 1/4, fractional, and -0.0)
            let fv = match (e + sub) % 4 {
                0 => 12.0,
                1 => 12.25,
                2 => 2.345_678_901_2,
                _ => -0.0,
            };
            c.measures[1].add_f8(fv, true);
            if sub % 2 == 0 {
                c.measures[1].add_f8(fv + 1.5, true);
            }

            // Num64 measure
            c.measures[2].scale_or_special = 2;
            c.measures[2].add_i64(1050 + (e as i64));

            // Bins summing to row_count (exercises BINS_ELIDE)
            let mut bs = PreaggBins::default();
            bs.n[1] = 1;
            bs.n[2] = (c.hdr.row_count - 1) as u32;
            c.bins = Some(bs);

            // Per-fact fields (exercises FACT_SOA aliasing + enum dict)
            c.fact_count = c.hdr.row_count;
            c.fact_measures[0].add_f8((entity_id as f64) * 0.5, true);
            // Alias float measure 1 on even cells so MIXED mode is exercised
            c.fact_measures[1] = if sub % 2 == 0 {
                c.measures[1]
            } else {
                let mut fm = PreaggMeasure::default_for_kind(MeasKind::F8);
                fm.add_f8(7.5, true);
                fm
            };
            c.fact_measures[2].add_f8(10.5, true);
            c.fact_bins = Some(bs);
            let mut ee = PreaggElemEnum::default();
            ee.hash[0] = h_pos;
            ee.cnt[0] = 1;
            ee.hash[1] = h_neg;
            ee.cnt[1] = (c.hdr.row_count - 1) as u32;
            c.fact_enum = Some(ee);
            c.fact_enum_nn = Some([1, (c.hdr.row_count - 1) as u32, 0, 0]);

            // Distinct set on slot 0 (bin 0)
            let mut ds = DistinctSet::new(true);
            ds.add_i64(entity_id * 10 + 1, 1);
            if sub % 3 == 0 {
                ds.add_i64(entity_id * 10 + 2, 2);
            }
            c.dists[0] = ds.write_to(&mut dist, None);

            cells.push(c);
        }
    }
    (cells, dist)
}

#[test]
fn wire_struct_sizes_match_c_static_asserts() {
    assert_eq!(PreaggSecHdr::WIRE_SIZE, 32);
    assert_eq!(PreaggCubeDesc::V2_WIRE_SIZE, 88);
    assert_eq!(PreaggCubeDesc::WIRE_SIZE, 152);
    assert_eq!(PreaggGroupHdr::V2_WIRE_SIZE, 48);
    assert_eq!(PreaggGroupHdr::WIRE_SIZE, 144);
    assert_eq!(PreaggMeasure::WIRE_SIZE, 48);
    assert_eq!(PreaggBins::WIRE_SIZE, 24);
    assert_eq!(PreaggElemEnum::WIRE_SIZE, 48);
    assert_eq!(PreaggDistRef::WIRE_SIZE, 8);
    assert_eq!(PreaggSketchRef::WIRE_SIZE, 8);
    assert_eq!(PreaggSketchSpec::WIRE_SIZE, 8);
    assert_eq!(PreaggGranNulls::WIRE_SIZE, 8);
    assert_eq!(PreaggFamilyMetaHdr::WIRE_SIZE, 32);
    assert_eq!(PreaggCubeMeta::VER1_WIRE_SIZE, 56);
    assert_eq!(PreaggCubeMeta::WIRE_SIZE, 72);
    assert_eq!(PreaggCellCountsHdr::WIRE_SIZE, 16);
    assert_eq!(PreaggGranCount::WIRE_SIZE, 8);
}

#[test]
fn pag2_all_five_wire_layouts_v2_through_v9_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
    let cd = make_rich_cube();
    let (cells, dist) = make_cells(&cd, 160, 8); // 1,280 cells, 160 distinct lead keys
    let flags = SIFT_PAG_HAS_FLOAT | SIFT_PAG_HAS_DISTINCT | SIFT_PAG_HAS_PACKED_DIST;

    // 1. Legacy v2 (RC1..RC7: 88 B CubeDescV2 + 48 B GroupHdrV2)
    let sec_v2 = assemble_section_legacy(
        WireLayout::LegacyV2,
        &[cd],
        &[Vec::new()],
        &[vec![cells.clone()]],
        flags & !SIFT_PAG_HAS_PACKED_DIST,
        &dist,
    )?;
    assert_eq!(detect_wire_layout(&sec_v2)?, WireLayout::LegacyV2);
    let mut r_v2 = PreaggPartReader::open_bytes(sec_v2, 8, 0)?;
    assert_eq!(r_v2.hdr().version, SIFT_PREAGG_V2_VERSION);
    assert_eq!(r_v2.read_granule(0, 0)?.slice(), cells.as_slice());

    // 2. Legacy RC8 (152 B CubeDesc + 144 B GroupHdr + cell-index gran_dir)
    let sec_rc8 = assemble_section_legacy(
        WireLayout::LegacyRc8,
        &[cd],
        &[Vec::new()],
        &[vec![cells.clone()]],
        flags & !SIFT_PAG_HAS_PACKED_DIST,
        &dist,
    )?;
    assert_eq!(detect_wire_layout(&sec_rc8)?, WireLayout::LegacyRc8);
    let mut r_rc8 = PreaggPartReader::open_bytes(sec_rc8, 8, 0)?;
    assert_eq!(r_rc8.read_granule(0, 0)?.slice(), cells.as_slice());

    // 3. Compact v5/v7 (byte-offset gran_dir)
    let sec_v5 = assemble_section(
        &[cd],
        &[Vec::new()],
        &[vec![cells.clone()]],
        flags & !SIFT_PAG_HAS_PACKED_DIST,
        &dist,
        SoaPackOptions::compact_only(),
    )?;
    assert_eq!(detect_wire_layout(&sec_v5)?, WireLayout::Compact);
    let mut r_v5 = PreaggPartReader::open_bytes(sec_v5, 8, 0)?;
    assert_eq!(r_v5.hdr().version, SIFT_PREAGG_VERSION);
    assert_eq!(r_v5.read_granule(0, 0)?.slice(), cells.as_slice());

    // 4. SoA v8 (512..2048 cell blocks, no v9 seek)
    let sec_v8 = assemble_section(
        &[cd],
        &[Vec::new()],
        &[vec![cells.clone()]],
        flags,
        &dist,
        SoaPackOptions::v8_only(),
    )?;
    assert_eq!(detect_wire_layout(&sec_v8)?, WireLayout::Soa);
    let mut r_v8 = PreaggPartReader::open_bytes(sec_v8, 8, 0)?;
    assert_eq!(r_v8.hdr().version, SIFT_PREAGG_SOA_VERSION);
    assert_eq!(r_v8.read_granule(0, 0)?.slice(), cells.as_slice());

    // 5. SoA v9 (Format 2.5 SIFT_F25_PAG2_SEEK: 64-cell micro-blocks + Bloom + seek table)
    let sec_v9 = assemble_section(
        &[cd],
        &[Vec::new()],
        &[vec![cells.clone()]],
        flags,
        &dist,
        SoaPackOptions::default(),
    )?;
    assert_eq!(detect_wire_layout(&sec_v9)?, WireLayout::Soa);
    let mut r_v9 = PreaggPartReader::open_bytes(sec_v9.clone(), 8, 0)?;
    assert_eq!(r_v9.hdr().version, SIFT_PREAGG_SEEK_VERSION);
    assert_eq!(r_v9.read_granule(0, 0)?.slice(), cells.as_slice());

    // Verify PACC (SEC_PREAGG_CELL_COUNTS) & PAFM (SEC_PREAGG_FAMILY_META) round-trip
    let pacc = serialize_cell_counts(&sec_v9)?;
    pacc.validate_against_pag(&sec_v9)?;
    let pacc_rt = PreaggCellCounts::decode(&pacc.encode())?;
    assert_eq!(pacc_rt, pacc);
    let gc = pacc_rt.get(0, 0).ok_or("missing gran count")?;
    assert_eq!(gc.ncells, cells.len() as u32);
    assert!(gc.min_block_cells <= 96);
    assert_ne!(gc.prunable_dim_mask & 1, 0);

    let pafm = serialize_family_meta(&sec_v9, 1, 0, 0x1234, 0, Some(&[5000]), 1000)?;
    let pafm_rt = PreaggFamilyMeta::decode(&pafm.encode())?;
    assert_eq!(pafm_rt, pafm);
    assert_eq!(pafm_rt.cubes[0].cell_count, cells.len() as u64);
    assert!((pafm_rt.cubes[0].row_elems() - 5.0).abs() < 1e-9);
    let chosen = pafm_rt.match_best_cube(
        r_v9.cubes(),
        &[(0, DimKind::Int64)],
        SIFT_CFAM_CAP_ROW_COUNT | SIFT_CFAM_CAP_MEASURES,
        &PreaggRouteInput {
            selectivity: 0.1,
            groups: 10.0,
            ..PreaggRouteInput::default()
        },
    );
    assert_eq!(chosen, Some(0));

    Ok(())
}

#[test]
fn pag2_v9_sparse_10_entity_seek_pruning_and_wide_scan() -> Result<(), Box<dyn std::error::Error>> {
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

    // 256 entities * 8 cells/entity = 2,048 cells (32 micro-blocks of 64 cells in v9)
    let mut cells = Vec::with_capacity(2048);
    for e in 0..256i64 {
        // Sparse entity IDs spaced by 100 so in-between misses exercise Bloom + exact seek!
        let eid = e * 100 + 10;
        for sub in 0..8i64 {
            let mut c = PreaggCell::empty_for_cube(&cd);
            c.hdr.row_count = (sub as u64) + 1;
            c.hdr.keys[0] = eid;
            c.hdr.keys[1] = sub;
            c.measures[0].add_i64(eid + sub);
            c.measures[1].add_f8((eid as f64) * 0.25, true);
            cells.push(c);
        }
    }

    let mut wire_v8 = Vec::new();
    soa_gran_pack(&cd, &cells, false, &mut wire_v8);
    assert_eq!(wire_v8[0], SIFT_SOA_SLICE_BLOCKS);

    let mut wire_v9 = Vec::new();
    soa_gran_pack(&cd, &cells, true, &mut wire_v9);
    assert_eq!(wire_v9[0], SIFT_SOA_SLICE_SEEK_BLOCKS);

    let (nblocks_v9, lead_keys_v9) = soa_gran_lead_keys(&cd, &wire_v9)?;
    assert_eq!(nblocks_v9, 32);
    assert_eq!(lead_keys_v9, 256);

    // Query 10 scattered entities across the 256-entity range
    let scattered_10: Vec<i64> = [3, 29, 55, 81, 107, 133, 159, 185, 211, 249]
        .iter()
        .map(|&e| e * 100 + 10)
        .collect();
    let spec_10 = PreaggReadSpec::default().with_dim_bound(0, DimBound::in_keys(&scattered_10));

    let res_v8 = soa_gran_unpack_projected(&cd, &wire_v8, Some(&spec_10))?;
    let res_v9 = soa_gran_unpack_projected(&cd, &wire_v9, Some(&spec_10))?;

    // v9 decodes at most 10 micro-blocks (out of 32) vs v8 decoding all 4 large blocks (2048 cells)!
    assert_eq!(res_v9.stats.blocks_total, 32);
    assert!(res_v9.stats.blocks_decoded <= 10);
    assert!(res_v9.stats.blocks_pruned >= 22);
    assert!(res_v9.ncells < res_v8.ncells);

    // Every requested entity's 8 cells are present and exact!
    let mut matched_v9: Vec<&PreaggCell> = res_v9
        .cells
        .iter()
        .filter(|c| scattered_10.contains(&c.hdr.keys[0]))
        .collect();
    let mut matched_ref: Vec<&PreaggCell> = cells
        .iter()
        .filter(|c| scattered_10.contains(&c.hdr.keys[0]))
        .collect();
    matched_v9.sort_by_key(|c| (c.hdr.keys[0], c.hdr.keys[1]));
    matched_ref.sort_by_key(|c| (c.hdr.keys[0], c.hdr.keys[1]));
    assert_eq!(matched_v9.len(), 80);
    assert_eq!(matched_v9, matched_ref);

    // Missing entity strictly between valid min/max of a block (e.g. 1055 between 1010 and 1110):
    // O(1) Bloom + exact delta-varint seek table prunes ALL 32 blocks with ZERO streams decoded!
    let sec_v9 = assemble_section(
        &[cd],
        &[Vec::new()],
        &[vec![cells.clone()]],
        SIFT_PAG_HAS_FLOAT,
        &[],
        SoaPackOptions::default(),
    )?;
    let mut reader = PreaggPartReader::open_bytes(sec_v9, 4, 0)?;
    let miss_spec = PreaggReadSpec::default().with_dim_bound(0, DimBound::eq_key(1055));
    let miss_gran = reader.read_granule_projected(0, 0, &miss_spec, true)?;
    assert!(miss_gran.pruned_all);
    assert_eq!(miss_gran.ncells(), 0);
    assert_eq!(miss_gran.stats.blocks_decoded, 0);
    assert_eq!(miss_gran.stats.blocks_pruned, 32);
    assert_eq!(miss_gran.stats.stream_bytes_decoded, 0);

    // Wide multi-entity scan (150 entities) using columnar SoA-only projection
    let wide_150: Vec<i64> = (20..170i64).map(|e| e * 100 + 10).collect();
    let wide_spec = PreaggReadSpec {
        dim_mask: 0b11,
        meas_mask: 0b11,
        soa_only: true,
        ..PreaggReadSpec::default()
    }
    .with_dim_bound(0, DimBound::in_keys(&wide_150));
    let wide_res = soa_gran_unpack_projected(&cd, &wire_v9, Some(&wide_spec))?;
    let soa = wide_res.soa.ok_or("expected SoA projection")?;
    let mut count_matching = 0usize;
    let mut sum_m0 = 0i128;
    for i in 0..soa.ncells {
        if wide_150.contains(&soa.dim_i64[0][i]) {
            count_matching += 1;
            sum_m0 += soa.meas[0][i].sum_i128();
        }
    }
    let expected_sum: i128 = cells
        .iter()
        .filter(|c| wide_150.contains(&c.hdr.keys[0]))
        .map(|c| c.measures[0].sum_i128())
        .sum();
    assert_eq!(count_matching, 150 * 8);
    assert_eq!(sum_m0, expected_sum);

    // Tiny granule (< 32 cells) stays SIFT_SOA_SLICE_ROW
    let mut tiny_wire = Vec::new();
    soa_gran_pack(&cd, &cells[..10], true, &mut tiny_wire);
    assert_eq!(tiny_wire[0], SIFT_SOA_SLICE_ROW);
    let tiny_unpacked = soa_gran_unpack_projected(&cd, &tiny_wire, None)?;
    assert_eq!(tiny_unpacked.cells, cells[..10]);
    assert_ne!(lead_bloom_bits(1010), 0);

    Ok(())
}

#[test]
fn vector_codecs_bitmaps_and_cond_stream_batch_eval() -> Result<(), Box<dyn std::error::Error>> {
    // Exercise OMIT, CONST, RLE, FOR_BP, DELTA_FOR, WIDTH_EXC
    let cases: Vec<(bool, bool, Vec<u64>)> = vec![
        (false, false, vec![0; 128]),
        (false, false, vec![42; 128]),
        (
            false,
            false,
            (0..128).map(|i| (i / 16) as u64 + 7).collect(),
        ),
        (
            true,
            false,
            (0..256).map(|i| ((i as i64) * 5 - 500) as u64).collect(),
        ),
        (
            false,
            false,
            (0..128).map(|i| 1000 + ((i * 7) % 19) as u64).collect(),
        ),
        (
            false,
            true,
            (0..128)
                .map(|i| {
                    if i == 10 || i == 99 {
                        1u64 << 45
                    } else {
                        10 + (i % 8) as u64
                    }
                })
                .collect(),
        ),
    ];
    for (is_signed, allow_exc, vals) in cases {
        let mut buf = Vec::new();
        let codec = encode_u64(&vals, is_signed, allow_exc, &mut buf);
        let mut decoded = vec![0u64; vals.len()];
        assert!(decode_u64(codec, &buf, vals.len(), is_signed, &mut decoded));
        assert_eq!(decoded, vals);
    }

    // Bitmap round-trip across SIMD & tail boundaries
    let flags: Vec<u8> = (0..197).map(|i| u8::from((i * 13 + 3) % 5 == 0)).collect();
    let mut bbuf = Vec::new();
    put_bitmap(&flags, &mut bbuf);
    let mut sp = Span::new(&bbuf);
    let mut flags_out = vec![0u8; flags.len()];
    assert!(get_bitmap(&mut sp, flags.len(), &mut flags_out));
    assert!(sp.is_empty());
    assert_eq!(flags_out, flags);

    // Conditional stream canonicalization + SIMD granule-batch evaluation
    let mut p1 = CondPred {
        pred_hash: 0,
        terms: vec![
            CondTerm {
                leaf: 2,
                op: CondOp::Eq,
                val_kind: CondValKind::Str,
                val_i64: 0,
                str_val: b"active".to_vec(),
            },
            CondTerm {
                leaf: 0,
                op: CondOp::Ge,
                val_kind: CondValKind::I64,
                val_i64: 10,
                str_val: Vec::new(),
            },
        ],
    };
    let mut p2 = CondPred {
        pred_hash: 0,
        terms: vec![p1.terms[1].clone(), p1.terms[0].clone()],
    };
    p1.canonicalize();
    p2.canonicalize();
    assert_eq!(p1, p2);
    assert_ne!(p1.pred_hash, 0);

    let nrows = 130;
    let c0: Vec<i64> = (0..nrows as i64).collect();
    let c1: Vec<f64> = (0..nrows).map(|i| i as f64 * 0.5).collect();
    let dict_entries: [&[u8]; 3] = [b"active", b"paused", b"closed"];
    let c2_codes: Vec<u32> = (0..nrows).map(|i| (i % 3) as u32).collect();
    let cols = [
        CondColData::Int64 {
            vals: &c0,
            isnull: None,
        },
        CondColData::Float64 {
            vals: &c1,
            isnull: None,
        },
        CondColData::DictStr {
            codes: &c2_codes,
            dict: &dict_entries,
            isnull: None,
        },
    ];
    let bits = eval_cond_batch(&p1, &cols, nrows, None)?;
    for r in 0..nrows {
        let got = ((bits[r >> 6] >> (r & 63)) & 1) != 0;
        let expect = c0[r] >= 10 && c2_codes[r] == 0;
        assert_eq!(got, expect, "row {r} mismatch");
    }

    Ok(())
}
