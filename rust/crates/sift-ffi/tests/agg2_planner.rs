//! Integration tests for AGG2 live Rust planner, join, scope, star, unnest, and
//! Time-bound cutover modules.
#![cfg(feature = "host-pg")]

use core::ffi::c_char;
use core::ptr;

use sift_pg_agg_exec::{CSiftVec, CSiftVecParts, SVEC_I32, SVEC_I64};
use sift_pg_agg_plan::plan::abi::star::CSiftStarRange;
use sift_pg_agg_plan::plan::bridge::support::CSiftArrayLayout;
use sift_pg_agg_plan::plan::join::par::{
    sift_rs_jpar_buf_append, sift_rs_jpar_buf_cap, sift_rs_jpar_next_rec, sift_rs_jpar_worker_budget,
};
use sift_pg_agg_plan::plan::join::series::{CSiftSeriesCursor, sift_series_expand, sift_series_in};
use sift_pg_agg_plan::plan::qual::time_bounds::{
    CSiftTimeBound, sift_agg_time_bound_zone_safe, sift_rs_tb_parse_year_numeric, sift_rs_tb_trunc_unit,
};
use sift_pg_agg_plan::plan::scope::col_keys::{
    sift_keymap_type, sift_member_hash_bytes, sift_rs_keymap_column_refusal, sift_scope_word_type,
};
use sift_pg_agg_plan::plan::star::push::sift_star_coalesce_ranges;
use sift_pg_agg_plan::plan::star::row::{SiftRsStarNormPeriodArgs, sift_rs_star_norm_period, sift_star_int_width};
use sift_pg_agg_plan::plan::unnest::cursor::{
    CSiftUnnestCursor, CSiftUnnestIn, SiftUnnestCountCodesArgs, sift_unnest_any, sift_unnest_count_bits,
    sift_unnest_count_codes, sift_unnest_done, sift_unnest_elem_mask, sift_unnest_expand, sift_unnest_float_int,
    sift_unnest_semi, sift_unnest_weights,
};
use sift_pg_agg_plan::plan::unnest::rules::{
    SiftRsCellsMonthKeyOkArgs, sift_agg_table_elem_type, sift_rs_cells_month_key_ok, sift_rs_table_elems_seed_kind,
    sift_rs_two_i64_exact_f64,
};
use sift_plan_ir::agg2_time_bounds::{
    BT_EQUAL, BT_GREATER_EQUAL, DATEOID, ExtractYearPlan, TIMESTAMPOID, extract_year_plan, init_op_interval,
    parse_year_f64, parse_year_numeric_str, peel_cast_ts_to_date, peel_shift_date, peel_shift_ts, trunc_margin_hi,
    trunc_unit_step,
};
use sift_planner::agg2::series_advance;
use sift_planner::agg2::series_bounds;
use sift_planner::agg2::star_closed_period_range;
use sift_planner::agg2::star_coalesce_ranges;
use sift_planner::agg2::unnest_float_to_int;
use sift_scope_plan::agg2_keys::{
    keymap_column_refusal, keymap_same_kind, keymap_type, member_hash_bytes, scope_word_type,
};

