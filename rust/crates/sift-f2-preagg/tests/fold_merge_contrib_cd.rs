#![forbid(unsafe_code)]

use sift_f2_preagg::cd_stamp::{
    CdDigest, SIFT_GSTATE_EXACT_DIGEST, SIFT_GSTATE_HAS_DELTA, SIFT_GSTATE_HAS_DV,
    SIFT_PREAGG_CD_MAGIC, build_cd_state_entries, cd_folded_gran_matches, cd_folded_header_check,
    decode_legacy_cd_sec, dicts_bytes_equal, sorted_u16_subset,
};
use sift_f2_preagg::contrib_tree::{
    ContribChild, ContribKeyBound, ContribNodeStrategy, SIFT_PSTREAM_MERGE_ONLY,
    contrib_children_hash, contrib_node_within_budget, decode_contrib_children,
    plan_contrib_level_buckets, plan_contrib_node_diff, prev_node_matches_bucket, record_mergeable,
    serialize_contrib_sec,
};
use sift_f2_preagg::fold::{
    FoldCol, FoldCubeOpts, FoldDict, SIFT_CELL_F8, SIFT_CELL_INT, StreamFoldState, StreamFoldStep,
    fold_cube_granule,
};
use sift_f2_preagg::image::{PreaggImageSet, dict_find_sorted, strip_pg_varlena};
use sift_f2_preagg::merge_exec::{MergeGroupsState, pack_subtracted_cells};
use sift_f2_preagg::merge_runs_exec::{
    DerivedRecMeta, LineageGranMeta, LineageSrcMeta, MergeRunHost, MergeRunPlanOpts,
    SIFT_CLNG_GRAN_EXACT, SIFT_MLU_CLEAN, build_gran_runs,
};
use sift_f2_preagg::spec_parse::{
    build_concat_lineage_gmap, build_dict_remap, build_grouping_set_cubes, build_per_fact_rollups,
    compute_rem_want, find_missing_corr_dict_strings, parse_grouping_sets,
    synopsis_may_carry_forward,
};
use sift_f2_preagg::wire::{
    DimKind, MeasKind, PreaggCell, PreaggCubeDesc, PreaggDistRef, SIFT_PCUBE_PER_FACT,
    SIFT_PREAGG_MAX_MEAS, WireLayout,
};
use sift_host::{MemHost, SiftError};

