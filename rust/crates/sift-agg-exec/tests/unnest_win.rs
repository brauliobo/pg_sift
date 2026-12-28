//! Unit tests for safe helpers in `sift-agg-exec`:
//! `par::exec_helpers`, `unnest_test`, `unnest_plan_exec`, `unnest_leaf`, `agg_tail`,
//! `win::plan_helpers`, and `topn_test_harness`.

use sift_abi::hash::splitmix64;
use sift_agg_exec::agg_tail::{
    CellsF2ClassifyKeyArgs, CellsKeyAction, IsPlainDateColArgs, RdimIvPayOkArgs,
    array_elem_type_ok, cells_f2_classify_key, exists_types_compatible, filter_dist_only_notnull,
    is_plain_date_col, par_groups_est_split, rdim_iv_pay_ok, recfn_col_vec_type,
    recfn_value_cast_fn, test_dim_rcol_attr_ok, topn_partition_payload, topn_tournament_rows,
    two_key_input_dim_ok,
};
use sift_agg_exec::par::exec::RadixOutRec;
use sift_agg_exec::par::exec::UnitZoneEntry;
use sift_agg_exec::par::exec::apply_int_qual_mask;
use sift_agg_exec::par::exec::cmp_i64;
use sift_agg_exec::par::exec::extract_active_u16;
use sift_agg_exec::par::exec::par_col_ns;
use sift_agg_exec::par::exec::par_qual_int_types_ok;
use sift_agg_exec::par::exec::par_text_key_ns;
use sift_agg_exec::par::exec::par_threads_take;
use sift_agg_exec::par::exec::radix_test_gen_row;
use sift_agg_exec::par::exec::radix_test_verify;
use sift_agg_exec::par::exec::radix_test_wide_key;
use sift_agg_exec::par::exec::reduce_unit_zones;
use sift_agg_exec::par::exec::sort_and_reindex_stream_units;
use sift_agg_exec::par::exec::split_batch_mask_half;
use sift_agg_exec::par::exec::{StreamUnitsArenaCapArgs, stream_units_arena_cap};
use sift_agg_exec::unnest::leaf::date_is_month_start;
use sift_agg_exec::unnest::leaf::elem_fn_oid;
use sift_agg_exec::unnest::leaf::extract_unit_month_inv;
use sift_agg_exec::unnest::leaf::image_arr_kind;
use sift_agg_exec::unnest::leaf::month_unit_by_name;
use sift_agg_exec::unnest::leaf::number_cast_read;
use sift_agg_exec::unnest::leaf::numeric_cmp_op;
use sift_agg_exec::unnest::leaf::path_has_hash_key;
use sift_agg_exec::unnest::leaf::path_is_present;
use sift_agg_exec::unnest::leaf::path_matches_map_group;
use sift_agg_exec::unnest::leaf::path_matches_member_leaf;
use sift_agg_exec::unnest::leaf::path_matches_unnest_group;
use sift_agg_exec::unnest::leaf::unnest_input_of_joins;
use sift_agg_exec::unnest::leaf::win_decode_frame_bits;
use sift_agg_exec::unnest::leaf::win_encode_frame_bits;
use sift_agg_exec::unnest::leaf::{WinFinishTotalCostArgs, win_finish_total_cost};
use sift_agg_exec::unnest::plan_exec::cells_vqual_array_oid_ok;
use sift_agg_exec::unnest::plan_exec::exec_has_count_rows;
use sift_agg_exec::unnest::plan_exec::exec_path_avg_bounds_ok;
use sift_agg_exec::unnest::plan_exec::exec_path_avg_needs_check;
use sift_agg_exec::unnest::plan_exec::exec_rewrite_count_rows;
use sift_agg_exec::unnest::test::RowTestsScratch;
use sift_agg_exec::unnest::test::bitset_and_range;
use sift_agg_exec::unnest::test::bitset_fill_range;
use sift_agg_exec::unnest::test::bitset_or_range;
use sift_agg_exec::unnest::test::find_first_pass_or_late_err;
use sift_agg_exec::unnest::test::init_chunk_mask;
use sift_agg_exec::unnest::test::rebase_offsets;
use sift_agg_exec::win::plan::WinZoneEntry;
use sift_agg_exec::win::plan::topn_index_key_type_ok;
use sift_agg_exec::win::plan::topn_int_order_type;
use sift_agg_exec::win::plan::topn_table_key_type_ok;
use sift_agg_exec::win::plan::win_func_arg_vec_ok;
use sift_agg_exec::win::plan::win_func_is_value_kind;
use sift_agg_exec::win::plan::win_prefix_func_ok;
use sift_agg_exec::win::plan::win_tail_tie_first;
use sift_agg_exec::win::plan::winx_arg_oid_ok;
use sift_agg_exec::win::plan::winx_kind_by_name;
use sift_agg_exec::win::plan::winx_order_free;
use sift_agg_exec::win::plan::winx_pow10;
use sift_agg_exec::win::plan::winx_result_oid;
use sift_agg_exec::win::plan::winx_value_oid_ok;

