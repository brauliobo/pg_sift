#![forbid(unsafe_code)]

use std::collections::HashMap;

use sift_f2_preagg::assemble::assemble_section;
use sift_f2_preagg::delta::{DeletedRow, apply_row_deletes, subtract_sections};
use sift_f2_preagg::delta_exec::{DeltaRowVals, SubtractReads, subtract_granule_cells};
use sift_f2_preagg::distinct::{DistinctSet, decode_distinct_values, decode_int_distinct};
use sift_f2_preagg::merge::{
    DictRemap, MergePartInput, PreaggGranularity, coalesce_fragmented_slices, merge_dictionaries,
    merge_sections,
};
use sift_f2_preagg::path::{
    ColDef, ColSchema, ColStore, ColType, MeasureFn, PreaggPathMeasure, PreaggPathSpec,
    validate_paths,
};
use sift_f2_preagg::reader::{PartDict, PreaggPartReader};
use sift_f2_preagg::soa_pack::SoaPackOptions;
use sift_f2_preagg::spec::{
    SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH, SIFT_DATEBIN_QUARTER, SIFT_DATEBIN_YEAR,
    build_plan_from_spec, date_month, month_first_day, trunc_aligned, trunc_refines, trunc_value,
};
use sift_f2_preagg::stream::{ColInput, PreaggStream};
use sift_f2_preagg::wire::{
    DimKind, MeasKind, PreaggCell, PreaggCubeDesc, PreaggSketchSpec, SIFT_PAG_HAS_DISTINCT,
    SIFT_PAG_HAS_PACKED_DIST, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_LIST, SIFT_PCUBE_PER_FACT,
    SketchKind,
};
use sift_sketches::{Hll, Kll};

