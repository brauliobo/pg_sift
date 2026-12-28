//! Safe-crate unit tests covering C-to-Rust engine migrations in `sift-agg-exec`.

use sift_abi::agg::SAGG_AVG;
use sift_abi::agg::SAGG_C_BOOL;
use sift_abi::agg::SAGG_C_F64;
use sift_abi::agg::SAGG_C_I32;
use sift_abi::agg::SAGG_C_I64;
use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::agg::SAGG_COUNT;
use sift_abi::agg::SAGG_COUNT_DISTINCT;
use sift_abi::agg::SAGG_COUNT_ROWS;
use sift_abi::agg::SAGG_COUNT_STAR;
use sift_abi::agg::SAGG_GROUPING;
use sift_abi::agg::SAGG_MAX;
use sift_abi::agg::SAGG_MIN;
use sift_abi::agg::SAGG_SUM;
use sift_abi::agg::SIFT_STR_NULL;
use sift_abi::pg::BOOLOID;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TEXTOID;
use sift_agg_exec::par::dsm::AGGREC_DIST_FUSED;
use sift_agg_exec::par::radix_buf::{
    ParDistBatcher, RadixSinkBuf, RadixStageBuf, decode_dist_rec, hash_radix_part,
    unpack_framed_chunk,
};
use sift_agg_exec::par::threads_pack::{
    PackFsumActiveArgs, UnpackedAcc, decode_dist_keys, fsum_of_double, grp_agg_words,
    is_par_plain_col, pack_dist_i64_active, pack_fsum_active, pack_minmax_active,
    pack_nonnull_flags, pack_rows_i64_key, pack_rows_tids, pack_wide_sum_hi, par_add_leaf_slot,
    par_distinct_why_code, prep_ts_bin_slice, unpack_dist_accs, unpack_grp_accs, unpack_grp_keys,
    unpack_pin_fold_accs, unpack_pin_word_keys,
};
use sift_agg_exec::par::win_slots::{ParWinSlotRing, ParWinWantedArgs, par_win_wanted};
use sift_agg_exec::topn_scan::{
    TopnColData, TopnColView, datum_order_i64, f64_order_i64, lead_may_win, scan_table_batch,
};
use sift_agg_exec::unnest::emit::ARITH_ADD;
use sift_agg_exec::unnest::emit::ARITH_COL;
use sift_agg_exec::unnest::emit::ARITH_CONST;
use sift_agg_exec::unnest::emit::ChunkStep;
use sift_agg_exec::unnest::emit::UNNEST_GATHER_NONE;
use sift_agg_exec::unnest::emit::UNNEST_VEC_STRVIEW;
use sift_agg_exec::unnest::emit::UnnestPairBuf;
use sift_agg_exec::unnest::emit::drive_unnest_chunk;
use sift_agg_exec::unnest::emit::{EvalArithPairsArgs, eval_arith_pairs};
use sift_agg_exec::unnest::plan::COLD_ASTEXT;
use sift_agg_exec::unnest::plan::COLD_LOSSY;
use sift_agg_exec::unnest::plan::COLK_SCALAR;
use sift_agg_exec::unnest::plan::COLS_F8;
use sift_agg_exec::unnest::plan::COLS_INT;
use sift_agg_exec::unnest::plan::COLS_STR;
use sift_agg_exec::unnest::plan::COLT_BOOL;
use sift_agg_exec::unnest::plan::COLT_FLOAT8;
use sift_agg_exec::unnest::plan::COLT_INT4;
use sift_agg_exec::unnest::plan::COLT_TEXT;
use sift_agg_exec::unnest::plan::CellsDimMeta;
use sift_agg_exec::unnest::plan::SAGG_E_EACH;
use sift_agg_exec::unnest::plan::SAGG_J_INNER_EQUI;
use sift_agg_exec::unnest::plan::SAGG_J_LEFT_EQUI;
use sift_agg_exec::unnest::plan::SAGG_J_RANGE_SMALL;
use sift_agg_exec::unnest::plan::SAGG_SRC_ATTR;
use sift_agg_exec::unnest::plan::SAGG_SRC_ELEM;
use sift_agg_exec::unnest::plan::cells_filter_dims_f2_ok;
use sift_agg_exec::unnest::plan::cells_filter_dims_ok;
use sift_agg_exec::unnest::plan::leaf_holds_type;
use sift_agg_exec::unnest::plan::leaf_stored_type;
use sift_agg_exec::unnest::plan::two_fact_probe_ok;
use sift_agg_exec::unnest::plan::{CellsAggOkArgs, cells_agg_ok};
use sift_agg_exec::unnest::plan::{CellsAttrColOkArgs, cells_attr_col_ok};
use sift_agg_exec::win::regroup::{
    CELL_NULL, CELL_VALUE, RegroupOrdKey, VEC_F64, VEC_I64, VEC_STRVIEW, WinRegroup, regroup_fits,
    regroup_type_ok, seal_cell_states,
};
use sift_agg_exec::win::spill_codec::{
    PG_FLOAT8_GT, PG_INT8_LT, SpillKeyKind, WinSpillCodec, spill_f8_eq, spill_key_kind,
    spill_value_op, spill_value_type,
};
use sift_vec::VEC_WORDS;

