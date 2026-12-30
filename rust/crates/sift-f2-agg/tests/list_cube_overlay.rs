use std::collections::{HashMap, HashSet};

use sift_abi::agg::{SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MIN, SAGG_SUM};
use sift_f2_agg::scope::exec::{
    GRAIN_MONTH, LC_ATT_ELEM_VAL_NN_BASE, LC_ATT_PF_BIN_BASE, LC_ATT_PF_DISTINCT_MEMBER,
    LC_ATT_PF_FACT_COUNT, LC_ATT_PF_VAL_BASE, LcAggDescC, LcFilterDescC, SLC_FLT_EQ,
    SLC_FLT_IS_NULL,
};
use sift_f2_agg::scope::list_cube_overlay::{
    OverlayFoldParams, OverlayLcTable, OverlayMemberMask, extend_dict,
};
use sift_f2_cube::list_cube::SiftScopeListCubeCell;
use sift_f2_cube::list_cube_pf::SiftScopeListCubePfCell;

fn empty_mask() -> (
    HashMap<i64, Vec<i64>>,
    HashSet<(i64, i64, i32)>,
    HashSet<(i64, i64, i32)>,
) {
    (HashMap::new(), HashSet::new(), HashSet::new())
}

#[test]
fn extend_dict_reuses_existing_and_appends_new() {
    let mut unified: Vec<&[u8]> = vec![b"alpha", b"beta"];
    let extra: Vec<&[u8]> = vec![b"beta", b"gamma", b"alpha", b"delta"];
    let remap = extend_dict(&mut unified, &extra);
    assert_eq!(remap, vec![1, 2, 0, 3]);
    assert_eq!(
        unified,
        vec![
            b"alpha".as_slice(),
            b"beta".as_slice(),
            b"gamma".as_slice(),
            b"delta".as_slice()
        ]
    );
}

#[test]
fn elem_overlay_add_sub_remap_and_filter() {
    let aggs = [
        LcAggDescC {
            kind: SAGG_COUNT_STAR,
            attno: -1,
            fclause: 0,
        },
        LcAggDescC {
            kind: SAGG_SUM,
            attno: 0,
            fclause: 0,
        },
        LcAggDescC {
            kind: SAGG_COUNT,
            attno: LC_ATT_ELEM_VAL_NN_BASE,
            fclause: 0,
        },
    ];
    let filters = [LcFilterDescC {
        str_idx: 0,
        op: SLC_FLT_EQ,
        is_where: true,
        target_id: 1,
    }];
    let params = OverlayFoldParams {
        lc_group_idx: 0,
        need_elem: true,
        need_pf: false,
        pf_str_mask: 0,
        ranged: true,
        t_lo: 10,
        t_hi: 12,
        by_key: true,
        by_month: true,
        grain: GRAIN_MONTH,
        is_day: false,
        group_strs: &[0],
        filters: &filters,
        aggs: &aggs,
    };

    let base_cells = [
        // Matches WHERE (str_id[0] == 1) and range [10..=12].
        SiftScopeListCubeCell {
            group_idx: 0,
            month: 10,
            str_id: [1, -1, -1],
            elem_count: 5,
            val_count: [4, 0],
            val_sum: [40.0, 0.0],
            val_min: [5.0, 0.0],
            val_max: [15.0, 0.0],
        },
        // Filtered out by WHERE (str_id[0] == 0 != 1).
        SiftScopeListCubeCell {
            group_idx: 0,
            month: 10,
            str_id: [0, -1, -1],
            elem_count: 99,
            val_count: [99, 0],
            val_sum: [999.0, 0.0],
            val_min: [1.0, 0.0],
            val_max: [99.0, 0.0],
        },
        // Filtered out by time range (month 15 > 12).
        SiftScopeListCubeCell {
            group_idx: 0,
            month: 15,
            str_id: [1, -1, -1],
            elem_count: 3,
            val_count: [3, 0],
            val_sum: [30.0, 0.0],
            val_min: [10.0, 0.0],
            val_max: [10.0, 0.0],
        },
    ];
    // Add overlay uses local dict where id 0 remaps to unified id 1.
    let add_cells = [SiftScopeListCubeCell {
        group_idx: 0,
        month: 10,
        str_id: [0, -1, -1],
        elem_count: 2,
        val_count: [2, 0],
        val_sum: [12.5, 0.0],
        val_min: [6.0, 0.0],
        val_max: [6.5, 0.0],
    }];
    // Sub overlay removes 3 elements (val_count 2, sum 20.0).
    let sub_cells = [SiftScopeListCubeCell {
        group_idx: 0,
        month: 10,
        str_id: [0, -1, -1],
        elem_count: 3,
        val_count: [2, 0],
        val_sum: [20.0, 0.0],
        val_min: [10.0, 0.0],
        val_max: [10.0, 0.0],
    }];

    let mut tab = OverlayLcTable::new(aggs.len());
    assert!(tab.fold_elem_cells(42, &base_cells, 0, &params, None, false, false, true));
    assert!(tab.fold_elem_cells(42, &add_cells, 0, &params, Some(&[1]), false, false, true));
    assert!(tab.fold_elem_cells(42, &sub_cells, 0, &params, Some(&[1]), true, false, true));

    let res = tab.finish(false).expect("exact overlay result");
    assert_eq!(res.keys.len(), 1);
    assert_eq!(res.keys[0].scope_key, 42);
    assert_eq!(res.keys[0].bucket, 10);
    assert_eq!(res.keys[0].str_id, [1, -1, -1]);
    assert_eq!(res.live_rows, vec![4]);
    assert_eq!(res.aggs[0].cnt, 4); // 5 + 2 - 3
    assert_eq!(res.aggs[1].cnt, 4); // 4 + 2 - 2
    assert!(((res.aggs[1].sum + res.aggs[1].comp) - 32.5).abs() < 1e-9);
    assert_eq!(res.aggs[2].cnt, 4);
}

