#![forbid(unsafe_code)]

use sift_f2_preagg::contrib_tree::{
    ContribChild, ContribKeyBound, ContribNodeStrategy, SIFT_PSTREAM_MERGE_ONLY,
    SerializeContribSecArgs, contrib_children_hash, contrib_node_within_budget,
    decode_contrib_children, plan_contrib_level_buckets, plan_contrib_node_diff,
    prev_node_matches_bucket, record_mergeable, serialize_contrib_sec,
};
use sift_f2_preagg::fold::{
    FoldCol, FoldCubeOpts, FoldDict, GranFoldAcc, SIFT_CELL_INT, SIFT_CELL_STR, fold_cube_granule,
};
use sift_f2_preagg::image::{PreaggImageSet, dict_find_sorted, strip_pg_varlena};
use sift_f2_preagg::wire::{
    DimKind, MeasKind, PreaggCell, PreaggCubeDesc, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS,
    WireLayout,
};
use sift_host::MemHost;
use std::time::Instant;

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
    let raw = serialize_contrib_sec(SerializeContribSecArgs {
        level: 1,
        logical_id: 999,
        derived_gen: 500,
        block_ref: u32::MAX,
        nbytes: 0,
        ncubes: 1,
        nmeasures: 1,
        cube_mask: 1,
        stream_caps: 1,
        meas_caps: &[0u32; SIFT_PREAGG_MAX_MEAS],
        key_lo: &ContribKeyBound::default(),
        key_hi: &ContribKeyBound::default(),
        children: &ch,
    });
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
fn fold_granule_200x4096x4_parity_and_bench() {
    const NGRANULES: usize = 200;
    const NROWS: usize = 4096;
    const DICT_LEN: usize = 8192;

    let dict_owned: Vec<String> = (0..DICT_LEN).map(|i| format!("k1_{i:05}")).collect();
    let dict_slices: Vec<&[u8]> = dict_owned.iter().map(String::as_bytes).collect();

    let mut dcode0 = vec![0u32; NROWS];
    let mut dcode1 = vec![0u32; NROWS];
    let mut dim_i = vec![0i64; NROWS];
    let mut val_i = vec![0i64; NROWS];
    for r in 0..NROWS {
        dcode0[r] = ((r * 37) % 64) as u32;
        dcode1[r] = ((r * 131 + 7) % 32) as u32;
        dim_i[r] = ((r * 17) % 16) as i64;
        val_i[r] = ((r % 100) + 1) as i64;
    }

    let cols = vec![
        FoldCol {
            kind: SIFT_CELL_STR,
            scale: 0,
            group1: 0,
            i: &[],
            f: &[],
            s: None,
            isnull: None,
            tag: None,
            eoff: None,
            dcode: Some(&dcode0),
        },
        FoldCol {
            kind: SIFT_CELL_STR,
            scale: 0,
            group1: 0,
            i: &[],
            f: &[],
            s: None,
            isnull: None,
            tag: None,
            eoff: None,
            dcode: Some(&dcode1),
        },
        FoldCol {
            kind: SIFT_CELL_INT,
            scale: 0,
            group1: 0,
            i: &dim_i,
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
            i: &val_i,
            f: &[],
            s: None,
            isnull: None,
            tag: None,
            eoff: None,
            dcode: None,
        },
    ];

    let make_cube = |dims: &[(u16, DimKind)]| -> PreaggCubeDesc {
        let mut cd = PreaggCubeDesc {
            ndims: dims.len() as u8,
            nmeasures: 1,
            max_groups_per_gran: 4096,
            ..PreaggCubeDesc::default()
        };
        for (idx, &(leaf, kind)) in dims.iter().enumerate().take(SIFT_PREAGG_MAX_DIMS) {
            cd.dim_leaf[idx] = leaf;
            cd.dim_kind[idx] = kind as u8;
        }
        cd.meas_leaf[0] = 3;
        cd.meas_kind[0] = MeasKind::Int64 as u8;
        cd
    };

    let cubes = [
        make_cube(&[(0, DimKind::Dict32), (1, DimKind::Dict32)]),
        make_cube(&[(0, DimKind::Dict32), (2, DimKind::Int64)]),
        make_cube(&[(1, DimKind::Dict32), (2, DimKind::Int64)]),
        make_cube(&[(0, DimKind::Dict32)]),
    ];

    let opts = FoldCubeOpts {
        packed_distinct: true,
        extrema_counts: false,
        fact_rollup: false,
        keep_rollup: false,
        nan_next: [0; 4],
    };

    let host = MemHost::default();
    let expected_row_sum: i128 = val_i.iter().map(|&v| i128::from(v)).sum();
    let dicts_full = [
        Some(FoldDict::from_entries(&dict_slices)),
        Some(FoldDict::from_entries(&dict_slices)),
        None,
        None,
    ];
    let dicts_len_only = [
        Some(FoldDict::len_only(DICT_LEN as u32)),
        Some(FoldDict::len_only(DICT_LEN as u32)),
        None,
        None,
    ];

    // Verify one-shot `fold_cube_granule` with full dicts produces exact reference output.
    let mut ref_cells: Vec<Vec<u8>> = Vec::with_capacity(cubes.len());
    for (k, cd) in cubes.iter().enumerate() {
        let mut unfolded = 0u64;
        let mut cells_out = Vec::new();
        let mut dist_out = Vec::new();
        let mut probes = 0u64;
        let (ncells, _cf) = fold_cube_granule(
            &host,
            cd,
            &[],
            &cols,
            NROWS,
            &dicts_full,
            None,
            opts,
            &mut unfolded,
            1 << 20,
            &mut cells_out,
            &mut dist_out,
            0,
            &mut probes,
        )
        .expect("fold_cube_granule");
        let csize = cd.cell_size();
        let mut rows_sum = 0u64;
        let mut val_sum = 0i128;
        for c in 0..(ncells as usize) {
            let cell = PreaggCell::decode_aos(
                cd,
                WireLayout::Compact,
                &cells_out[c * csize..(c + 1) * csize],
            )
            .expect("decode cell");
            rows_sum += cell.hdr.row_count;
            val_sum += i128::from(cell.measures[0].words[0] as i64);
        }
        assert_eq!(rows_sum, NROWS as u64, "cube {k} row_count mismatch");
        assert_eq!(val_sum, expected_row_sum, "cube {k} measure sum mismatch");
        ref_cells.push(cells_out);
    }

    // Benchmark 200 granules x 4,096 rows x 4 cubes with reusable GranFoldAcc + FxHasher + LenOnly dicts.
    let t0 = Instant::now();
    let mut acc = GranFoldAcc::new(cubes[0], Vec::new(), opts);
    let mut cells_out = Vec::new();
    let mut dist_out = Vec::new();
    let mut total_groups = 0u64;
    for g in 0..NGRANULES {
        for (k, cd) in cubes.iter().enumerate() {
            let mut unfolded = 0u64;
            let mut probes = 0u64;
            cells_out.clear();
            dist_out.clear();
            acc.reconfigure(*cd, &[], opts);
            let (ncells, _cf) = acc
                .fold_granule(
                    &host,
                    &cols,
                    NROWS,
                    &dicts_len_only,
                    None,
                    &mut unfolded,
                    1 << 20,
                    &mut cells_out,
                    &mut dist_out,
                    0,
                    &mut probes,
                )
                .expect("acc.fold_granule");
            total_groups += u64::from(ncells);
            assert_eq!(cells_out, ref_cells[k], "granule {g} cube {k} byte parity");
        }
    }
    let elapsed = t0.elapsed();
    assert!(total_groups > 0);
    eprintln!(
        "fold_granule_200x4096x4: elapsed={:?} total_groups={}",
        elapsed, total_groups
    );
}

