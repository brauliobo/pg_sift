//! Unit tests for `num_affine`, `ext_ops`, `datebin`, and `agg_root` in `sift-agg-vexpr`.

use sift_agg_vexpr::agg_root::{
    BUILTIN_ALWAYS_RAISES, BUILTIN_CHECK_ARGS, BUILTIN_NEVER_RAISES, BoundSlot, BuiltinProcCache,
    BuiltinProcEntry, RollupMissTable, agg_bound_merge, agg_json_value_type_safe,
    agg_range_is_empty, agg_vec_type_decode, build_batch_sel_mask, classify_builtin_name,
    classify_builtin_pair, coalesce_fallback_rejects, genkeys_presize_target,
    genkeys_raw_probe_step, group_pack_oid_width, group_sum_f64_exact_batch,
    is_raising_builtin_name, is_volatile_quiet_name, linear_fits_type, linear_transform_sum,
    mask_has_nan_overlap, numeric_words_to_pg_digits, order_row_bound, parse_pg_int_op,
};
use sift_agg_vexpr::cal::{TS_NEG_INF, TS_POS_INF, USECS_PER_DAY};
use sift_agg_vexpr::datebin::{
    DATEBIN_INTERVAL_RANGE, DATEBIN_MONTH, DATEBIN_TS_RANGE, datebin_batch_calendar,
    datebin_batch_fixed, datebin_fixed_row, fast_mod64, recip_of,
};
use sift_agg_vexpr::ext_ops::{
    CMP_EQ, CMP_GT, CMP_LE, CMP_LT, CMP_NE, SubstrPlan, check_affine_range, cmp_bytes_with_op,
    concat_strict_valid, copy_valid_masked, drop_dead_valid, eval_derive_extract,
    extract_time_unit, fail_live_word, fold_ascii_upper_in_place, fold_ascii_upper_into,
    like_ascii_ic, lookup_extract_field, lookup_trunc_unit, mask_before_fail, mask_popcount,
    murmurhash64, plan_substr, prepare_strlen_valid, scatter_masked_slice, substr_ascii_slice,
    val_cache_must_freeze, val_cache_should_disable,
};
use sift_agg_vexpr::num_affine::{
    AffineCol, DeriveVecBits, affine_is_proper_prefix, combine_derive_validity, decode_i256_mag,
    encode_i256, eval_affine_64, eval_affine_128, eval_affine_256, i128_to_mag, limbs_to_i128,
    parse_scaled_numeric, pow10_i64_exact,
};
use sift_vec::VEC_WORDS;