#[test]
fn par_exec_helpers_roundtrip() {
    assert_ne!(splitmix64(1), 1);
    let r = radix_test_gen_row(42, 8, 0, 0);
    let (wk, nulls) = radix_test_wide_key(r.id);
    assert_eq!(u64::from_ne_bytes(wk[0..8].try_into().unwrap()), r.id);
    assert_eq!(nulls, u64::from(r.id.is_multiple_of(5)));
    let mut recs = Vec::new();
    for g in 0..4u64 {
        let row = radix_test_gen_row(7, 4, 0, g);
        recs.push(RadixOutRec {
            id: row.id,
            cnt: 1,
            sum: row.v,
            mn: row.v,
            mx: row.v,
            s_n: 1,
            s_lo: (row.v as u64) << 40,
            s_hi: row.v >> 24,
            dist: 0,
            key_ok: true,
        });
    }
    let bad = radix_test_verify(7, 4, 0, 4, 4, 4, &mut recs);
    assert!(bad >= 0);

    let mut out = [0u16; 8];
    assert_eq!(extract_active_u16(5, &[0b10101], &mut out), 3);
    assert_eq!(&out[..3], &[0, 2, 4]);
    assert!(cmp_i64(0, 5, 5));
    assert!(cmp_i64(2, 4, 5));
    let mut mask = [0b1111u64];
    let nact = apply_int_qual_mask(
        4,
        &mut mask,
        &[false, false, false, false],
        None,
        &[10, 20, 30, 40],
        3,
        20,
    );
    assert_eq!(nact, Some(2));
    assert_eq!(mask[0], 0b0011);

    let z = [
        UnitZoneEntry {
            min: 10,
            max: 20,
            rows: 0,
            nnull: 0,
            loose: 0,
            lmin: 0,
            lmax: 0,
            exact: true,
            vals: true,
        },
        UnitZoneEntry {
            min: 5,
            max: 30,
            rows: 0,
            nnull: 0,
            loose: 0,
            lmin: 0,
            lmax: 0,
            exact: true,
            vals: true,
        },
    ];
    assert_eq!(reduce_unit_zones(&z, false, false), Some(5));
    assert_eq!(reduce_unit_zones(&z, true, false), Some(30));

    assert!(
        stream_units_arena_cap(StreamUnitsArenaCapArgs {
            zord: false,
            has_hdr: false,
            part_ref_bytes: 0,
            hov: 64,
            budget: 1 << 20,
            fixed_base: 0,
            plan_window: 0,
            blcksz: 8192,
            max_arena: 1 << 20
        }) >= 8192
    );
    let mut ha = [0u64; 32];
    let mut hb = [0u64; 32];
    let (na, nb) = split_batch_mask_half(4, 4, &[0b1111], &mut ha, &mut hb);
    assert_eq!((na, nb), (2, 2));
    assert_eq!(par_col_ns(false, false, 10.0, 2.0), 2.0);
    assert!(par_text_key_ns(100.0) > 0.0);
    assert!(par_threads_take(
        false, true, true, false, false, 10.0, 20.0
    ));
    assert!(!par_threads_take(
        true, true, true, false, false, 10.0, 20.0
    ));
    assert!(par_qual_int_types_ok(23, 23));

    // Verify unknown units (known == 0) sort before known units (known == 1).
    let mut src = [0u8; 64];
    // Unit 0: known = 1, best_val = 100, ngran = 3
    src[4..8].copy_from_slice(&1u32.to_ne_bytes());
    src[8..16].copy_from_slice(&100i64.to_ne_bytes());
    src[16..20].copy_from_slice(&3u32.to_ne_bytes());
    // Unit 1: known = 0, best_val = 0, ngran = 5
    src[36..40].copy_from_slice(&0u32.to_ne_bytes());
    src[48..52].copy_from_slice(&5u32.to_ne_bytes());
    let mut dst = [0u8; 64];
    sort_and_reindex_stream_units(&src, &mut dst, 32, 2, true);
    assert_eq!(u32::from_ne_bytes(dst[4..8].try_into().unwrap()), 0);
    assert_eq!(u32::from_ne_bytes(dst[0..4].try_into().unwrap()), 0);
    assert_eq!(u32::from_ne_bytes(dst[36..40].try_into().unwrap()), 1);
    assert_eq!(u32::from_ne_bytes(dst[32..36].try_into().unwrap()), 5);
}