#[test]
fn elem_overlay_rejects_subtract_with_minmax_or_underflow() {
    let min_aggs = [LcAggDescC {
        kind: SAGG_MIN,
        attno: 0,
        fclause: 0,
    }];
    let params = OverlayFoldParams {
        lc_group_idx: 0,
        need_elem: true,
        need_pf: false,
        pf_str_mask: 0,
        ranged: false,
        t_lo: i32::MIN,
        t_hi: i32::MAX,
        by_key: false,
        by_month: false,
        grain: GRAIN_MONTH,
        is_day: false,
        group_strs: &[],
        filters: &[],
        aggs: &min_aggs,
    };
    let cell = [SiftScopeListCubeCell {
        group_idx: 0,
        month: 1,
        str_id: [-1; 3],
        elem_count: 1,
        val_count: [1, 0],
        val_sum: [5.0, 0.0],
        val_min: [5.0, 0.0],
        val_max: [5.0, 0.0],
    }];

    // Subtracting when need_minmax is true must fail (exact min/max unknown).
    let mut tab = OverlayLcTable::new(1);
    assert!(tab.fold_elem_cells(1, &cell, 0, &params, None, false, true, true));
    assert!(!tab.fold_elem_cells(1, &cell, 0, &params, None, true, true, true));

    // Subtracting more than present must fail (underflow).
    let mut tab2 = OverlayLcTable::new(1);
    assert!(!tab2.fold_elem_cells(1, &cell, 0, &params, None, true, false, true));
}

#[test]
fn pf_overlay_tracks_bins_and_distinct_members() {
    let aggs = [
        LcAggDescC {
            kind: SAGG_COUNT_STAR,
            attno: LC_ATT_PF_FACT_COUNT,
            fclause: 0,
        },
        LcAggDescC {
            kind: SAGG_SUM,
            attno: LC_ATT_PF_VAL_BASE,
            fclause: 0,
        },
        LcAggDescC {
            kind: SAGG_COUNT,
            attno: LC_ATT_PF_BIN_BASE + 0b00101, // bins 0 and 2 for val 0
            fclause: 0,
        },
        LcAggDescC {
            kind: SAGG_COUNT,
            attno: LC_ATT_PF_DISTINCT_MEMBER,
            fclause: 0,
        },
    ];
    let filters = [LcFilterDescC {
        str_idx: 0,
        op: SLC_FLT_IS_NULL,
        is_where: true,
        target_id: -1,
    }];
    let params = OverlayFoldParams {
        lc_group_idx: 0,
        need_elem: false,
        need_pf: true,
        pf_str_mask: 0b001,
        ranged: false,
        t_lo: i32::MIN,
        t_hi: i32::MAX,
        by_key: true,
        by_month: false,
        grain: GRAIN_MONTH,
        is_day: true,
        group_strs: &[0],
        filters: &filters,
        aggs: &aggs,
    };

    let base_pf = [SiftScopeListCubePfCell {
        group_idx: 0,
        str_mask: 0b001,
        day: 100,
        str_id: [-1; 3],
        fact_count: 3,
        val_fact_count: [3, 0],
        val_fact_sum: [30.0, 0.0],
        val_fact_min: [10.0, 0.0],
        val_fact_max: [10.0, 0.0],
        val_fact_bins: [[1, 1, 1, 0, 0], [0; 5]],
        member_ords: vec![0, 1, 2],
    }];
    let add_pf = [SiftScopeListCubePfCell {
        group_idx: 0,
        str_mask: 0b001,
        day: 100,
        str_id: [-1; 3],
        fact_count: 1,
        val_fact_count: [1, 0],
        val_fact_sum: [5.0, 0.0],
        val_fact_min: [5.0, 0.0],
        val_fact_max: [5.0, 0.0],
        val_fact_bins: [[1, 0, 0, 0, 0], [0; 5]],
        member_ords: vec![0], // confirms dirty member 200
    }];

    let (mut removed, dead, mut dirty) = empty_mask();
    removed.insert(7, vec![100]); // member 100 removed from scope key 7
    dirty.insert((7, 200, 100)); // member 200 dirty on day 100, re-confirmed by add_pf
    let mask = OverlayMemberMask {
        removed_members: &removed,
        dead_member_days: &dead,
        dirty_member_days: &dirty,
    };

    let mut tab = OverlayLcTable::new(aggs.len());
    assert!(tab.fold_pf_cells(
        7,
        &[100, 200, 300],
        &base_pf,
        0,
        &params,
        None,
        false,
        true,
        false,
        &mask,
    ));
    assert!(tab.fold_pf_cells(
        7,
        &[200],
        &add_pf,
        0,
        &params,
        None,
        false,
        false,
        false,
        &mask,
    ));
    let res = tab.finish(true).expect("dirty member was re-confirmed");
    assert_eq!(res.aggs[0].cnt, 4); // 3 + 1
    assert!(((res.aggs[1].sum + res.aggs[1].comp) - 35.0).abs() < 1e-9);
    assert_eq!(res.aggs[2].cnt, 3); // (1 + 1) + 1
    assert_eq!(res.distinct_members, vec![2]); // {200, 300}

    // If a dirty member is NOT re-confirmed, finish(true) returns None (inexact).
    let mut tab_unc = OverlayLcTable::new(aggs.len());
    assert!(tab_unc.fold_pf_cells(
        7,
        &[100, 200, 300],
        &base_pf,
        0,
        &params,
        None,
        false,
        true,
        false,
        &mask,
    ));
    assert!(tab_unc.finish(true).is_none());
}