#[test]
fn unnest_core_expand_weights_semi_codes_and_float_int() {
    let offsets = [0u32, 2, 2, 5];
    let lengths = [2u32, 0, 3];
    let lay = CSiftArrayLayout {
        n_parents: 3,
        n_elems: 5,
        block_elem_off: ptr::null(),
        lengths: lengths.as_ptr(),
        offsets: offsets.as_ptr(),
    };
    let parent_mask = [0b111u64];
    let elem_mask = [0b10101u64]; // elems 0, 2, 4 pass
    let doc_valid = [0b111u64];
    let inp = CSiftUnnestIn {
        lay: &lay,
        parent_mask: parent_mask.as_ptr(),
        elem_mask: elem_mask.as_ptr(),
        poison: ptr::null(),
        doc_valid: doc_valid.as_ptr(),
        left: true,
    };

    let mut cur = CSiftUnnestCursor { parent: 0, elem: 0, in_parent: false, emitted: false };
    let mut pidx = [0u32; 8];
    let mut eidx = [0u32; 8];
    let mut fb = [0u64; 1];
    // SAFETY: valid buffers covering all 3 parents and 5 elements.
    let n = unsafe { sift_unnest_expand(&inp, &mut cur, pidx.as_mut_ptr(), eidx.as_mut_ptr(), 8, fb.as_mut_ptr()) };
    // Parent 0 -> elem 0; Parent 1 -> empty -> left NULL (u32::MAX); Parent 2 -> elems 2, 4.
    assert_eq!(n, 4);
    assert_eq!(&pidx[..4], &[0, 1, 2, 2]);
    assert_eq!(&eidx[..4], &[0, u32::MAX, 2, 4]);
    // SAFETY: valid pointers.
    assert!(unsafe { sift_unnest_done(&inp, &cur) });

    let mut weights = [0u32; 3];
    // SAFETY: valid buffers.
    let total = unsafe { sift_unnest_weights(&inp, weights.as_mut_ptr(), fb.as_mut_ptr()) };
    assert_eq!(total, 4);
    assert_eq!(weights, [1, 1, 2]);

    let mut em_out = [0u64; 1];
    let (mut lo, mut hi) = (0u32, 0u32);
    // SAFETY: valid buffers.
    let em_cnt = unsafe { sift_unnest_elem_mask(&inp, em_out.as_mut_ptr(), &mut lo, &mut hi) };
    assert_eq!((lo, hi, em_cnt, em_out[0]), (0, 5, 3, 0b10101));
    // SAFETY: valid pointer.
    assert_eq!(unsafe { sift_unnest_count_bits(em_out.as_ptr(), 1, 5) }, 2);

    let mut hit_out = [0u64; 1];
    // SAFETY: valid buffers.
    let semi_n = unsafe { sift_unnest_semi(&inp, hit_out.as_mut_ptr(), fb.as_mut_ptr()) };
    assert_eq!((semi_n, hit_out[0]), (2, 0b101));

    let (mut t_out, mut k_out) = ([0u64; 1], [0u64; 1]);
    // SAFETY: valid buffers.
    unsafe {
        sift_unnest_any(
            &lay,
            elem_mask.as_ptr(),
            parent_mask.as_ptr(),
            doc_valid.as_ptr(),
            t_out.as_mut_ptr(),
            k_out.as_mut_ptr(),
        );
    }
    assert_eq!((t_out[0], k_out[0]), (0b101, 0b111));

    let code0 = [0u32, 1, 0, 1, 0];
    let mut cells = [0u64; 3];
    // SAFETY: valid buffers.
    unsafe {
        sift_unnest_count_codes(SiftUnnestCountCodesArgs {
            code0: code0.as_ptr(),
            valid0: ptr::null(),
            code1: ptr::null(),
            valid1: ptr::null(),
            ncodes1: 0,
            sel: em_out.as_ptr(),
            lo: 0,
            hi: 5,
            cells: cells.as_mut_ptr(),
        });
    }
    assert_eq!(cells, [0, 3, 0]);

    let mut iv = 0i64;
    // SAFETY: `iv` is writable.
    assert!(unsafe { sift_unnest_float_int(32, -42.0, &mut iv) });
    assert_eq!(iv, -42);
    // SAFETY: `iv` is writable.
    assert!(!unsafe { sift_unnest_float_int(32, 1.5, &mut iv) });
    assert_eq!(unnest_float_to_int(16, 32767.0), Some(32767));
    assert_eq!(unnest_float_to_int(16, 32768.0), None);
}

