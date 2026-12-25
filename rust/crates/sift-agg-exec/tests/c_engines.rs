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
    UnpackedAcc, decode_dist_keys, fsum_of_double, grp_agg_words, is_par_plain_col,
    pack_dist_i64_active, pack_fsum_active, pack_minmax_active, pack_nonnull_flags,
    pack_rows_i64_key, pack_rows_tids, pack_wide_sum_hi, par_add_leaf_slot, par_distinct_why_code,
    prep_ts_bin_slice, unpack_dist_accs, unpack_grp_accs, unpack_grp_keys, unpack_pin_fold_accs,
    unpack_pin_word_keys,
};
use sift_agg_exec::par::win_slots::{ParWinSlotRing, par_win_wanted};
use sift_agg_exec::topn_scan::{
    TopnColData, TopnColView, datum_order_i64, f64_order_i64, lead_may_win, scan_table_batch,
};
use sift_agg_exec::unnest_emit::{
    ARITH_ADD, ARITH_COL, ARITH_CONST, ARITH_MUL, ChunkStep, UNNEST_GATHER_NONE,
    UNNEST_VEC_STRVIEW, UnnestPairBuf, drive_unnest_chunk, eval_arith_pairs,
};
use sift_agg_exec::unnest_plan::{
    COLD_ASTEXT, COLD_LOSSY, COLK_SCALAR, COLS_F8, COLS_INT, COLS_STR, COLT_BOOL, COLT_FLOAT8,
    COLT_INT4, COLT_TEXT, CellsDimMeta, SAGG_E_EACH, SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI,
    SAGG_J_RANGE_SMALL, SAGG_SRC_ATTR, SAGG_SRC_ELEM, cells_agg_ok, cells_attr_col_ok,
    cells_filter_dims_f2_ok, cells_filter_dims_ok, leaf_holds_type, leaf_stored_type,
    two_fact_probe_ok,
};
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
fn par_radix_stage_sink_and_dist_batcher() {
    assert_eq!(hash_radix_part(0xC000_0000_0000_0000, 2), 3);

    let mut stg = RadixStageBuf::new(4, 2, 16);
    let mut flushed = Vec::new();
    stg.put_rec(0, &[1u8; 10], |p, b, n| {
        flushed.push((p, b.to_vec(), n));
        Ok::<(), ()>(())
    })
    .unwrap();
    stg.put_rec(0, &[2u8; 10], |p, b, n| {
        flushed.push((p, b.to_vec(), n));
        Ok::<(), ()>(())
    })
    .unwrap();
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].0, 0);
    assert_eq!(flushed[0].2, 1);
    stg.flush_all(|p, b, n| {
        flushed.push((p, b.to_vec(), n));
        Ok::<(), ()>(())
    })
    .unwrap();
    assert_eq!(flushed.len(), 2);
    assert_eq!(stg.part_items()[0], 2);

    let mut sink = RadixSinkBuf::new(64);
    let mut wire = Vec::new();
    sink.put(b"hello", |c| {
        wire.extend_from_slice(c);
        Ok::<(), ()>(())
    })
    .unwrap();
    sink.put(b"world!", |c| {
        wire.extend_from_slice(c);
        Ok::<(), ()>(())
    })
    .unwrap();
    sink.finish(|c| {
        wire.extend_from_slice(c);
        Ok::<(), ()>(())
    })
    .unwrap();
    let mut recs = Vec::new();
    unpack_framed_chunk(&wire, |r| {
        recs.push(r.to_vec());
        Ok::<(), ()>(())
    })
    .unwrap();
    assert_eq!(recs, vec![b"hello".to_vec(), b"world!".to_vec()]);

    let mut raw = vec![0u8; 48];
    raw[0..4].copy_from_slice(&48u32.to_ne_bytes());
    raw[4..6].copy_from_slice(&4u16.to_ne_bytes());
    raw[6..8].copy_from_slice(&AGGREC_DIST_FUSED.to_ne_bytes());
    raw[8..16].copy_from_slice(&0xAAu64.to_ne_bytes());
    raw[16..24].copy_from_slice(&77i64.to_ne_bytes());
    raw[24..26].copy_from_slice(&1u16.to_ne_bytes());
    raw[32..40].copy_from_slice(&0b101u64.to_ne_bytes());
    raw[40..44].copy_from_slice(b"pref");
    let dec = decode_dist_rec(&raw).unwrap();
    assert!(dec.fused);
    assert_eq!(dec.slot, 1);
    assert_eq!(dec.val, 77);
    assert_eq!(dec.mask, 0b101);
    assert_eq!(dec.prefix, b"pref");

    let mut batcher = ParDistBatcher::new(2, 2);
    batcher
        .add_rec(&raw, |_, _| Ok::<(), ()>(()), |_, _| Ok::<(), ()>(()))
        .unwrap();
    let mut fused_flushed = 0usize;
    batcher
        .flush_all(
            2,
            |_, _| Ok::<(), ()>(()),
            |f, fb| {
                assert_eq!(f, 1);
                fused_flushed += fb.len();
                Ok::<(), ()>(())
            },
        )
        .unwrap();
    assert_eq!(fused_flushed, 1);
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
    pack_fsum_active(
        4,
        &active,
        &isnull,
        &[1.0, 2.0, 3.0, 4.0],
        &mut w0,
        &mut w1,
        &mut w2,
        &mut w3,
    );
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