#[test]
fn win_regroup_partition_sort_and_keep_best() {
    assert!(regroup_type_ok(VEC_I64));
    assert!(regroup_type_ok(VEC_STRVIEW));
    assert!(regroup_fits(
        &[VEC_I64, VEC_F64],
        1,
        100.0,
        10.0,
        0,
        1 << 20
    ));

    let ord = [RegroupOrdKey {
        slot: 1,
        desc: true,
        nulls_first: false,
        non_c_coll: false,
    }];
    let mut rg = WinRegroup::new(
        vec![VEC_I64, VEC_I64],
        1,
        ord.to_vec(),
        2,
        1 << 20,
        1000,
        1000,
    );
    let rows = [(10i64, 1i64), (20, 5), (10, 9), (10, 3), (20, 2), (20, 8)];
    for (idx, &(p, v)) in rows.iter().enumerate() {
        let gid = rg.group_of(&[p], &[false], 0).unwrap();
        rg.push_row(
            idx as u64,
            gid,
            &[CELL_VALUE, CELL_VALUE],
            &[&p.to_ne_bytes(), &v.to_ne_bytes()],
            &[&[], &[]],
            0,
        );
    }
    assert_eq!(rg.nrows(), 6);
    let kept = rg
        .keep_best(0, |_, _, _| Ok::<i32, ()>(0), |_, _, _| Ok(0), |_, _| Ok(0))
        .unwrap();
    assert!(kept);
    assert_eq!(rg.nrows(), 4);
    rg.sort_by_partition();
    assert_eq!(rg.order.len(), 4);
    let mut valid = [0u64; VEC_WORDS];
    let mut nan = [0u64; VEC_WORDS];
    let (all_v, has_n) =
        seal_cell_states(&[CELL_VALUE, CELL_NULL, CELL_VALUE], &mut valid, &mut nan);
    assert!(!all_v);
    assert!(!has_n);
    assert_eq!(valid[0], 0b101);
}