#[test]
fn series_matching() {
    let mut lo_vals = [1i32, 10, 5];
    let mut hi_vals = [3i32, 8, 5];
    // SAFETY: `lo_vals` and `hi_vals` outlive `lo_v` and `hi_v` and cover 3 `i32` lanes.
    let (lo_v, hi_v) = unsafe {
        let lo_v = CSiftVec::from_parts(CSiftVecParts {
            data: lo_vals.as_mut_ptr().cast(),
            valid: ptr::null_mut(),
            sel: ptr::null_mut(),
            len: 3,
            all_valid: true,
            dense: true,
            r#type: SVEC_I32,
            scale: 0,
            dict: ptr::null(),
            nan: ptr::null(),
            typid: 23,
            typlen: 4,
            typbyval: true,
        })
        .unwrap();
        let hi_v = CSiftVec::from_parts(CSiftVecParts { data: hi_vals.as_mut_ptr().cast(), ..lo_v.parts() }).unwrap();
        (lo_v, hi_v)
    };
    let active = [0b111u64];
    let mut sin = sift_series_in(23, 1, true);
    sin.lo = &lo_v;
    sin.hi = &hi_v;
    sin.active = active.as_ptr();
    sin.n = 3;
    let mut cur = CSiftSeriesCursor { row: 0, next: 0, hi: 0, open: false };
    let mut rows = [0u32; 8];
    let mut vals = [0i64; 8];
    let mut valid = [0u64; 1];
    // SAFETY: valid buffers.
    let k = unsafe { sift_series_expand(&sin, &mut cur, rows.as_mut_ptr(), vals.as_mut_ptr(), valid.as_mut_ptr(), 8) };
    assert_eq!(k, 5);
    assert_eq!(&rows[..5], &[0, 0, 0, 1, 2]);
    assert_eq!(&vals[..5], &[1, 2, 3, 0, 5]);
    assert_eq!(valid[0] & 0b11111, 0b10111);
    assert_eq!(series_bounds(true), (i64::from(i32::MIN), i64::from(i32::MAX)));
    assert_eq!(series_advance(1, -10, 10, 10), None);
    let _ = SVEC_I64;
}