#[test]
fn num_affine_parse_and_eval_widths() {
    assert_eq!(pow10_i64_exact(0), 1);
    assert_eq!(pow10_i64_exact(4), 10_000);
    assert_eq!(parse_scaled_numeric(b"123.45"), Some((12_345, 2)));
    assert_eq!(parse_scaled_numeric(b"-0.007"), Some((-7, 3)));
    assert_eq!(parse_scaled_numeric(b"42"), Some((42, 0)));
    assert_eq!(parse_scaled_numeric(b"bad"), None);
    assert_eq!(parse_scaled_numeric(b"1.2.3"), None);

    let x0 = [10i64, -20, 30];
    let x1 = [5i64, 4, -3];
    let facs = [
        AffineCol { x: &x0, k: 1, m: 2 },
        AffineCol {
            x: &x1,
            k: -1,
            m: 1,
        },
    ];
    let mut out64 = [0i64; 3];
    assert!(eval_affine_64(&facs, None, 3, &mut out64));
    assert_eq!(out64, [21 * 4, -39 * 3, 61 * (-4)]);

    // Trigger i64 overflow -> succeeds in i128.
    let big = [1_000_000_000_000i64, -2_000_000_000_000];
    let big_facs = [
        AffineCol {
            x: &big,
            k: 0,
            m: 100,
        },
        AffineCol {
            x: &big,
            k: 0,
            m: 100,
        },
    ];
    let mut o64 = [0i64; 2];
    assert!(!eval_affine_64(&big_facs, None, 2, &mut o64));

    let mut todo = [0u64; VEC_WORDS];
    todo[0] = 0b11;
    let mut out128 = [(0u64, 0i64); 2];
    assert!(eval_affine_128(
        &big_facs,
        false,
        |_| 0,
        2,
        &todo,
        |r, lo, hi| out128[r] = (lo, hi),
    ));
    assert_eq!(
        limbs_to_i128(out128[0].0, out128[0].1),
        100_000_000_000_000i128 * 100_000_000_000_000i128
    );

    // Three factors overflowing i128 -> succeeds in 192-bit container (i256).
    let huge = [1_000_000_000_000_000i64];
    let facs3 = [
        AffineCol {
            x: &huge,
            k: 0,
            m: 1,
        },
        AffineCol {
            x: &huge,
            k: 0,
            m: 1,
        },
        AffineCol {
            x: &huge,
            k: 0,
            m: -1,
        },
    ];
    let mut o128 = [(0u64, 0i64); 1];
    assert!(!eval_affine_128(
        &facs3,
        false,
        |_| 0,
        1,
        &todo,
        |r, lo, hi| o128[r] = (lo, hi)
    ));
    let mut o256 = [[0u64; 4]; 1];
    assert!(eval_affine_256(
        &facs3,
        false,
        |_| i128_to_mag(0),
        1,
        &todo,
        |r, l| o256[r] = l,
    ));
    let (neg, mag) = decode_i256_mag(o256[0]);
    assert!(neg);
    assert_eq!(encode_i256(neg, mag), o256[0]);

    let v0 = [0b1011u64];
    let n0 = [0b0100u64];
    let v1 = [0b1110u64];
    let used = [
        DeriveVecBits {
            valid: Some(&v0),
            nan: Some(&n0),
        },
        DeriveVecBits {
            valid: Some(&v1),
            nan: None,
        },
    ];
    let mut ov = [0u64; VEC_WORDS];
    let mut on = [0u64; VEC_WORDS];
    let (all_v, has_nan) = combine_derive_validity(&used, 4, &mut ov, &mut on);
    assert!(!all_v);
    assert!(has_nan);
    assert_eq!(ov[0], 0b1010);
    assert_eq!(on[0], 0b0100);

    assert!(affine_is_proper_prefix(
        1,
        &[3, 0, 0],
        &[10, 0, 0],
        &[1, 2, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0],
        2,
        &[3, 5, 0],
        &[10, 20, 0],
        &[1, 2, 0, 4, 0, 1, 0, 2, 0, 0, 0, 0],
    ));
}