#[test]
fn win_spill_codec_roundtrip_and_peer_changes() {
    assert_eq!(spill_key_kind(VEC_I64), SpillKeyKind::Int8);
    assert_eq!(spill_value_type(SpillKeyKind::Int8, 0), INT8OID);
    assert_eq!(spill_value_op(SpillKeyKind::Int8, false, 0, 0), PG_INT8_LT);
    assert_eq!(
        spill_value_op(SpillKeyKind::Float8, true, 0, 0),
        PG_FLOAT8_GT
    );
    assert!(spill_f8_eq(f64::NAN, f64::NAN));
    assert!(!spill_f8_eq(1.0, 2.0));

    let mut codec = WinSpillCodec::new(
        &[VEC_I64, VEC_STRVIEW],
        &[8, 16],
        &[true, false],
        &[0],
        &[false],
        &[false],
        true,
    );
    assert!(codec.raw_keys);
    let val = 42i64.to_ne_bytes();
    let long_s = b"abcdefghijklmnop";
    let mut sv_bytes = [0u8; 16];
    sv_bytes[0..4].copy_from_slice(&(long_s.len() as u32).to_ne_bytes());
    sv_bytes[4..8].copy_from_slice(&long_s[0..4]);
    let encoded = codec
        .encode_payload(
            99,
            &[CELL_VALUE, CELL_VALUE],
            &[&val, &sv_bytes],
            &[&[], long_s],
            |_, _, _| Ok::<(), ()>(()),
        )
        .unwrap()
        .to_vec();

    let mut out_tag = 0u64;
    let mut out_st = [0u8; 2];
    let mut c0 = [0u8; 8];
    let mut c1 = [0u8; 16];
    let mut copied_str = Vec::new();
    {
        let mut cells: [&mut [u8]; 2] = [&mut c0, &mut c1];
        codec
            .decode_payload(
                &encoded,
                &mut out_tag,
                &mut out_st,
                &mut cells,
                |_, _| Ok::<(u64, usize), ()>((0, 0)),
                |_, bytes| {
                    copied_str = bytes.to_vec();
                    Ok(0x1234_5678u64)
                },
            )
            .unwrap();
    }
    assert_eq!(out_tag, 99);
    assert_eq!(out_st, [CELL_VALUE, CELL_VALUE]);
    assert_eq!(i64::from_ne_bytes(c0), 42);
    assert_eq!(copied_str, long_s);
    assert_eq!(
        u64::from_ne_bytes(c1[8..16].try_into().unwrap()),
        0x1234_5678
    );

    let mut peers = [0i64; 1];
    codec
        .step_peer_changes(
            &[true],
            &[0],
            &[10],
            &[false],
            &mut peers,
            |_, _, _, _| Ok::<bool, ()>(true),
            || {},
            |_, _, v| Ok(v),
        )
        .unwrap();
    assert_eq!(peers[0], 0);
    codec
        .step_peer_changes(
            &[true],
            &[0],
            &[20],
            &[false],
            &mut peers,
            |_, _, _, _| Ok::<bool, ()>(true),
            || {},
            |_, _, v| Ok(v),
        )
        .unwrap();
    assert_eq!(peers[0], 1);
}