#[test]
fn star_ranges_par_dsm_scope_keys_time_bounds_and_unnest_rules() {
    let mut cr = [
        CSiftStarRange { lo: 1, hi: 2 },
        CSiftStarRange { lo: 4, hi: 5 },
        CSiftStarRange { lo: 100, hi: 105 },
        CSiftStarRange { lo: 107, hi: 110 },
    ];
    // SAFETY: `cr` has 4 elements.
    let nr = unsafe { sift_star_coalesce_ranges(cr.as_mut_ptr(), 4, 2) };
    assert_eq!(nr, 2);
    assert_eq!((cr[0].lo, cr[0].hi, cr[1].lo, cr[1].hi), (1, 5, 100, 110));
    let mut pr = [(1, 2), (5, 6), (20, 21)];
    assert_eq!(star_coalesce_ranges(&mut pr, 2), 2);
    assert_eq!(star_closed_period_range(10, 20, false, false), Some((11, 19)));
    assert_eq!(sift_star_int_width(16), 1);
    assert_eq!(sift_star_int_width(21), 2);
    assert_eq!(sift_star_int_width(23), 4);
    assert_eq!(sift_star_int_width(20), 8);
    let (mut plo, mut phi) = (0i64, 0i64);
    assert!(sift_rs_star_norm_period(SiftRsStarNormPeriodArgs {
        lo_inf: false,
        lo_inc: false,
        lo_val: 10,
        hi_inf: false,
        hi_inc: true,
        hi_val: 12,
        lo_out: &mut plo,
        hi_out: &mut phi
    }));
    assert_eq!((plo, phi), (11, 12));

    // Join par DSM buffer append & replay
    assert_eq!(sift_rs_jpar_worker_budget(1024 * 1024, 4), 256 * 1024);
    assert!(sift_rs_jpar_buf_cap(4096, 1024 * 1024, 2) >= 64 * 1024);
    let mut dsm_buf = [0u8; 256];
    let (mut used, mut cnt) = (0u64, 0u64);
    let key = b"k1";
    let pay = b"payload";
    assert!(sift_rs_jpar_buf_append(&mut dsm_buf, &mut used, &mut cnt, key, false, pay));
    assert_eq!(cnt, 1);
    let mut off = 0u64;
    let (ks, kn, ps) = sift_rs_jpar_next_rec(&dsm_buf[..used as usize], &mut off).unwrap();
    assert_eq!((ks.len() as u32, ps.len() as u32, kn, off), (2, 7, false, used));

    // Scope keys
    assert!(keymap_type(25) && sift_keymap_type(2950));
    assert!(keymap_same_kind(25, 1043) && keymap_same_kind(21, 20));
    assert!(scope_word_type(1082) && sift_scope_word_type(1184));
    assert!(keymap_column_refusal(1042, false, false, false).is_some());
    assert!(!sift_rs_keymap_column_refusal(1042, false, false, false).is_null());
    assert_eq!(member_hash_bytes(b"abc", 0), member_hash_bytes(b"abc", 0));
    // SAFETY: valid slice pointer.
    let mh = unsafe { sift_member_hash_bytes(b"abc".as_ptr().cast::<c_char>(), 3) };
    assert_eq!(mh, member_hash_bytes(b"abc", 0));

    // Time bounds
    assert_eq!(parse_year_f64(2024.5), Some((2024, true)));
    assert_eq!(parse_year_numeric_str("-2024.5"), Some((-2025, true)));
    assert_eq!(
        extract_year_plan(DATEOID, BT_EQUAL, 2024, false),
        Some(ExtractYearPlan::Bounds { has_lo: true, ylo: 2024, has_hi: true, yhi: 2025 })
    );
    let Some(step) = trunc_unit_step("Month") else {
        panic!("expected Month step");
    };
    assert_eq!((step.month, step.day, step.time), (1, 0, 0));
    assert!(trunc_margin_hi(false, 1, 0, 0) > 0);
    let Some(mut ti) = init_op_interval(TIMESTAMPOID, BT_GREATER_EQUAL, 86_400_000_000) else {
        panic!("expected interval");
    };
    peel_cast_ts_to_date(&mut ti);
    assert_eq!((ti.typ, ti.lo), (DATEOID, 1));
    assert!(peel_shift_date(&mut ti, 2, false));
    assert_eq!(ti.lo, -1);
    let Some(mut t2) = init_op_interval(TIMESTAMPOID, BT_EQUAL, 100) else {
        panic!("expected interval");
    };
    assert!(peel_shift_ts(&mut t2, 0, 0, 10, false));
    assert_eq!((t2.lo, t2.hi), (90, 91));

    let (mut yv, mut yf) = (0i64, false);
    // SAFETY: valid C string and out pointers.
    assert!(unsafe { sift_rs_tb_parse_year_numeric(c"2025.00".as_ptr(), &mut yv, &mut yf) });
    assert_eq!((yv, yf), (2025, false));
    let (mut mo, mut dy, mut tm, mut mlo) = (0i32, 0i32, 0i64, 0i64);
    // SAFETY: valid C string and out pointers.
    assert!(unsafe { sift_rs_tb_trunc_unit(c"quarter".as_ptr(), &mut mo, &mut dy, &mut tm, &mut mlo) });
    assert_eq!(mo, 3);
    let tb = CSiftTimeBound {
        attno: 1,
        vartype: DATEOID,
        empty: false,
        has_lo: true,
        has_hi: false,
        lo: 0,
        hi: 0,
        exact: true,
        tz_dependent: false,
        may_raise: true,
        safe_allow_inf: true,
        safe_lo: -100,
        safe_hi: 100,
    };
    // SAFETY: valid pointer.
    assert!(sift_agg_time_bound_zone_safe(&tb, -50, 50));
    // SAFETY: valid pointer.
    assert!(!sift_agg_time_bound_zone_safe(&tb, -200, 50));

    // Unnest rules
    assert!(sift_agg_table_elem_type(25) && !sift_agg_table_elem_type(1700));
    let mut d = 0.0f64;
    // SAFETY: writable pointer.
    assert!(unsafe { sift_rs_two_i64_exact_f64(1_000_000, &mut d) });
    assert_eq!(d, 1_000_000.0);
    // SAFETY: writable pointer.
    assert!(!unsafe { sift_rs_two_i64_exact_f64(i64::MAX, &mut d) });
    assert!(sift_rs_cells_month_key_ok(SiftRsCellsMonthKeyOkArgs {
        derive: 0,
        src: 0,
        attno: 1,
        scale: 0,
        jleaf: 0,
        jtype: false,
        jsonb_cast: false,
        jmember: false,
        jint: false,
        typid: DATEOID,
        has_bin: true,
        bin_status_ok: true,
        bin_origin: 0,
        stride_ok: true
    }));
    assert_eq!(sift_rs_table_elems_seed_kind(7, false, true), 5);
}