#[test]
fn ext_ops_masks_strings_and_cache_policies() {
    assert_eq!(fail_live_word(0, 0), 0);
    assert_eq!(fail_live_word(5, 0), 0b1_1111);
    assert_eq!(fail_live_word(64, 0), !0u64);
    assert_eq!(fail_live_word(65, 1), 1);

    let mut out = [0u64; 2];
    mask_before_fail(&mut out, &[!0u64, !0u64], 66);
    assert_eq!(out, [!0u64, 0b11]);

    let mut dv = [0u64; 1];
    copy_valid_masked(&mut dv, &[!0u64], 5);
    assert_eq!(dv[0], 0b1_1111);

    drop_dead_valid(Some(&[0b11111]), &mut dv, 3, 5);
    assert_eq!(dv[0], 0b111);

    concat_strict_valid(Some(&[0b1101]), Some(&[0b1011]), &mut dv, 4);
    assert_eq!(dv[0], 0b1001);

    assert_eq!(lookup_trunc_unit("MONTH"), Some(5));
    assert_eq!(lookup_trunc_unit("nope"), None);
    assert_eq!(lookup_extract_field("ISODOW"), Some(5));

    assert!(cmp_bytes_with_op(b"abc", b"abc", CMP_EQ));
    assert!(cmp_bytes_with_op(b"abc", b"abd", CMP_LT));
    assert!(cmp_bytes_with_op(b"abc", b"abd", CMP_LE));
    assert!(cmp_bytes_with_op(b"abd", b"abc", CMP_GT));
    assert!(cmp_bytes_with_op(b"abd", b"abc", CMP_NE));

    assert_eq!(plan_substr(1, -1, true), SubstrPlan::NegLenError);
    assert_eq!(plan_substr(-5, 3, true), SubstrPlan::Empty);
    assert_eq!(
        plan_substr(2, 4, true),
        SubstrPlan::Slice { s1: 2, take: 4 }
    );
    assert_eq!(substr_ascii_slice(10, 2, 4, true), (1, 4));
    assert_eq!(substr_ascii_slice(10, 8, 99, true), (7, 3));

    assert_eq!(like_ascii_ic(2, true, true, b"foo", b"FoObAr"), 1);
    assert_eq!(like_ascii_ic(3, true, true, b"bar", b"FoObAr"), 1);
    assert_eq!(like_ascii_ic(4, true, true, b"foo", b"FoObAr"), 0);
    assert_eq!(like_ascii_ic(4, false, true, b"foo", "fóo".as_bytes()), -1);

    assert_ne!(murmurhash64(42), murmurhash64(43));
    assert!(!val_cache_must_freeze(10, 1024, 64, 40));
    assert!(val_cache_must_freeze(4096, 1024, 8192, 40));
    assert!(val_cache_should_disable(4096, 400));
    assert!(!val_cache_should_disable(4096, 500));

    assert_eq!(mask_popcount(&[0b10101, 0b11]), 5);

    let src = [10i32, 20, 30, 40];
    let mut dst = [0i64; 4];
    scatter_masked_slice(&src, &mut dst, 0, 0b1010, i64::from);
    assert_eq!(dst, [0, 20, 0, 40]);

    assert_eq!(extract_time_unit(3_660_000_000, 60_000_000), Some(1));
    assert_eq!(extract_time_unit(i64::MIN, 60_000_000), None);

    let mut upper = [0u8; 5];
    fold_ascii_upper_into(b"aBc1z", &mut upper);
    assert_eq!(&upper, b"ABC1Z");
    fold_ascii_upper_in_place(&mut upper);
    assert_eq!(&upper, b"ABC1Z");

    let mut bs_mask = [0u64; VEC_WORDS];
    bs_mask[0] = 0b1111;
    let mut out_valid = [0u64; VEC_WORDS];
    let mut oi = [99i64; 4];
    prepare_strlen_valid(&bs_mask, Some(&[0b1010]), 4, &mut out_valid, &mut oi);
    assert_eq!(out_valid[0], 0b1010);
    assert_eq!(oi[0], 0);
    assert_eq!(oi[2], 0);

    let ts = [0i64, 7_200_000_000, i64::MIN, 3_600_000_000];
    let mut ev_out = [0i64; 4];
    let mut ev_val = [0u64; VEC_WORDS];
    let all_ok = eval_derive_extract(
        &bs_mask,
        None,
        4,
        3_600_000_000,
        |r| ts[r],
        &mut ev_out,
        &mut ev_val,
    );
    assert!(!all_ok);
    assert_eq!(ev_out[1], 2);
    assert_eq!(ev_out[3], 1);

    assert!(check_affine_range(
        &bs_mask,
        Some(&[0b0111]),
        4,
        0,
        20,
        |r| (r as i64) * 10
    ));
    assert!(!check_affine_range(&bs_mask, None, 4, 0, 20, |r| (r
        as i64)
        * 10));
}