#[test]
fn multi_way_merge_dicts_distinct_hll_kll_and_coalesce() -> Result<(), Box<dyn std::error::Error>> {
    let mut cd = PreaggCubeDesc {
        ndims: 1,
        nmeasures: 2,
        ndistinct: 1,
        nsketches: 2,
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 0;
    cd.dim_kind[0] = DimKind::Dict32 as u8;
    cd.meas_leaf[0] = 1;
    cd.meas_kind[0] = MeasKind::Int64 as u8;
    cd.meas_leaf[1] = 2;
    cd.meas_kind[1] = MeasKind::F8 as u8;
    cd.dist_leaf[0] = 3;

    let sk_specs = vec![
        PreaggSketchSpec {
            leaf: 3,
            kind: SketchKind::Hll64 as u16,
            k: 0,
            pad: 0,
        },
        PreaggSketchSpec {
            leaf: 2,
            kind: SketchKind::Kll as u16,
            k: 200,
            pad: 0,
        },
    ];

    let dict_a = PartDict::from_strings(["alpha", "gamma"]);
    let dict_b = PartDict::from_strings(["beta", "gamma"]);
    let (merged_dict, remaps) = merge_dictionaries(&[&dict_a, &dict_b]);
    assert_eq!(
        merged_dict,
        PartDict::from_strings(["alpha", "beta", "gamma"])
    );
    assert_eq!(remaps[0], vec![0, 2]);
    assert_eq!(remaps[1], vec![1, 2]);

    let mut plan = sift_f2_preagg::spec::PreaggPlan {
        ncols: 4,
        packed_distinct: true,
        extrema_counts: true,
        ..Default::default()
    };
    plan.add_cube(cd, sk_specs)?;

    let mut s_a = PreaggStream::begin(plan.clone(), 0, SoaPackOptions::default())?;
    let a_codes = [0u32, 0, 1, 1]; // alpha, alpha, gamma, gamma
    let a_m0 = [10i64, 20, 30, 40];
    let a_m1 = [1.0f64, 2.0, 3.0, 4.0];
    let a_dist = [100i64, 101, 200, 200];
    s_a.add_granule(
        &[
            ColInput::DictStr {
                codes: &a_codes,
                dict: &dict_a,
                isnull: None,
            },
            ColInput::Int64 {
                vals: &a_m0,
                isnull: None,
                scale: 0,
            },
            ColInput::Float64 {
                vals: &a_m1,
                isnull: None,
            },
            ColInput::Int64 {
                vals: &a_dist,
                isnull: None,
                scale: 0,
            },
        ],
        4,
        None,
    )?;
    let sec_a = s_a.finish()?;

    let mut s_b = PreaggStream::begin(plan, 0, SoaPackOptions::default())?;
    let b_codes = [0u32, 1, 1]; // beta, gamma, gamma
    let b_m0 = [5i64, 50, 60];
    let b_m1 = [0.5f64, 5.0, 6.0];
    let b_dist = [300i64, 200, 201];
    s_b.add_granule(
        &[
            ColInput::DictStr {
                codes: &b_codes,
                dict: &dict_b,
                isnull: None,
            },
            ColInput::Int64 {
                vals: &b_m0,
                isnull: None,
                scale: 0,
            },
            ColInput::Float64 {
                vals: &b_m1,
                isnull: None,
            },
            ColInput::Int64 {
                vals: &b_dist,
                isnull: None,
                scale: 0,
            },
        ],
        3,
        None,
    )?;
    let sec_b = s_b.finish()?;

    let mut ra = PreaggPartReader::open_bytes(sec_a, 4, 0)?;
    let mut rb = PreaggPartReader::open_bytes(sec_b, 4, 0)?;
    let remap_a = DictRemap {
        leaf_maps: HashMap::from([(0u16, remaps[0].clone())]),
    };
    let remap_b = DictRemap {
        leaf_maps: HashMap::from([(0u16, remaps[1].clone())]),
    };
    let dict_lens = [Some(merged_dict.len() as u32), None, None, None];
    let merged_sec = merge_sections(
        &mut [
            MergePartInput {
                reader: &mut ra,
                first_gran: 0,
                ngrans: 1,
                dict_remap: Some(&remap_a),
            },
            MergePartInput {
                reader: &mut rb,
                first_gran: 0,
                ngrans: 1,
                dict_remap: Some(&remap_b),
            },
        ],
        PreaggGranularity::Part,
        &dict_lens,
        SoaPackOptions::default(),
    )?;

    let mut rm = PreaggPartReader::open_bytes(merged_sec, 4, 0)?;
    let gran = rm.read_granule(0, 0)?;
    let cells = gran.slice();
    assert_eq!(cells.len(), 3);
    // alpha (0): 2 rows, sum=30
    assert_eq!(cells[0].hdr.keys[0], 0);
    assert_eq!(cells[0].hdr.row_count, 2);
    assert_eq!(cells[0].measures[0].sum_i128(), 30);
    // beta (1): 1 row, sum=5
    assert_eq!(cells[1].hdr.keys[0], 1);
    assert_eq!(cells[1].hdr.row_count, 1);
    assert_eq!(cells[1].measures[0].sum_i128(), 5);
    // gamma (2): 4 rows, sum=30+40+50+60=180, distinct={200, 201}
    assert_eq!(cells[2].hdr.keys[0], 2);
    assert_eq!(cells[2].hdr.row_count, 4);
    assert_eq!(cells[2].measures[0].sum_i128(), 180);
    let gamma_dist_bytes = rm.read_gran_dist(&gran, &cells[2].dists[0])?;
    assert_eq!(
        decode_distinct_values(&cells[2].dists[0], &gamma_dist_bytes)?,
        vec![200, 201]
    );
    // Verify merged HLL & KLL sketches on gamma
    let hll_bytes = rm.read_dist_span(
        u64::from(cells[2].sketches[0].off),
        u64::from(cells[2].sketches[0].len),
    )?;
    let hll = Hll::decode(&hll_bytes)?;
    assert!(hll.estimate() >= 1 && hll.estimate() <= 3);
    let kll_bytes = rm.read_dist_span(
        u64::from(cells[2].sketches[1].off),
        u64::from(cells[2].sketches[1].len),
    )?;
    let kll = Kll::decode(&kll_bytes)?;
    assert_eq!(kll.count(), 4);
    assert_eq!(kll.min(), Some(3.0));
    assert_eq!(kll.max(), Some(6.0));

    // Coalesce 10 fragmented single-cell compact slices into one packed SoA section
    let mut c_frag = PreaggCubeDesc {
        ndims: 1,
        nmeasures: 1,
        ..PreaggCubeDesc::default()
    };
    c_frag.dim_leaf[0] = 0;
    c_frag.dim_kind[0] = DimKind::Int64 as u8;
    c_frag.meas_leaf[0] = 1;
    c_frag.meas_kind[0] = MeasKind::Int64 as u8;

    let mut owned_slices = Vec::new();
    for s in 0..10i64 {
        let mut cells = Vec::new();
        for k in 0..5i64 {
            let mut c = PreaggCell::empty_for_cube(&c_frag);
            c.hdr.row_count = 1;
            c.hdr.keys[0] = s * 5 + k;
            c.measures[0].add_i64(s * 100 + k);
            cells.push(c);
        }
        owned_slices.push(assemble_section(
            &[c_frag],
            &[Vec::new()],
            &[vec![cells]],
            0,
            &[],
            SoaPackOptions::compact_only(),
        )?);
    }
    let slice_refs: Vec<&[u8]> = owned_slices.iter().map(Vec::as_slice).collect();
    let coalesced = coalesce_fragmented_slices(
        &slice_refs,
        2,
        PreaggGranularity::Global,
        &[None, None],
        SoaPackOptions::default(),
    )?;
    let mut rc = PreaggPartReader::open_bytes(coalesced, 2, 0)?;
    assert_eq!(rc.hdr().ngranules, 1);
    assert_eq!(rc.read_granule(0, 0)?.ncells(), 50);

    Ok(())
}

#[test]
fn merge_subtract_and_row_delete_retraction_exact_parity() -> Result<(), Box<dyn std::error::Error>>
{
    let mut cd = PreaggCubeDesc {
        ndims: 1,
        nmeasures: 1,
        ndistinct: 1,
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 0;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.meas_leaf[0] = 1;
    cd.meas_kind[0] = MeasKind::Int64 as u8;
    cd.dist_leaf[0] = 2;

    let build_sec = |rows: &[(i64, i64, i64)]| -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut by_key: HashMap<i64, (PreaggCell, DistinctSet)> = HashMap::new();
        for &(k, m, d) in rows {
            let entry = by_key.entry(k).or_insert_with(|| {
                let mut c = PreaggCell::empty_for_cube(&cd);
                c.hdr.keys[0] = k;
                (c, DistinctSet::new(true))
            });
            entry.0.hdr.row_count += 1;
            entry.0.measures[0].add_i64(m);
            entry.1.add_i64(d, 1);
        }
        let mut keys: Vec<i64> = by_key.keys().copied().collect();
        keys.sort_unstable();
        let mut cells = Vec::with_capacity(keys.len());
        let mut dist = Vec::new();
        for k in keys {
            if let Some((mut c, ds)) = by_key.remove(&k) {
                c.dists[0] = ds.write_to(&mut dist, None);
                cells.push(c);
            }
        }
        let sec = assemble_section(
            &[cd],
            &[Vec::new()],
            &[vec![cells]],
            SIFT_PAG_HAS_DISTINCT | SIFT_PAG_HAS_PACKED_DIST,
            &dist,
            SoaPackOptions::default(),
        )?;
        Ok(sec)
    };

    // Group 1 keeps duplicate min (5) and duplicate max (20) so exact retraction succeeds!
    // Group 2 is completely removed (row_count -> 0) and must vanish from subtracted output.
    let part_a = vec![(1, 5, 100), (1, 12, 101), (1, 20, 102)];
    let part_b = vec![(1, 5, 103), (1, 20, 101), (2, 99, 500)];
    let mut combined = part_a.clone();
    combined.extend_from_slice(&part_b);

    let sec_base = build_sec(&combined)?;
    let sec_delta = build_sec(&part_b)?;
    let sec_expected_a = build_sec(&part_a)?;

    let sec_sub = subtract_sections(&sec_base, &[&sec_delta], 3, SoaPackOptions::default())?;
    let mut r_sub = PreaggPartReader::open_bytes(sec_sub, 3, 0)?;
    let mut r_exp = PreaggPartReader::open_bytes(sec_expected_a, 3, 0)?;
    let g_sub = r_sub.read_granule(0, 0)?;
    let g_exp = r_exp.read_granule(0, 0)?;
    assert_eq!(g_sub.ncells(), 1);
    assert_eq!(g_sub.slice()[0].hdr.keys[0], 1);
    assert_eq!(
        g_sub.slice()[0].hdr.row_count,
        g_exp.slice()[0].hdr.row_count
    );
    assert_eq!(g_sub.slice()[0].measures[0], g_exp.slice()[0].measures[0]);
    let sub_dbytes = r_sub.read_gran_dist(&g_sub, &g_sub.slice()[0].dists[0])?;
    let exp_dbytes = r_exp.read_gran_dist(&g_exp, &g_exp.slice()[0].dists[0])?;
    assert_eq!(
        decode_int_distinct(&g_sub.slice()[0].dists[0], &sub_dbytes)?,
        decode_int_distinct(&g_exp.slice()[0].dists[0], &exp_dbytes)?
    );

    // Ambiguous extremum retraction (removing unique min 5 from part_a) MUST fail!
    let sec_bad_delta = build_sec(&[(1, 5, 100)])?;
    let sec_a_only = build_sec(&part_a)?;
    assert!(
        subtract_sections(&sec_a_only, &[&sec_bad_delta], 3, SoaPackOptions::default()).is_err()
    );

    // Granule-level row delete retraction (`apply_row_deletes`)
    let mut r_base = PreaggPartReader::open_bytes(sec_base, 3, 0)?;
    let mut gran = r_base.read_granule(0, 0)?;
    let ok = apply_row_deletes(
        &cd,
        &r_base,
        &mut gran,
        &[DeletedRow {
            dim_null_mask: 0,
            dim_keys: [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            meas_i64: vec![Some(5)],
            meas_f64: Vec::new(),
            dist_i64: vec![Some(103)],
        }],
    )?;
    assert!(ok);
    assert_eq!(gran.slice()[0].hdr.row_count, 4);
    assert_eq!(gran.slice()[0].measures[0].sum_i128(), 57);
    let patched_bytes = r_base.read_gran_dist(&gran, &gran.slice()[0].dists[0])?;
    assert_eq!(
        decode_distinct_values(&gran.slice()[0].dists[0], &patched_bytes)?,
        vec![100, 101, 102]
    );

    Ok(())
}

#[test]
fn fact_level_jsonb_dim_with_unnest_per_fact_rollups_and_calendar()
-> Result<(), Box<dyn std::error::Error>> {
    // Matches commit `6e3157b1fd`: fact-level shredded JSONB dim `doc2.k` alongside `unnest = items[]`
    let schema = ColSchema {
        cols: vec![
            ColDef::scalar("tenant_id", ColStore::Int, ColType::Int8), // 0
            ColDef::shredded("doc2.k", "doc2.k", None, ColStore::Str, ColType::Text), // 1 (fact JSONB!)
            ColDef::group("items", "items[]"), // 2 (unnest group)
            ColDef::shredded("tag", "items[].tag", Some(2), ColStore::Str, ColType::Text), // 3
            ColDef::shredded("cat", "items[].cat", Some(2), ColStore::Str, ColType::Text), // 4
            ColDef::shredded(
                "score",
                "items[].score",
                Some(2),
                ColStore::F8,
                ColType::Float8,
            ), // 5
        ],
    };

    // User lists element dim `tag`, then fact JSONB dim `doc2.k`, then element dim `cat`.
    let spec = PreaggPathSpec {
        unnest: Some("items".to_owned()),
        dims: vec!["tag".to_owned(), "doc2.k".to_owned(), "cat".to_owned()],
        measures: vec![PreaggPathMeasure {
            name: Some("score".to_owned()),
            func: MeasureFn::Avg,
            fact: false,
        }],
        per_fact: true,
        ..PreaggPathSpec::default()
    };

    let resolved = validate_paths(&schema, &spec)?;
    assert_eq!(resolved.group, Some(2));
    assert_eq!(resolved.dims, vec![3, 1, 4]);

    let plan = build_plan_from_spec(&schema, &[(0, DimKind::Int64)], &spec, false)?;
    // Cube 0: (tenant_id=0, doc2.k=1 [pass 0 fact dim!], tag=3, cat=4 [pass 1 elem dims!])
    // Cube 1 (per_fact rollup 1): drops `cat` -> (tenant_id=0, doc2.k=1, tag=3)
    // Cube 2 (per_fact rollup 2): drops `tag` -> (tenant_id=0, doc2.k=1) — preserves fact JSONB dim!
    assert_eq!(plan.cubes.len(), 3);
    let c0 = plan.cubes[0];
    assert_eq!(c0.ndims, 4);
    assert_eq!(&c0.dim_leaf[..4], &[0, 1, 3, 4]);
    assert_eq!(
        c0.flags & (SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT),
        SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT
    );
    assert_eq!(plan.cubes[1].ndims, 3);
    assert_eq!(&plan.cubes[1].dim_leaf[..3], &[0, 1, 3]);
    assert_eq!(plan.cubes[2].ndims, 2);
    assert_eq!(&plan.cubes[2].dim_leaf[..2], &[0, 1]);

    // Calendar truncation parity checks
    assert_eq!(date_month(0), 0); // 2000-01-01
    assert_eq!(month_first_day(0), 0);
    assert_eq!(date_month(31), 1); // 2000-02-01
    assert_eq!(month_first_day(1), 31);
    assert!(trunc_refines(SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH));
    assert!(trunc_refines(SIFT_DATEBIN_MONTH, SIFT_DATEBIN_QUARTER));
    assert!(trunc_refines(SIFT_DATEBIN_QUARTER, SIFT_DATEBIN_YEAR));
    assert!(!trunc_refines(SIFT_DATEBIN_YEAR, SIFT_DATEBIN_MONTH));
    let t_day = trunc_value(DimKind::TsDay, SIFT_DATEBIN_DAY * 10 + 12345).ok_or("trunc")?;
    assert_eq!(t_day, SIFT_DATEBIN_DAY * 10);
    assert!(trunc_aligned(DimKind::TsDay, t_day));
    assert!(!trunc_aligned(DimKind::TsDay, t_day + 1));

    Ok(())
}

#[test]
fn subtract_per_fact_overflowing_float_mean() {
    let mut cd = PreaggCubeDesc {
        ndims: 1,
        nmeasures: 1,
        flags: SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT,
        max_groups_per_gran: 64,
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 1;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.meas_leaf[0] = 2;
    cd.meas_kind[0] = MeasKind::F8 as u8;

    let mut cell = PreaggCell::empty_for_cube(&cd);
    cell.hdr.row_count = 3;
    cell.hdr.keys[0] = 7;
    cell.fact_count = 1;
    for _ in 0..3 {
        cell.measures[0].add_f8(1.5e308, false);
    }
    cell.fact_measures[0].add_f8(1.5e308, false);

    let mut cells = vec![cell];
    let dims = [7i64, 7, 7];
    let dnull = [false, false, false];
    let elems = [1.5e308f64, 1.5e308, 1.5e308];
    let mnull = [false, false, false];
    let mut rv = DeltaRowVals {
        dim_i64: [None; 16],
        dim_null: [None; 16],
        dim_str: [const { None }; 16],
        dict: [const { None }; 16],
        meas_i64: [None; 16],
        meas_f64: [None; 16],
        meas_null: [None; 16],
        dist_i64: [None; 8],
        dist_null: [None; 8],
        enum_str: None,
    };
    rv.dim_i64[0] = Some(&dims);
    rv.dim_null[0] = Some(&dnull);
    rv.meas_f64[0] = Some(&elems);
    rv.meas_null[0] = Some(&mnull);

    let mut edim = [false; 16];
    edim[0] = true;
    let mut emeas = [false; 16];
    emeas[0] = true;
    let reads = SubtractReads {
        meas: 1,
        per_fact: true,
        ..SubtractReads::default()
    };

    let res = subtract_granule_cells(
        &cd,
        &mut cells,
        &rv,
        &[0u16],
        Some(&[0u32, 3u32]),
        &edim,
        &emeas,
        [false; 8],
        false,
        &reads,
        0,
        |_| None,
    );
    assert!(res.is_some(), "subtracting [1.5e308 x3] must not overflow");
    assert_eq!(cells[0].fact_count, 0);
    assert_eq!(cells[0].hdr.row_count, 0);
}