#[test]
fn unnest_test_and_plan_exec_helpers() {
    let _sc = RowTestsScratch::new();
    let mut chunk = [0u64; 32];
    let (cnt, words) = init_chunk_mask(0, 64, 0, Some(&[0x00FF]), &mut chunk);
    assert_eq!((cnt, words), (64, 1));
    assert_eq!(chunk[0], 0x00FF);
    bitset_and_range(&mut chunk, &[0x000F], 0, 64);
    assert_eq!(chunk[0], 0x000F);
    bitset_or_range(&mut chunk, &[0x00F0], 0, 64);
    assert_eq!(chunk[0], 0x00FF);
    bitset_fill_range(&mut chunk, 0, 64, 0);
    assert_eq!(chunk[0], 0);

    let mut dst = [0u32; 4];
    assert_eq!(rebase_offsets(&[66, 70, 75, 80], &mut dst), (64, 2, 16));
    assert_eq!(dst, [2, 6, 11, 16]);
    assert_eq!(
        find_first_pass_or_late_err(&[0b100], 3, Some(&[false, true, false])),
        Err(1)
    );
    assert_eq!(
        find_first_pass_or_late_err(&[0b100], 3, Some(&[false, false, false])),
        Ok(true)
    );

    assert!(cells_vqual_array_oid_ok(23, 23, 1, 1));
    assert!(exec_has_count_rows(&[0, 20]));
    let mut kinds = [20u32, 2];
    exec_rewrite_count_rows(&mut kinds);
    assert_eq!(kinds, [6, 2]);
    assert!(exec_path_avg_needs_check(1, 701, 3));
    assert!(exec_path_avg_bounds_ok(
        &[false, true],
        &[1.0, f64::INFINITY]
    ));
    assert!(!exec_path_avg_bounds_ok(&[false], &[f64::NAN]));
}

#[test]
fn unnest_leaf_and_agg_tail_helpers() {
    assert_eq!(elem_fn_oid(7), 3208);
    assert_eq!(image_arr_kind(23), 2);
    assert_eq!(number_cast_read(3451), 7);
    assert_eq!(numeric_cmp_op(1722, true), Some(4));
    assert!(path_matches_unnest_group(
        Some(b"doc.items[]"),
        Some(b"items")
    ));
    assert!(path_matches_map_group(Some(b"doc.*"), None));
    assert!(path_matches_member_leaf(Some(b"doc.items.price"), b"price"));
    assert!(path_has_hash_key(Some(b"doc.#key")));
    assert!(path_is_present(Some(b"doc.#present")));
    assert_eq!(month_unit_by_name(b"Quarter"), Some(1));
    assert!(extract_unit_month_inv(b"YEAR"));
    assert!(date_is_month_start(0));
    assert!(!date_is_month_start(1));
    assert!(!date_is_month_start(i32::MIN));
    assert!(unnest_input_of_joins(&[6, 7]));
    assert!(!unnest_input_of_joins(&[6, 1]));

    let fb = win_encode_frame_bits(true, 1, 2, 3, 1);
    assert_eq!(win_decode_frame_bits(fb), (true, 1, 2, 3, 1));
    assert!(
        win_finish_total_cost(WinFinishTotalCostArgs {
            base_total: 10.0,
            out_rows: 5.0,
            rel_rows: 100.0,
            n_funcs: 2,
            n_quals: 1,
            part_mode: 2,
            n_ord: 1,
            whole_cost: 0.0,
            cpu_tuple_cost: 0.01,
            cpu_operator_cost: 0.0025
        }) > 10.0
    );

    assert!(is_plain_date_col(IsPlainDateColArgs {
        derive: 0,
        src: 0,
        attno: 1,
        scale: 0,
        jleaf: 0,
        jtype: false,
        jsonb_cast: false,
        jmember: 0,
        jint: false,
        typid: 1082
    }));
    assert!(rdim_iv_pay_ok(RdimIvPayOkArgs {
        derive: 0,
        src: 1,
        dim: 0,
        rdim: 0,
        slot: 0,
        typid: 1186,
        scale: 0,
        rdim_mode: 5,
        rdim_npay: 1,
        rdim_ptype: 1186
    }));
    assert!(two_key_input_dim_ok(0, 1, 2, 0b100, 0, 16));
    assert!(filter_dist_only_notnull(1, &[1, 2], &[6, 2]));
    assert_eq!(
        cells_f2_classify_key(CellsF2ClassifyKeyArgs {
            allow_month: true,
            rdim: 0,
            ldim: -1,
            kdim: -1,
            derive: 0,
            src: 1,
            dim: 0,
            scale: 0,
            is_native: true,
            is_generic: false,
            has_bin: false,
            attr_key_ok: false
        }),
        CellsKeyAction::Accept
    );
    assert_eq!(recfn_value_cast_fn(5, 701), 3449);
    assert_eq!(recfn_col_vec_type(1700, 6), 10);
    assert!(exists_types_compatible(23, 23, 20, 20));
    assert!(array_elem_type_ok(25));
    assert!(test_dim_rcol_attr_ok(0, 0, false, 0, false, false, 23));
    assert_eq!(topn_tournament_rows(10, 5, 100_000), Some(15));
    assert_eq!(topn_tournament_rows(0, 5, 100_000), Some(0));
    let mut kc = [0i32; 3];
    let mut po = [0i16; 3];
    let mut pp = [0i32; 3];
    assert_eq!(
        topn_partition_payload(&[1, 2, 3], &[2], &mut kc, &mut po, &mut pp),
        2
    );
    assert_eq!(par_groups_est_split(1000, 4, 1024, 64), (250, 16));
}