#[test]
fn datebin_fast_mod_and_batches() {
    let stride = 3_600_000_000i64;
    let r = recip_of(stride as u64);
    assert_eq!(fast_mod64(7_200_000_123, r, stride as u64), 123);
    assert_eq!(
        datebin_fixed_row(7_200_000_123, 0, stride, r),
        Ok(7_200_000_000)
    );
    assert_eq!(datebin_fixed_row(-1, 0, stride, r), Ok(-stride));
    assert_eq!(datebin_fixed_row(TS_POS_INF, 0, stride, r), Ok(TS_POS_INF));
    assert_eq!(datebin_fixed_row(TS_NEG_INF, 0, stride, r), Ok(TS_NEG_INF));
    assert_eq!(
        datebin_fixed_row(i64::MAX - 1, -100, stride, r),
        Err(DATEBIN_INTERVAL_RANGE)
    );

    let xs = [100i64, 500, 3_600_000_200, TS_POS_INF];
    let mut dst = [0i64; 4];
    let mask = [0u64; VEC_WORDS];
    assert_eq!(
        datebin_batch_fixed(
            stride,
            0,
            4,
            4,
            false,
            true,
            &[],
            &mask,
            &xs,
            None,
            &mut dst
        ),
        Ok(())
    );
    assert_eq!(dst, [0, 0, stride, TS_POS_INF]);

    let cal_xs = [0i64, USECS_PER_DAY * 5, USECS_PER_DAY * 40];
    let mut cal_dst = [0i64; 3];
    let res = datebin_batch_calendar(
        DATEBIN_MONTH,
        3,
        3,
        false,
        true,
        &[],
        &mask,
        &cal_xs,
        None,
        &mut cal_dst,
        |ts, _| Some((ts / (30 * USECS_PER_DAY)) * (30 * USECS_PER_DAY)),
    );
    assert_eq!(res, Ok(()));
    assert_eq!(cal_dst[0], 0);
    assert_eq!(cal_dst[1], 0);

    let err_res = datebin_batch_calendar(
        DATEBIN_MONTH,
        1,
        1,
        false,
        true,
        &[],
        &mask,
        &[10],
        None,
        &mut cal_dst[..1],
        |_, _| None,
    );
    assert_eq!(err_res, Err((DATEBIN_TS_RANGE, 0)));
}

