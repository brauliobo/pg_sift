//! Unit tests for `sift-f2-preagg::{merge_plan, decl}`:
//! - Relink run rewrite/slice eligibility & contiguous-run guard (Round-4 bug #1)
//! - NULL-safe dictionary lookup (Round-4 bug #2)
//! - Dictionary sort & k-way heap merge
//! - Cube & range write plans, carried-slice flags, selected-row filtering
//! - Safe `preagg` / `buckets` / cuts declaration parser & bucket validation.

use sift_f2_preagg::decl::{
    DeclLimits, decl_disabled, is_cube_declared, parse_buckets, parse_cuts, parse_decl,
};
use sift_f2_preagg::merge_plan::{
    RangeMeta, SEC_DERIVED_LIST, SEC_PREAGG, SEC_PREAGG_ROLLUP, SIFT_CLNG_GRAN_COL_LINEAGE,
    SIFT_CLNG_GRAN_DV_EXCISED, SIFT_CLNG_GRAN_EXACT, SIFT_DERIVED_BASE_DICT_REF,
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_PART_PARTIALS,
    SIFT_DERIVED_UNSETTLED_DV, SIFT_F2_FMT_2_4, SIFT_GSTATE_HAS_DV, SIFT_PREAGG_GRANULE,
    SIFT_PREAGG_PART, compose_dict_remap, compute_carried_slice_flags, compute_write_cube_plan,
    dict_bsearch_bytes, eval_merge_run_rewrite, filter_selected_rows, is_gran_dv_clean,
    kway_merge_dict_order, lookup_dict_code_safe, plan_write_ranges, range_clean_in_plan,
    sort_dict_order, validate_col_lineage_granules, validate_relink_runs_contiguous,
};
use sift_f2_preagg::path::{ColDef, ColSchema, ColStore, ColType, bucket_check};
use sift_f2_preagg::wire::SIFT_PCUBE_ELEMENTS;

#[test]
fn relink_run_rewrite_slice_and_contiguous_guard() {
    assert!(is_gran_dv_clean(0, 0, SIFT_CLNG_GRAN_EXACT, Some(0)));
    assert!(!is_gran_dv_clean(1, 0, SIFT_CLNG_GRAN_EXACT, Some(0)));
    assert!(!is_gran_dv_clean(0, 0, SIFT_CLNG_GRAN_DV_EXCISED, None));
    assert!(!is_gran_dv_clean(
        0,
        0,
        SIFT_CLNG_GRAN_EXACT,
        Some(SIFT_GSTATE_HAS_DV)
    ));

    // Clean subrange on Format 2.4+ can be carried as a slice without rewrite.
    let p = eval_merge_run_rewrite(
        0,
        0,
        0,
        8,
        false,
        100,
        2,
        2,
        4,
        8,
        2,
        10,
        i32::from(SIFT_F2_FMT_2_4),
        false,
        false,
        false,
    )
    .unwrap();
    assert!(p.is_subrange && p.can_slice && !p.needs_rewrite);

    // Subrange on Format 2.3 ceiling requires rewrite.
    let p23 = eval_merge_run_rewrite(
        0, 0, 0, 8, false, 100, 2, 2, 4, 8, 2, 10, 3, false, false, false,
    )
    .unwrap();
    assert!(!p23.can_slice && p23.needs_rewrite);

    // Unrewritable legacy GRANULE_PAYLOAD needing rewrite returns None.
    assert!(
        eval_merge_run_rewrite(
            SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BATCH_CD,
            0,
            0,
            1,
            false,
            100,
            0,
            0,
            1,
            1,
            0,
            4,
            i32::from(SIFT_F2_FMT_2_4),
            false,
            false,
            false,
        )
        .is_none()
    );

    // Contiguous run guard catches mid-run yield gaps and overlaps (Round-4 bug #1 class).
    assert!(validate_relink_runs_contiguous(
        &[(0, 3), (3, 2), (5, 5)],
        10
    ));
    assert!(!validate_relink_runs_contiguous(&[(0, 3), (4, 6)], 10)); // gap at granule 3
    assert!(!validate_relink_runs_contiguous(&[(0, 3), (2, 8)], 10)); // overlap
    assert!(!validate_relink_runs_contiguous(&[(0, 3)], 10)); // truncated
}