#[test]
fn staging_threshold_and_lz4_policy() {
    use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_NONE, SIFT_CC_ALG_ZSTD};
    use sift_f2_preagg::merge_plan::{
        STAGE_HIGH_WATER_DEFAULT, STAGE_HIGH_WATER_MAX, STAGE_HIGH_WATER_MIN, choose_stage_alg,
        should_seal_unsealed, stage_high_water_bytes,
    };

    // LZ4 is preferred over Zstd for transient in-memory staging.
    assert_eq!(choose_stage_alg(true, true), SIFT_CC_ALG_LZ4);
    assert_eq!(choose_stage_alg(true, false), SIFT_CC_ALG_LZ4);
    assert_eq!(choose_stage_alg(false, true), SIFT_CC_ALG_ZSTD);
    assert_eq!(choose_stage_alg(false, false), SIFT_CC_ALG_NONE);

    // High-water mark bounds and default when cap == 0.
    assert_eq!(stage_high_water_bytes(0), STAGE_HIGH_WATER_DEFAULT);
    assert_eq!(stage_high_water_bytes(8 << 20), STAGE_HIGH_WATER_MIN);
    assert_eq!(stage_high_water_bytes(32 << 20), 4 << 20);
    assert_eq!(stage_high_water_bytes(128 << 20), STAGE_HIGH_WATER_MAX);

    // Below or at high-water mark -> 0 seals.
    let cap = 32 << 20;
    let hw = stage_high_water_bytes(cap);
    let mut seals = 0u32;
    let mut unsealed = 0u64;
    for g in 1..=64u32 {
        unsealed += 32 * 1024; // 64 * 32 KiB = 2 MiB <= 4 MiB
        if should_seal_unsealed(SIFT_CC_ALG_LZ4, g, 0, unsealed, cap) {
            seals += 1;
        }
    }
    assert_eq!(seals, 0, "must not seal while unsealed <= high-water");
    assert!(!should_seal_unsealed(SIFT_CC_ALG_LZ4, 10, 0, hw, cap));

    // Above high-water mark -> seals once ng > sealed and alg != NONE.
    assert!(should_seal_unsealed(SIFT_CC_ALG_LZ4, 10, 0, hw + 1, cap));
    assert!(!should_seal_unsealed(SIFT_CC_ALG_LZ4, 10, 10, hw + 1, cap));
    assert!(!should_seal_unsealed(SIFT_CC_ALG_NONE, 10, 0, hw + 1, cap));
}