#[test]
fn agg_root_classifiers_caches_and_tables() {
    assert!(is_raising_builtin_name("int4div"));
    assert!(!is_raising_builtin_name("textlen"));
    assert!(is_volatile_quiet_name("gen_random_uuid"));
    assert!(!is_volatile_quiet_name("setval"));

    assert_eq!(
        classify_builtin_name("pg_advisory_lock"),
        BUILTIN_ALWAYS_RAISES
    );
    assert_eq!(
        classify_builtin_name("jsonb_path_exists_opr"),
        BUILTIN_NEVER_RAISES
    );
    assert_eq!(
        classify_builtin_name("jsonb_path_match"),
        BUILTIN_ALWAYS_RAISES
    );
    assert_eq!(
        classify_builtin_name("jsonb_path_exists"),
        BUILTIN_CHECK_ARGS
    );
    assert_eq!(classify_builtin_name("int4pl"), BUILTIN_CHECK_ARGS);
    assert_eq!(classify_builtin_name("int4div"), BUILTIN_CHECK_ARGS);
    assert_eq!(classify_builtin_name("dsqrt"), BUILTIN_ALWAYS_RAISES);
    assert_eq!(classify_builtin_name("lower"), BUILTIN_NEVER_RAISES);
    assert_eq!(classify_builtin_pair("lower", "int4pl"), BUILTIN_CHECK_ARGS);

    let mut pc = BuiltinProcCache::new();
    let slot = pc.lookup(1234, 1).unwrap_err();
    let ent = BuiltinProcEntry {
        fid: 1234,
        epoch: 1,
        prorettype: 23,
        cls: BUILTIN_CHECK_ARGS,
        provolatile: b'i',
        proretset: false,
        vol_quiet_noargs: false,
    };
    pc.store(slot, ent);
    assert_eq!(pc.lookup(1234, 1), Ok(ent));
    assert!(pc.lookup(1234, 2).is_err());

    assert_eq!(parse_pg_int_op("int48pl"), b'+');
    assert_eq!(parse_pg_int_op("int2mi"), b'-');
    assert_eq!(parse_pg_int_op("int8mul"), b'*');
    assert_eq!(parse_pg_int_op("int4div"), 0);

    assert!(linear_fits_type(2, 10, 21, -100, 100));
    assert!(!linear_fits_type(2, 10, 21, 0, 30_000));
    assert_eq!(linear_transform_sum(3, 5, 10, 0, 4), Some((50, 0)));
    assert!(agg_json_value_type_safe(25, true));
    assert!(!agg_json_value_type_safe(114, true));
    assert!(agg_json_value_type_safe(114, false));

    let (digits, n, weight) = numeric_words_to_pg_digits(&[123_456], 2);
    assert_eq!(n, 2);
    assert_eq!(digits[0], 5600);
    assert_eq!(digits[1], 1234);
    assert_eq!(weight, 0);

    assert!(mask_has_nan_overlap(&[0b0100], &[0b1100], 4));
    assert!(!mask_has_nan_overlap(&[0b0001], &[0b1100], 4));
    assert_eq!(genkeys_presize_target(10_000, 16 * 1024 * 1024, 1), 10_000);
    assert_eq!(genkeys_presize_target(100, 16 * 1024 * 1024, 1), 0);

    let (mut probes, mut misses) = (0u16, 0u16);
    let mut bypassed = false;
    for _ in 0..1024 {
        if genkeys_raw_probe_step(&mut probes, &mut misses, true) {
            bypassed = true;
            break;
        }
    }
    assert!(bypassed);

    assert_eq!(agg_vec_type_decode(23, -1), Some((1, 0, 0)));
    assert_eq!(
        agg_vec_type_decode(1700, ((10 << 16) | 2) + 4),
        Some((4, 10, 2))
    );
    assert_eq!(agg_vec_type_decode(1700, -1), None);

    assert!(coalesce_fallback_rejects(0, 5, 10));
    assert!(!coalesce_fallback_rejects(0, 10, 10));

    let mut bounds = [BoundSlot::default(); 8];
    let mut nb = 0usize;
    agg_bound_merge(&mut bounds, &mut nb, 0, true, 10, false, 0);
    agg_bound_merge(&mut bounds, &mut nb, 0, false, 0, true, 20);
    assert_eq!(nb, 1);
    assert!(!agg_range_is_empty(&bounds[..nb]));
    agg_bound_merge(&mut bounds, &mut nb, 0, true, 25, false, 0);
    assert!(agg_range_is_empty(&bounds[..nb]));

    let mut dst_mask = [0u64; VEC_WORDS];
    let (na, all_act) = build_batch_sel_mask(None, 5, &mut dst_mask);
    assert_eq!((na, all_act, dst_mask[0]), (5, true, 0b1_1111));

    assert_eq!(order_row_bound("=", false, 1), 1);
    assert_eq!(order_row_bound("<=", false, 10), 10);
    assert_eq!(order_row_bound(">", true, 10), 9);

    assert_eq!(group_pack_oid_width(16), (1, false));
    assert_eq!(group_pack_oid_width(23), (4, true));
    assert_eq!(group_pack_oid_width(20), (8, true));
    assert_eq!(
        group_sum_f64_exact_batch(1.5, &[10.0, 2.5, 3.0], &[0b101], 3, 0),
        Some(14.5)
    );
    assert_eq!(
        group_sum_f64_exact_batch(f64::MAX, &[f64::MAX], &[0b1], 1, 0),
        None
    );

    let mut tbl = RollupMissTable::new();
    tbl.record_rollup_miss(100, "missing_dim", false, 2, 50);
    tbl.record_rollup_miss(200, "missing_grain", true, 5, 200);
    tbl.record_rollup_miss(200, "missing_grain", true, 3, 100);
    tbl.attach_rollup_advice(200, "missing_grain", 999, "CREATE INDEX ...");
    tbl.record_index_advice(300, "idx", 500, "CREATE INDEX idx_t ...");
    assert_eq!(tbl.len(), 3);
    let order = tbl.sorted_indices();
    assert_eq!(tbl.get(order[0]).map(|e| (e.rel, e.scans)), Some((200, 8)));
    tbl.clear();
    assert!(tbl.is_empty());
}