#[test]
fn par_win_slots_unnest_and_topn_scan() {
    assert!(par_win_wanted(
        false,
        true,
        0,
        false,
        false,
        4,
        &[2],
        &[2],
        &[true],
        &[false]
    ));
    let mut ring = ParWinSlotRing::new(2, 1, 1, vec![true]);
    assert!(ring.starts_partition(&[100], &[0]));
    ring.set_partition_key(&[100], &[0]);
    assert!(!ring.starts_partition(&[100], &[0]));
    ring.slots[0].start_partition();
    ring.slots[0].push_row(1, &[10], &[0], &[5], &[0], &[true]);
    assert_eq!(ring.slots[0].n, 1);

    // UnnestPairBuf + arith + chunk
    let mut pb = UnnestPairBuf::new(&[UNNEST_VEC_STRVIEW], &[16], &[TEXTOID], &[-1], &[false]);
    pb.push_none(0);
    pb.push_row(1, &[true], &[&[]], &[b"hello world!!"]);
    assert_eq!(pb.n, 2);
    assert_eq!(pb.eidx[0], UNNEST_GATHER_NONE);
    assert_eq!(pb.str_bytes(0, 1), b"hello world!!");

    let obs = [0b11u64; VEC_WORDS];
    let prog_word = u64::from_le_bytes([
        ARITH_COL,
        ARITH_CONST,
        ARITH_ADD,
        ARITH_COL + 1,
        ARITH_MUL,
        0,
        0,
        0,
    ]);
    let cval = [prog_word as i64, 0, 0, 0];
    let mut out_d = [0.0f64; 2];
    let mut out_v = [0u64; VEC_WORDS];
    eval_arith_pairs(
        2,
        &obs,
        &cval,
        3.0,
        &[false, true],
        &[true, true],
        &[None, None],
        &[None, Some(&[2.0, 4.0])],
        &[Some(&[1, 5]), None],
        &mut out_d,
        &mut out_v,
    )
    .unwrap();
    assert_eq!(out_d, [8.0, 32.0]);

    let mut steps = Vec::new();
    let mut pidx = [0u32; 4];
    let mut eidx = [0u32; 4];
    let cnt = drive_unnest_chunk(
        3,
        9,
        2,
        Some(&[0b111]),
        Some(&[false, true, false]),
        &mut pidx,
        &mut eidx,
        |s| {
            steps.push(s);
        },
    );
    assert_eq!(cnt, 3);
    assert_eq!(
        steps,
        vec![
            ChunkStep::FlushPairs(1),
            ChunkStep::LatePair(1),
            ChunkStep::FlushPairs(1)
        ]
    );

    // Unnest plan checks
    assert!(leaf_holds_type(
        TEXTOID,
        -1,
        COLK_SCALAR,
        0,
        COLD_ASTEXT,
        COLS_STR,
        COLT_TEXT
    ));
    assert!(!leaf_holds_type(
        INT4OID,
        -1,
        COLK_SCALAR,
        0,
        COLD_LOSSY,
        COLS_INT,
        COLT_INT4
    ));
    assert_eq!(
        leaf_stored_type(COLK_SCALAR, 0, 0, COLS_F8, COLT_FLOAT8),
        FLOAT8OID
    );
    assert_eq!(
        leaf_stored_type(COLK_SCALAR, 0, 0, COLS_INT, COLT_BOOL),
        BOOLOID
    );
    assert!(cells_agg_ok(
        SAGG_COUNT_ROWS,
        0,
        0,
        0,
        0,
        0,
        false,
        false,
        0,
        false,
        0,
        true,
        SAGG_E_EACH,
        false,
        false
    ));
    assert!(cells_agg_ok(
        SAGG_GROUPING,
        0,
        0,
        0,
        0,
        0,
        false,
        false,
        0,
        false,
        0,
        false,
        0,
        true,
        false
    ));
    assert!(!cells_agg_ok(
        SAGG_SUM,
        0,
        SAGG_SRC_ELEM,
        0,
        0,
        0,
        false,
        false,
        0,
        false,
        SAGG_C_F64,
        false,
        0,
        false,
        true
    ));
    assert!(cells_attr_col_ok(
        SAGG_SRC_ATTR,
        0,
        1,
        0,
        0,
        false,
        false,
        0,
        false,
        BOOLOID,
        SAGG_C_BOOL,
        true,
        true
    ));
    assert!(!cells_attr_col_ok(
        SAGG_SRC_ATTR,
        0,
        1,
        0,
        0,
        false,
        false,
        0,
        false,
        BOOLOID,
        SAGG_C_BOOL,
        true,
        false
    ));
    assert!(cells_attr_col_ok(
        SAGG_SRC_ATTR,
        0,
        1,
        0,
        0,
        false,
        false,
        0,
        false,
        INT4OID,
        SAGG_C_I32,
        true,
        false
    ));
    assert!(cells_attr_col_ok(
        SAGG_SRC_ATTR,
        0,
        1,
        0,
        0,
        false,
        false,
        0,
        false,
        TEXTOID,
        SAGG_C_TEXT,
        true,
        false
    ));
    let mut dm = CellsDimMeta {
        mode: SAGG_J_RANGE_SMALL,
        first_row: false,
        probed: false,
        has_on: false,
        nkeys: 1,
        npay: 1,
        null_safe: 0,
        fsrc: [SAGG_SRC_ATTR; 8],
        fatt: [1; 8],
        fslot: [0; 8],
        kx: [0; 8],
        ftype_base: [INT4OID; 8],
        ktype_base: [INT4OID; 8],
    };
    assert!(cells_filter_dims_ok(&[dm]));
    let mut dm_left = dm;
    dm_left.mode = SAGG_J_LEFT_EQUI;
    dm_left.fsrc[0] = SAGG_SRC_ELEM;
    dm_left.ftype_base[0] = TEXTOID;
    dm_left.ktype_base[0] = TEXTOID;
    dm.mode = SAGG_J_INNER_EQUI;
    assert_eq!(cells_filter_dims_f2_ok(&[dm, dm_left]), Some((0, 1)));
    assert!(two_fact_probe_ok(
        1,
        &[SAGG_SRC_ATTR],
        &[0],
        &[1],
        &[INT4OID],
        false
    ));
    assert_eq!(SAGG_C_I64, 2);

    // Top-N scan
    assert!(f64_order_i64(-10.0) < f64_order_i64(-0.0));
    assert_eq!(f64_order_i64(-0.0), f64_order_i64(0.0));
    assert!(f64_order_i64(10.0) < f64_order_i64(f64::NAN));
    assert_eq!(datum_order_i64(u64::from(42u32), INT2OID), 42);
    assert_eq!(datum_order_i64(u64::from(100u32), DATEOID), 100);
    assert!(lead_may_win(false, false, false, 5, false, 10, false));
    assert!(!lead_may_win(false, false, false, 10, false, 10, false));
    assert!(lead_may_win(false, false, true, 10, false, 10, false));

    let tags = [100u64, 101, 102];
    let vals = [30i64, 5, 20];
    let cols = [TopnColView {
        all_valid: true,
        valid: None,
        data: TopnColData::I64(&vals),
    }];
    let mut seen = Vec::new();
    scan_table_batch(
        3,
        None,
        &tags,
        &cols,
        false,
        false,
        false,
        true,
        25,
        false,
        |tid, keys, nulls| {
            seen.push((tid, keys[0], nulls));
            Ok::<bool, ()>(false)
        },
        || (true, 25, false),
    )
    .unwrap();
    assert_eq!(seen, vec![(101, 5, 0), (102, 20, 0)]);
}