#[test]
fn fold_pf_cells_val_nn_vidx_exact_and_fallback() {
    use sift_f2_agg::scope::exec::{FoldPfCellsArgs, ListCubeExecTable};

    let cell_exact = SiftScopeListCubePfCell {
        group_idx: 0,
        str_mask: 0,
        day: 100,
        str_id: [-1; 3],
        fact_count: 4,
        val_fact_count: [4, 0],
        val_fact_sum: [32.0, 0.0],
        val_fact_min: [6.0, 0.0],
        val_fact_max: [9.0, 0.0],
        val_fact_bins: [[0, 1, 1, 1, 1], [0; 5]],
        member_ords: vec![0, 1],
    };
    let cell_partial = SiftScopeListCubePfCell {
        fact_count: 4,
        val_fact_count: [3, 0],
        ..cell_exact.clone()
    };
    let aggs_with_dm = [
        LcAggDescC {
            kind: SAGG_COUNT_STAR,
            attno: LC_ATT_PF_FACT_COUNT,
            fclause: 0,
        },
        LcAggDescC {
            kind: SAGG_COUNT,
            attno: LC_ATT_PF_DISTINCT_MEMBER,
            fclause: 0,
        },
    ];
    let aggs_no_dm = [aggs_with_dm[0]];

    let mut t1 = ListCubeExecTable::new(aggs_with_dm.len());
    assert!(t1.fold_pf_cells(FoldPfCellsArgs {
        scope_key: 10,
        members: &[101, 102],
        cells: &[cell_exact],
        lc_group_idx: 0,
        str_mask: 0,
        ranged: false,
        lo_day: 0,
        hi_day: 0,
        by_key: false,
        by_month: false,
        grain: GRAIN_MONTH,
        group_strs: &[],
        filters: &[],
        agg_descs: &aggs_with_dm,
        val_nn_vidx: Some(0),
    }));
    assert_eq!(t1.aggs[0].cnt, 4);
    assert_eq!(t1.distinct_members[0].len(), 2);

    // Partial cell (val_fact_count[0] < fact_count): exact for fact_count alone,
    // returns false when distinct_member is requested.
    let mut t2 = ListCubeExecTable::new(aggs_no_dm.len());
    assert!(t2.fold_pf_cells(FoldPfCellsArgs {
        scope_key: 20,
        members: &[101, 102],
        cells: &[cell_partial.clone()],
        lc_group_idx: 0,
        str_mask: 0,
        ranged: false,
        lo_day: 0,
        hi_day: 0,
        by_key: false,
        by_month: false,
        grain: GRAIN_MONTH,
        group_strs: &[],
        filters: &[],
        agg_descs: &aggs_no_dm,
        val_nn_vidx: Some(0),
    }));
    assert_eq!(t2.aggs[0].cnt, 3);

    let mut t3 = ListCubeExecTable::new(aggs_with_dm.len());
    assert!(!t3.fold_pf_cells(FoldPfCellsArgs {
        scope_key: 20,
        members: &[101, 102],
        cells: &[cell_partial],
        lc_group_idx: 0,
        str_mask: 0,
        ranged: false,
        lo_day: 0,
        hi_day: 0,
        by_key: false,
        by_month: false,
        grain: GRAIN_MONTH,
        group_strs: &[],
        filters: &[],
        agg_descs: &aggs_with_dm,
        val_nn_vidx: Some(0),
    }));
}