#[test]
fn col_lineage_validation_and_null_safe_dict_lookup() {
    let si = validate_col_lineage_granules(
        &[1, 1, 1],
        &[0, 1, 2],
        &[
            SIFT_CLNG_GRAN_EXACT | SIFT_CLNG_GRAN_COL_LINEAGE,
            SIFT_CLNG_GRAN_EXACT,
            SIFT_CLNG_GRAN_EXACT,
        ],
        &[0b100, 0, 0b100],
        3,
        0b011,
    );
    assert_eq!(si, Some(1));
    // Overlapping bloom rejects carry.
    assert!(
        validate_col_lineage_granules(
            &[1, 1],
            &[0, 1],
            &[
                SIFT_CLNG_GRAN_EXACT | SIFT_CLNG_GRAN_COL_LINEAGE,
                SIFT_CLNG_GRAN_EXACT,
            ],
            &[0b010, 0],
            3,
            0b011,
        )
        .is_none()
    );

    // Safe remap composition rejects OOB inner code.
    assert_eq!(
        compose_dict_remap(&[1, 0, 2], &[10, 20, 30]),
        Some(vec![20, 10, 30])
    );
    assert_eq!(compose_dict_remap(&[1, 5], &[10, 20, 30]), None);

    // NULL-safe dictionary lookup (Round-4 bug #2 class): None dicts or None slot never panics.
    assert_eq!(lookup_dict_code_safe(None, 0, b"alpha"), None);
    let d0: [&[u8]; 3] = [b"alpha", b"beta", b"gamma"];
    let dicts: [Option<&[&[u8]]>; 2] = [None, Some(&d0)];
    assert_eq!(lookup_dict_code_safe(Some(&dicts), 0, b"alpha"), None);
    assert_eq!(lookup_dict_code_safe(Some(&dicts), 1, b"beta"), Some(1));
    assert_eq!(lookup_dict_code_safe(Some(&dicts), 1, b"delta"), None);
    assert_eq!(lookup_dict_code_safe(Some(&dicts), 99, b"alpha"), None);
}

#[test]
fn dict_sort_kway_merge_and_bsearch() {
    let entries: [&[u8]; 5] = [b"c", b"a", b"b", b"a", b"bb"];
    let (uniq, remap) = sort_dict_order(&entries, 100).unwrap();
    let sorted: Vec<&[u8]> = uniq.iter().map(|&i| entries[i]).collect();
    assert_eq!(sorted, vec![b"a".as_slice(), b"b", b"bb", b"c"]);
    assert_eq!(remap, vec![3, 0, 1, 0, 2]);
    assert!(sort_dict_order(&entries, 3).is_none());

    let s0 = vec![b"a".as_slice(), b"c", b"e"];
    let s1 = vec![b"b".as_slice(), b"c", b"d"];
    let (m_uniq, m_remap) = kway_merge_dict_order(&[s0.clone(), s1.clone()], 100).unwrap();
    let merged: Vec<&[u8]> = m_uniq
        .iter()
        .map(|&(p, c)| if p == 0 { s0[c] } else { s1[c] })
        .collect();
    assert_eq!(merged, vec![b"a".as_slice(), b"b", b"c", b"d", b"e"]);
    assert_eq!(m_remap, vec![0, 2, 4, 1, 2, 3]);
    assert_eq!(dict_bsearch_bytes(&merged, b"d"), Some(3));
    assert_eq!(dict_bsearch_bytes(&merged, b"z"), None);

    // Unsorted source is rejected.
    let bad = vec![b"z".as_slice(), b"a"];
    assert!(kway_merge_dict_order(&[bad], 100).is_none());
}