#[test]
fn lazy_shared_inline_key_borrows_the_input_view() {
    use sift_pg_agg_plan::plan::abi::star::{CSiftStarRow, SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_STR};
    use sift_pg_agg_plan::plan::star::lazy_probe::{
        CItemPointerData, CLazyProbeView, CLazySharedEnt, sift_rs_lazy_shared_finish_row,
    };
    use sift_pg_base::zero::FromZeros;
    let mut view: CLazyProbeView = FromZeros::new_zeroed();
    let mut arena = ptr::null_mut();
    view.sh_arena = &mut arena;
    view.nkeys = 1;
    view.key_cls[0] = SSC_STR as u8;
    let entry = CLazySharedEnt {
        hash: 0,
        used: true,
        found: true,
        tid: CItemPointerData::INVALID,
        pay_valid: 0,
        _pad0: 0,
        key: Default::default(),
        pay_null: [false; SIFT_STAR_MAX_PAY],
        pay_i: [0; SIFT_STAR_MAX_PAY],
        pay_off: [0; SIFT_STAR_MAX_PAY],
        pay_len: [0; SIFT_STAR_MAX_PAY],
    };
    let mut row: CSiftStarRow = FromZeros::new_zeroed();
    let keys = [sift_pg_agg_exec::abi::vec::make_strview(b"abc"); SIFT_STAR_MAX_KEYS];
    let ints = [0i64; SIFT_STAR_MAX_KEYS];
    unsafe {
        sift_rs_lazy_shared_finish_row(&view, &entry, ints.as_ptr(), keys.as_ptr(), 0, &mut row);
        assert_eq!(row.key_p[0], keys[0].as_ptr().cast());
    }
}

#[test]
fn star_match_masks_preserve_inactive_rows_and_padding() {
    use sift_pg_agg_plan::plan::abi::star::{SAGG_J_ANTI_EQUI, SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI};
    use sift_pg_agg_plan::plan::star::probe::sift_star_apply;
    let rows: [u32; 130] = core::array::from_fn(|r| (r % 3) as u32);
    for n in 0..=rows.len() {
        for mode in [SAGG_J_INNER_EQUI, SAGG_J_ANTI_EQUI, SAGG_J_LEFT_EQUI] {
            let mut mask = [0xabcdef0123456789u64; 3];
            let mut expected = mask;
            for (i, &row) in rows[..n].iter().enumerate() {
                if (mode == SAGG_J_INNER_EQUI && row == 0) || (mode == SAGG_J_ANTI_EQUI && row != 0) {
                    expected[i / 64] &= !(1 << (i % 64));
                }
            }
            sift_star_apply(mode, &rows[..n], &mut mask);
            assert_eq!(mask, expected);
        }
    }
}