#[test]
fn par_threads_pack_fsum_and_emit() {
    let (n, v0, v1, aux) = fsum_of_double(12.5, 1);
    assert_eq!(n & 0xffff_ffff_ffff, 1);
    assert!(v0 != 0 || v1 != 0 || aux != 0);

    assert_eq!(grp_agg_words(SAGG_COUNT_STAR, 0, false, 0, false, false), 0);
    assert_eq!(
        grp_agg_words(SAGG_COUNT, INT4OID, false, 0, false, false),
        1
    );
    assert_eq!(grp_agg_words(SAGG_SUM, INT8OID, false, 0, false, false), 3);
    assert_eq!(
        grp_agg_words(SAGG_AVG, FLOAT8OID, false, 0, false, false),
        4
    );
    assert_eq!(grp_agg_words(SAGG_MIN, INT4OID, false, 0, false, false), 2);

    let active = [0b1011u64];
    let isnull = [false, true, false, false];
    let mut nn = [0u64; 3];
    pack_nonnull_flags(4, &active, &isnull, &mut nn);
    assert_eq!(nn, [1, 0, 1]);

    let (mut w0, mut w1, mut w2, mut w3) = ([0u64; 3], [0u64; 3], [0u64; 3], [0u64; 3]);
    pack_fsum_active(PackFsumActiveArgs {
        n: 4,
        active: &active,
        isnull: &isnull,
        fvals: &[1.0, 2.0, 3.0, 4.0],
        w0: &mut w0,
        w1: &mut w1,
        w2: &mut w2,
        w3: &mut w3,
    });
    assert_eq!(w0[1], 0);
    assert_ne!(w0[0], 0);

    let mut hi = [0u64; 2];
    pack_wide_sum_hi(&[(-5i64) as u64, 5], &mut hi);
    assert_eq!(hi, [u64::MAX, 0]);

    let (mut hm, mut vm) = ([0u64; 3], [0u64; 3]);
    pack_minmax_active(
        4,
        &active,
        &isnull,
        Some(&[10, 20, 30, 40]),
        None,
        &mut hm,
        &mut vm,
    );
    assert_eq!(hm, [1, 0, 1]);
    assert_eq!(vm, [10, 0, 40]);

    let (mut dv, mut dnl) = ([0u64; 3], [0u8; 3]);
    pack_dist_i64_active(4, &active, &isnull, &[10, 20, 30, 40], &mut dv, &mut dnl);
    assert_eq!(dv, [10, 20, 40]);
    assert_eq!(dnl, [0, 1, 0]);

    let mut tids = [0u64; 3];
    pack_rows_tids(4, &active, 7, &mut tids);
    assert_eq!(tids, [(7 << 16), (7 << 16) | 1, (7 << 16) | 3]);

    let (mut rk, mut rnl) = ([0i64; 3], [false; 3]);
    pack_rows_i64_key(4, &active, &isnull, &[10, 20, 30, 40], &mut rk, &mut rnl);
    assert_eq!(rk, [10, 20, 40]);
    assert_eq!(rnl, [false, true, false]);

    let mut out_k = [0i64; 2];
    let nl = unpack_grp_keys(
        2,
        0b10,
        true,
        &[10 ^ (1u64 << 63), 0, 0],
        &[0, SIFT_STR_NULL],
        &mut out_k,
    );
    assert_eq!(out_k[0], 10);
    assert_eq!(nl, 0b10);

    let mut accs = [UnpackedAcc::default(); 3];
    unpack_grp_accs(
        &[SAGG_COUNT_STAR, SAGG_COUNT, SAGG_MAX],
        0,
        0,
        9,
        &[4, 1, 99],
        &mut accs,
    );
    assert_eq!(accs[0].n, 9);
    assert_eq!(accs[1].n, 4);
    assert_eq!((accs[2].n, accs[2].v0), (1, 99));

    let (dnl2, tslot) = decode_dist_keys(&[false, true], true, 2, &[55, 0], 3, &mut out_k);
    assert_eq!((dnl2, tslot, out_k[0]), (0, Some(1), 55));

    let mut daccs = [UnpackedAcc::default(); 2];
    unpack_dist_accs(&[SAGG_COUNT_DISTINCT, SAGG_MIN], 5, 12, &[], &mut daccs);
    assert_eq!(daccs[0].v0, 12);
    assert_eq!(daccs[1].mm_idx, 0);

    let mut paccs = [UnpackedAcc::default(); 2];
    unpack_pin_fold_accs(
        &[SAGG_COUNT_STAR, SAGG_SUM],
        None,
        None,
        3,
        &[(-7i64) as u64],
        &mut paccs,
    );
    assert_eq!(paccs[0].n, 3);
    assert_eq!((paccs[1].v0 as i64, paccs[1].v1), (-7, -1));

    let pwnl = unpack_pin_word_keys(2, 0, &[u64::MAX, 42 ^ (1u64 << 63)], &[0, 0], &mut out_k);
    assert_eq!((pwnl, out_k[0], out_k[1]), (1, 0, 42));

    assert_eq!(par_distinct_why_code(1, true, 0, 0, 8), 1);
    assert_eq!(par_distinct_why_code(9, false, 1, 0, 8), 2);
    assert_eq!(par_distinct_why_code(1, false, 1, 0, 8), 0);
    assert!(is_par_plain_col(0, 0, 0, 0, 1, 1000, INT4OID));

    let (mut ls, mut cs, mut nleaves) = ([0i32; 4], [false; 4], 0usize);
    assert_eq!(
        par_add_leaf_slot(&mut ls, &mut cs, &mut nleaves, 5, true),
        Some(0)
    );
    assert_eq!(
        par_add_leaf_slot(&mut ls, &mut cs, &mut nleaves, 5, false),
        Some(0)
    );
    assert!(!cs[0]);

    let (mut mo, mut vo) = ([0u64; VEC_WORDS], [0u64; VEC_WORDS]);
    assert_eq!(
        prep_ts_bin_slice(3, &[0b1111], &[false, true, false], &mut mo, &mut vo),
        3
    );
    assert_eq!((mo[0], vo[0]), (0b111, 0b101));
}