fn simple_cube() -> PreaggCubeDesc {
    let mut cd = PreaggCubeDesc {
        ndims: 1,
        nmeasures: 2,
        ndistinct: 1,
        max_groups_per_gran: 1024,
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 0;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.meas_leaf[0] = 1;
    cd.meas_kind[0] = MeasKind::Int64 as u8;
    cd.meas_leaf[1] = 2;
    cd.meas_kind[1] = MeasKind::F8 as u8;
    cd.dist_leaf[0] = 3;
    cd
}

#[test]
fn fold_granule_and_stream_roundtrip() {
    let host = MemHost::new();
    let cd = simple_cube();
    let k = [10i64, 20, 10, 20];
    let m0 = [1i64, 2, 3, 4];
    let m1 = [1.5f64, 2.5, 3.5, 4.5];
    let d0 = [100i64, 200, 100, 300];
    let cols = vec![
        FoldCol {
            kind: SIFT_CELL_INT,
            scale: 0,
            group1: 0,
            i: &k,
            f: &[],
            s: None,
            isnull: None,
            tag: None,
            eoff: None,
            dcode: None,
        },
        FoldCol {
            kind: SIFT_CELL_INT,
            scale: 0,
            group1: 0,
            i: &m0,
            f: &[],
            s: None,
            isnull: None,
            tag: None,
            eoff: None,
            dcode: None,
        },
        FoldCol {
            kind: SIFT_CELL_F8,
            scale: 0,
            group1: 0,
            i: &[],
            f: &m1,
            s: None,
            isnull: None,
            tag: None,
            eoff: None,
            dcode: None,
        },
        FoldCol {
            kind: SIFT_CELL_INT,
            scale: 0,
            group1: 0,
            i: &d0,
            f: &[],
            s: None,
            isnull: None,
            tag: None,
            eoff: None,
            dcode: None,
        },
    ];
    let dicts: Vec<Option<FoldDict<'_>>> = vec![None; 4];
    let opts = FoldCubeOpts {
        packed_distinct: true,
        extrema_counts: true,
        fact_rollup: false,
        keep_rollup: false,
        nan_next: [0; 4],
    };
    let mut unfolded = 0u64;
    let mut cells = Vec::new();
    let mut dist = Vec::new();
    let mut probes = 0u64;
    let (ncells, cflags) = fold_cube_granule(
        &host,
        &cd,
        &[],
        &cols,
        4,
        &dicts,
        None,
        opts,
        &mut unfolded,
        65536,
        &mut cells,
        &mut dist,
        0,
        &mut probes,
    )
    .expect("fold must succeed");
    assert_eq!(ncells, 2);
    assert!(probes > 0);
    assert_eq!(cflags, 0);
    let csize = cd.cell_size();
    assert_eq!(cells.len(), 2 * csize);
    let c0 = PreaggCell::decode_aos(&cd, WireLayout::Compact, &cells[..csize]).expect("c0");
    assert_eq!(c0.hdr.keys[0], 10);
    assert_eq!(c0.hdr.row_count, 2);
    assert_eq!(c0.measures[0].sum_i128(), 4);

    // Verify StreamFoldState with spill check and emit_run.
    let mut st = StreamFoldState::new(&[cd], &[Vec::new()], 4, true, true, 0, [0; 4]);
    assert!(st.begin_granule(&cols, 4, &dicts, None));
    let step = st.fold_granule_rows(&host, &cols, &dicts, 0, 4, None, 0, false);
    assert_eq!(step, StreamFoldStep::Done);
    assert!(st.end_granule());
    assert_eq!(st.member_rows, 4);
    let mut scells = vec![Vec::new()];
    let mut sdist = Vec::new();
    let mut snc = [0u32; 1];
    let mut scf = [0u8; 1];
    st.emit_run(
        &mut unfolded,
        65536,
        &mut scells,
        &mut sdist,
        &mut snc,
        &mut scf,
    );
    assert_eq!(snc[0], 2);
    assert_eq!(st.cube_elems[0], 4);
    assert_eq!(scells[0], cells);

    // Merge the folded granule with itself via MergeGroupsState and repack via pack_subtracted_cells.
    let mut mg = MergeGroupsState::new(cd, Vec::new(), true);
    let mut read_sk = |_o: u32, _l: u32| -> Result<Vec<u8>, SiftError> { Ok(Vec::new()) };
    let mut read_dist = |r: PreaggDistRef| -> Result<Vec<u8>, SiftError> {
        let s = r.off as usize;
        Ok(dist[s..s + usize::from(r.len)].to_vec())
    };
    assert!(
        mg.merge_granule(
            &cells,
            2,
            &|_l, c| c,
            &|_l| None,
            &mut read_sk,
            &mut read_dist,
        )
        .expect("merge 1")
    );
    assert!(
        mg.merge_granule(
            &cells,
            2,
            &|_l, c| c,
            &|_l| None,
            &mut read_sk,
            &mut read_dist,
        )
        .expect("merge 2")
    );
    let mut mcells = Vec::new();
    let mut mdist = Vec::new();
    let ng = mg
        .emit_groups(&|_l| None, 0, 0, &mut mcells, &mut mdist)
        .expect("emit");
    assert_eq!(ng, 2);
    let mc0 = PreaggCell::decode_aos(&cd, WireLayout::Compact, &mcells[..csize]).expect("mc0");
    assert_eq!(mc0.hdr.row_count, 4);
    assert_eq!(mc0.measures[0].sum_i128(), 8);

    let mut pcells = Vec::new();
    let mut pdist = Vec::new();
    let mut read_mdist = |r: PreaggDistRef| -> Result<Vec<u8>, SiftError> {
        let s = r.off as usize;
        Ok(mdist[s..s + usize::from(r.len)].to_vec())
    };
    let (nlive, _) =
        pack_subtracted_cells(&cd, &mcells, 2, 0, &mut read_mdist, &mut pcells, &mut pdist)
            .expect("pack")
            .expect("some");
    assert_eq!(nlive, 2);
}

#[test]
fn image_dict_intern_sort_and_varlena() {
    let mut imgs = PreaggImageSet::new(2, &[1]);
    assert_eq!(imgs.intern(1, b"zebra"), Some(0));
    assert_eq!(imgs.intern(1, b"apple"), Some(1));
    assert_eq!(imgs.intern(1, b"zebra"), Some(0));
    let (bytes, offs, remap) = imgs.leaves[1].as_ref().expect("leaf 1").into_sorted();
    assert_eq!(&bytes[offs[0] as usize..offs[1] as usize], b"apple");
    assert_eq!(&bytes[offs[1] as usize..offs[2] as usize], b"zebra");
    assert_eq!(remap, vec![1, 0]);
    assert_eq!(dict_find_sorted(&[b"apple", b"zebra"], b"zebra"), Some(1));
    assert_eq!(strip_pg_varlena(&[0x05, b'a', b'b'], true), b"ab");
    assert_eq!(strip_pg_varlena(&[0x00, 0, 0, 0, b'x'], true), b"x");
}

#[test]
fn contrib_tree_codec_diff_and_buckets() {
    let ch = vec![
        ContribChild {
            logical_id: 10,
            derived_gen: 100,
            src_gen_lo: 10,
            src_gen_hi: 10,
            block_ref: 5,
            stream_caps: 1,
            key_lo: ContribKeyBound::default(),
            key_hi: ContribKeyBound::default(),
        },
        ContribChild {
            logical_id: 20,
            derived_gen: 200,
            src_gen_lo: 20,
            src_gen_hi: 20,
            block_ref: 6,
            stream_caps: 1,
            key_lo: ContribKeyBound::default(),
            key_hi: ContribKeyBound::default(),
        },
    ];
    let raw = serialize_contrib_sec(
        1,
        999,
        500,
        u32::MAX,
        0,
        1,
        1,
        1,
        1,
        &[0u32; SIFT_PREAGG_MAX_MEAS],
        &ContribKeyBound::default(),
        &ContribKeyBound::default(),
        &ch,
    );
    let dec = decode_contrib_children(&raw).expect("decode");
    assert_eq!(dec, ch);
    let h = contrib_children_hash(&[(10, 100), (20, 200)]);
    assert!(prev_node_matches_bucket(
        2,
        10,
        20,
        h,
        &[(10, 100), (20, 200)],
        10,
        20
    ));
    assert!(record_mergeable(100, 0));
    assert!(!record_mergeable(100, 1 << 12));
    assert!(contrib_node_within_budget(
        1 << 24,
        4,
        &[4096; 4],
        128,
        8192
    ));

    let prior = vec![(1, 10), (2, 20), (3, 30)];
    let cur_append = vec![(1, 10), (2, 20), (3, 30), (4, 40)];
    assert_eq!(
        plan_contrib_node_diff(&prior, &cur_append, 1),
        ContribNodeStrategy::AppendMerge {
            added_indices: vec![3]
        }
    );
    let cur_patch = vec![(1, 10), (2, 21), (3, 30)];
    assert_eq!(
        plan_contrib_node_diff(&prior, &cur_patch, 1),
        ContribNodeStrategy::RetractPatch {
            retired_prior_indices: vec![1],
            added_indices: vec![1],
        }
    );
    assert_eq!(
        plan_contrib_node_diff(&prior, &cur_patch, SIFT_PSTREAM_MERGE_ONLY),
        ContribNodeStrategy::FullRebuild
    );

    let bounds: Vec<(u64, u64)> = (1..=20).map(|i| (i * 10, i * 10)).collect();
    let buckets = plan_contrib_level_buckets(&bounds, &[100, 200], false);
    assert_eq!(buckets.len(), 2);
    assert_eq!(
        (buckets[0].start, buckets[0].len, buckets[0].prev_idx),
        (0, 10, 0)
    );
    assert_eq!(
        (buckets[1].start, buckets[1].len, buckets[1].prev_idx),
        (10, 10, 1)
    );
}

#[test]
fn cd_stamp_spec_parse_and_merge_runs() {
    let mut legacy = Vec::new();
    legacy.extend_from_slice(&SIFT_PREAGG_CD_MAGIC.to_le_bytes());
    legacy.extend_from_slice(&1u32.to_le_bytes());
    legacy.extend_from_slice(&3u32.to_le_bytes());
    legacy.extend_from_slice(&0u32.to_le_bytes());
    legacy.extend_from_slice(&0x1111u64.to_le_bytes());
    legacy.extend_from_slice(&0x2222u64.to_le_bytes());
    let ents = decode_legacy_cd_sec(&legacy).expect("legacy");
    assert_eq!(ents.len(), 1);
    assert_eq!((ents[0].slot, ents[0].h0, ents[0].h1), (3, 0x1111, 0x2222));

    let (gs, has_delta) = build_cd_state_entries(
        Some(&[
            CdDigest::default(),
            CdDigest {
                delta_cut: 5,
                h0: 9,
                h1: 8,
            },
        ]),
        Some(&[2, 0]),
        77,
        true,
        2,
    );
    assert!(has_delta);
    assert_eq!(gs.len(), 2);
    assert_ne!(gs[0].flags & SIFT_GSTATE_HAS_DV, 0);
    assert_ne!(
        gs[1].flags & (SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_EXACT_DIGEST),
        0
    );
    assert_eq!(
        cd_folded_header_check(10, 0, false, 0, 2, 0, 2, 0, 0, 0, 0, false, false, false),
        Some(true)
    );
    assert!(cd_folded_gran_matches(
        true,
        SIFT_GSTATE_EXACT_DIGEST,
        10,
        1,
        2,
        true,
        SIFT_GSTATE_EXACT_DIGEST,
        9,
        1,
        2
    ));
    assert!(dicts_bytes_equal(&[b"a", b"b"], &[b"a", b"b"]));
    assert!(sorted_u16_subset(&[1, 5], &[0, 1, 3, 5, 9]));
    assert!(!sorted_u16_subset(&[1, 4], &[0, 1, 3, 5]));

    let sets = parse_grouping_sets("(a, \"B\"\"c\"), (a), ()").expect("parse");
    assert_eq!(sets, vec![vec!["a", "B\"c"], vec!["a"], vec![]]);
    assert!(parse_grouping_sets("(a,)").is_err());

    let mut tmpl = simple_cube();
    tmpl.ndims = 2;
    tmpl.dim_leaf[0] = 0;
    tmpl.dim_kind[0] = DimKind::Int64 as u8;
    tmpl.dim_leaf[1] = 1;
    tmpl.dim_kind[1] = DimKind::Int64 as u8;
    tmpl.flags = SIFT_PCUBE_PER_FACT;
    let rollups = build_per_fact_rollups(&tmpl, &[1], 1);
    assert_eq!(rollups.len(), 1);
    assert_eq!(rollups[0].ndims, 1);

    let gsc = build_grouping_set_cubes(&tmpl, 2, &[vec![0, 1], vec![0], vec![]], &[]).expect("gsc");
    assert_eq!(gsc.len(), 3);
    assert!(synopsis_may_carry_forward(
        100, true, 1, 1, 2, 2, 1000, 1050
    ));
    assert_eq!(
        build_concat_lineage_gmap(&[2, 1], 3).expect("gmap").len(),
        3
    );
    let (rem, any) = compute_rem_want(&[true, true], &[true, false], None, Some(&[-1, 0]));
    assert!(any);
    assert_eq!(rem, vec![true, true]);

    let mut payload = Vec::new();
    payload.extend_from_slice(&1u32.to_le_bytes()); // nvals
    payload.extend_from_slice(&3u32.to_le_bytes()); // str_bytes
    payload.extend_from_slice(&0u16.to_le_bytes()); // leaf
    payload.extend_from_slice(&[0u8, 0]);
    payload.extend_from_slice(&3u32.to_le_bytes()); // str_len
    payload.extend_from_slice(&0i64.to_le_bytes()); // val off
    payload.extend_from_slice(b"new");
    let miss = find_missing_corr_dict_strings(
        &[(0, payload.len() as u32)],
        &payload,
        &[Some(&[b"old".as_slice()])],
    );
    assert_eq!(miss, vec![(0, b"new".as_slice())]);
    assert_eq!(
        build_dict_remap(&[b"b", b"a"], &[b"a", b"b", b"c"]),
        Some(vec![1, 0])
    );

    struct DummyHost;
    impl MergeRunHost for DummyHost {
        fn find_record(
            &mut self,
            _sg: u64,
            _g: u32,
        ) -> Result<Option<(usize, DerivedRecMeta)>, SiftError> {
            Ok(Some((
                0,
                DerivedRecMeta {
                    flags: 0,
                    src_dv_gen: 0,
                    src_ndead: 0,
                    part_ngranules: 2,
                    is_slice: false,
                    payload_id: 77,
                    logical_start: 0,
                    physical_start: 0,
                    range_len: 2,
                },
            )))
        }
        fn check_dv_aligned(&mut self, _si: u32) -> Result<bool, SiftError> {
            Ok(true)
        }
        fn check_lookup_slot(&mut self, _slot: usize, _p: u32) -> Result<i32, SiftError> {
            Ok(SIFT_MLU_CLEAN)
        }
        fn check_cd_folded(
            &mut self,
            _slot: usize,
            _si: u32,
            _sb: u32,
            _sg: u32,
            _sp: u32,
            _dv: bool,
        ) -> Result<bool, SiftError> {
            Ok(true)
        }
        fn check_dict_remap(&mut self, _si: u32) -> Result<Option<bool>, SiftError> {
            Ok(Some(false))
        }
    }
    let mut dh = DummyHost;
    let (runs, any_rw) = build_gran_runs(
        &mut dh,
        &[LineageSrcMeta {
            src_gen: 10,
            dv_gen: 0,
            ndead: 0,
            ngranules: 2,
        }],
        &[
            LineageGranMeta {
                src_idx: 0,
                src_granule: 0,
                flags: SIFT_CLNG_GRAN_EXACT,
            },
            LineageGranMeta {
                src_idx: 0,
                src_granule: 1,
                flags: SIFT_CLNG_GRAN_EXACT,
            },
        ],
        None,
        None,
        MergeRunPlanOpts {
            has_lookup: false,
            has_corrs_complete: false,
            relevant_fold: false,
            spec_att_bloom: 0,
            write_ceiling: 5,
        },
    )
    .expect("build")
    .expect("some");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].span, 2);
    assert!(!any_rw);
}