#[test]
fn build_cube_write_ranges_and_selected_rows() {
    let bits = [0b0100u64]; // granule 2 dirty
    assert!(range_clean_in_plan(Some(&bits), 0, 2));
    assert!(!range_clean_in_plan(Some(&bits), 0, 3));
    assert!(!range_clean_in_plan(None, 0, 2));

    let flags = compute_carried_slice_flags(SIFT_DERIVED_UNSETTLED_DV, 0, 0);
    assert_eq!(flags, SIFT_DERIVED_UNSETTLED_DV | SIFT_DERIVED_BATCH_DV);
    let flags_settled = compute_carried_slice_flags(SIFT_DERIVED_UNSETTLED_DV, 0, 5);
    assert_eq!(flags_settled, SIFT_DERIVED_BATCH_DV);

    let cp = compute_write_cube_plan(
        SIFT_PREAGG_GRANULE,
        SIFT_DERIVED_GRANULE_LINKS,
        SEC_PREAGG,
        true,
        0,
        false,
        true,
        false,
        false,
        true,
        false,
        0,
        0,
        4,
        8,
    );
    assert!(cp.batch_dv && cp.base_dict_ref && !cp.need_dict_sec && cp.need_dv_sec);
    assert_eq!(cp.out_ngranules, 4);
    assert_eq!(
        cp.extra_flags,
        SIFT_DERIVED_BATCH_DV | SIFT_DERIVED_BASE_DICT_REF
    );

    let cp_list = compute_write_cube_plan(
        SIFT_PREAGG_PART,
        SIFT_DERIVED_GRANULE_LINKS,
        SEC_DERIVED_LIST,
        true,
        SEC_PREAGG_ROLLUP,
        true,
        true,
        true,
        false,
        true,
        true,
        0,
        0,
        8,
        8,
    );
    assert!(
        cp_list.batch_dv && !cp_list.base_dict_ref && cp_list.need_dict_sec && cp_list.need_dv_sec
    );
    assert_ne!(cp_list.extra_flags & SIFT_DERIVED_PART_PARTIALS, 0);

    let wr = plan_write_ranges(
        SIFT_PREAGG_PART,
        SIFT_DERIVED_GRANULE_LINKS,
        12,
        &[
            RangeMeta {
                flags: SIFT_DERIVED_PART_PARTIALS,
                len: 100,
            },
            RangeMeta { flags: 0, len: 200 },
        ],
    );
    assert!(wr.complete && wr.part_partials && wr.should_merge);
    assert_eq!(wr.whole_ngranules, 12);

    let wr_exc = plan_write_ranges(
        SIFT_PREAGG_PART,
        1,
        12,
        &[RangeMeta {
            flags: SIFT_DERIVED_HAS_WHERE_EXC,
            len: 50,
        }],
    );
    assert!(!wr_exc.should_merge);

    let kept = filter_selected_rows(Some(&[true, false, true, true]), &[0, 1, 3, 9]);
    assert_eq!(kept, vec![0, 3]);
    assert_eq!(filter_selected_rows(None, &[2, 5]), vec![2, 5]);
}

#[test]
fn decl_and_bucket_parsing() {
    let schema = ColSchema {
        cols: vec![
            ColDef::scalar("tenant", ColStore::Int, ColType::Int8),
            ColDef::scalar("amount", ColStore::F8, ColType::Float8),
            ColDef::group("items", "items[]"),
            ColDef::shredded(
                "score",
                "items[].score",
                Some(2),
                ColStore::Int,
                ColType::Int4,
            ),
        ],
    };
    assert!(decl_disabled(b"  off  "));
    assert!(!decl_disabled(b"offset"));

    let (decl, is_off) = parse_decl(
        b"cube(tenant: amount; distinct(tenant)), rollup(items[].score)",
        Some(&schema),
        true,
        DeclLimits::default(),
    )
    .unwrap();
    assert!(!is_off);
    assert_eq!(decl.dims, vec![0]);
    assert_eq!(decl.meas, vec![1]);
    assert_eq!(decl.dist, vec![0]);
    assert_eq!(decl.rdims, vec![3]);
    assert!(is_cube_declared(1, 1, &decl.rdims, 0, 0, 0, &[0]));
    assert!(!is_cube_declared(
        1,
        1,
        &decl.rdims,
        0,
        SIFT_PCUBE_ELEMENTS,
        0,
        &[3]
    ));

    let mut pos = 0usize;
    assert_eq!(
        parse_cuts(b" [ 1.5 , 9.25 ] ", &mut pos).unwrap(),
        [1.5, 9.25]
    );
    assert!(parse_cuts(b"[10, 5]", &mut 0usize).is_err());

    let (bleaf, bcut) = parse_buckets(
        b"items[].score: [0, 10]; amount: [-1.5, 2.5]",
        Some(&schema),
        true,
        16,
    )
    .unwrap();
    assert_eq!(bleaf, vec![3, 1]);
    assert_eq!(bcut, vec![[0.0, 10.0], [-1.5, 2.5]]);

    // Non-integral cut on integer leaf rejected with exact PG message.
    let err = bucket_check(&schema.cols[3], "score", [0.5, 10.0])
        .unwrap_err()
        .to_string();
    assert!(err.contains("must be integers"), "unexpected err: {err}");
}

#[test]
fn distinct_set_flat_hash_and_soa_gran_reuse() {
    use sift_f2_preagg::distinct::DistinctSet;
    use sift_f2_preagg::soa_pack::soa_gran_pack;
    use sift_f2_preagg::soa_prune::PreaggReadSpec;
    use sift_f2_preagg::soa_read::{PreaggSoaGran, soa_gran_unpack_projected_into_soa};
    use sift_f2_preagg::wire::{DimKind, MeasKind, PreaggCell, PreaggCubeDesc, PreaggMeasure};

    // Exercise both small linear-scan mode (<16) and open-addressed hash table growth (>=16).
    let mut a = DistinctSet::new(true);
    let mut b = DistinctSet::new(true);
    for i in 0..200i64 {
        a.add_i64(i * 7 - 500, 1);
        a.add_i64(i * 7 - 500, 2);
    }
    for i in (0..200i64).rev() {
        b.add_i64(i * 7 - 500, 3);
    }
    assert_eq!(a.len_i64(), 200);
    assert_eq!(a, b);
    let mut dist_a = Vec::new();
    let mut dist_b = Vec::new();
    let ra = a.write_to(&mut dist_a, None);
    let rb = b.write_to(&mut dist_b, None);
    assert_eq!(ra, rb);
    assert_eq!(dist_a, dist_b);

    // Exercise reusable PreaggSoaGran across multiple granules with varying cell counts.
    let mut cd = PreaggCubeDesc {
        ndims: 1,
        nmeasures: 1,
        ..PreaggCubeDesc::default()
    };
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.meas_kind[0] = MeasKind::Int64 as u8;
    let make_cells = |n: usize| -> Vec<PreaggCell> {
        (0..n)
            .map(|i| {
                let mut c = PreaggCell::empty_for_cube(&cd);
                c.hdr.row_count = (i as u64) + 1;
                c.hdr.keys[0] = i as i64;
                c.measures[0] = PreaggMeasure::default_for_kind(MeasKind::Int64);
                c.measures[0].add_i64((i as i64) * 10);
                c
            })
            .collect()
    };
    let mut w1 = Vec::new();
    let mut w2 = Vec::new();
    soa_gran_pack(&cd, &make_cells(80), true, &mut w1);
    soa_gran_pack(&cd, &make_cells(40), true, &mut w2);

    let spec = PreaggReadSpec {
        dim_mask: 1,
        meas_mask: 1,
        soa_only: true,
        ..PreaggReadSpec::default()
    };
    let mut reusable = PreaggSoaGran::default();
    let r1 = soa_gran_unpack_projected_into_soa(&cd, &w1, Some(&spec), &mut reusable).unwrap();
    assert_eq!(r1.ncells, 80);
    assert_eq!(reusable.dim_i64[0].len(), 80);
    assert_eq!(reusable.dim_i64[0][79], 79);

    let r2 = soa_gran_unpack_projected_into_soa(&cd, &w2, Some(&spec), &mut reusable).unwrap();
    assert_eq!(r2.ncells, 40);
    assert_eq!(reusable.dim_i64[0].len(), 40);
    assert_eq!(reusable.dim_i64[0][39], 39);
}

#[test]
fn delta_exec_newly_dead_and_corr_apply_synopsis() {
    use sift_f2_preagg::corr_apply::synopsis_cube_wire_size;
    use sift_f2_preagg::delta_exec::{
        DeltaRowVals, SubtractReads, dv_granule_newly_dead, map_physical_columns,
        mark_subtract_cols, repatch_granule_cells,
    };
    use sift_f2_preagg::wire::{
        DimKind, MeasKind, PreaggCell, PreaggCubeDesc, PreaggMeasure, SIFT_PREAGG_MAX_DIMS,
        SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS,
    };

    assert_eq!(
        dv_granule_newly_dead(&[1, 5], &[1, 3, 5, 7], 100, 32, 15),
        Some(vec![3, 7])
    );
    assert_eq!(dv_granule_newly_dead(&[1, 5], &[1], 100, 32, 15), None);
    assert_eq!(
        map_physical_columns(&[true, false, true], Some(&[2, 1, 0]), 4),
        vec![true, false, true, false]
    );
    assert_eq!(
        synopsis_cube_wire_size(3, 2, 104 + 128, 104, 40, 48, 64),
        64
    );
    assert_eq!(synopsis_cube_wire_size(1, 2, 104 + 80, 104, 40, 48, 64), 40);
    assert_eq!(synopsis_cube_wire_size(3, 2, 104 + 10, 104, 40, 48, 64), 0);

    let mut cd = PreaggCubeDesc {
        ndims: 1,
        nmeasures: 1,
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 0;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.meas_leaf[0] = 1;
    cd.meas_kind[0] = MeasKind::Int64 as u8;

    let mut want = [false; 4];
    mark_subtract_cols(
        &cd,
        &SubtractReads {
            meas: 1,
            ..SubtractReads::default()
        },
        &mut want,
    );
    assert_eq!(want, [true, true, false, false]);

    let mut c = PreaggCell::empty_for_cube(&cd);
    c.hdr.row_count = 2;
    c.hdr.keys[0] = 42;
    c.measures[0] = PreaggMeasure::default_for_kind(MeasKind::Int64);
    c.measures[0].add_i64(10);
    c.measures[0].add_i64(20);
    let mut cells = vec![c];

    let dim_k = [42i64];
    let dim_n = [false];
    let old_m = [10i64];
    let old_mn = [false];
    let mut rv = DeltaRowVals {
        dim_i64: [None; SIFT_PREAGG_MAX_DIMS],
        dim_null: [None; SIFT_PREAGG_MAX_DIMS],
        dim_str: core::array::from_fn(|_| None),
        dict: core::array::from_fn(|_| None),
        meas_i64: [None; SIFT_PREAGG_MAX_MEAS],
        meas_f64: [None; SIFT_PREAGG_MAX_MEAS],
        meas_null: [None; SIFT_PREAGG_MAX_MEAS],
        dist_i64: [None; SIFT_PREAGG_MAX_DIST],
        dist_null: [None; SIFT_PREAGG_MAX_DIST],
        enum_str: None,
    };
    rv.dim_i64[0] = Some(&dim_k);
    rv.dim_null[0] = Some(&dim_n);
    rv.meas_i64[0] = Some(&old_m);
    rv.meas_null[0] = Some(&old_mn);
    assert!(repatch_granule_cells(
        &cd,
        &mut cells,
        &rv,
        0,
        &[35],
        &[false]
    ));
    assert_eq!(cells[0].measures[0].words[0], 55);
}
