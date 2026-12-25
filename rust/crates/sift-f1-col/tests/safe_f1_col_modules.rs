use sift_f1_col::f1_c_logic::{
    MeasColsMut, MeasColsRef, RollupDimRef, float_net, hist_subtract_groups, merge_slice_room,
    par_participants, rollup_cap_hits, rollup_find_finish, rollup_find_pop, rollup_is_done,
    rollup_subtract_tuples, spool_dict_cap, spool_layer_gain_ok, spool_plan_chunk_rows,
};
use sift_f1_col::maint::DvMove;
use sift_f1_col::maint_pick::{
    SettledCut, SettledState, cheapest_window_start, dir_stamp_step, dv_rekey_lookup,
    relocated_moves_from_recut, share_superblock, span_cover, spans_apart,
};
use sift_f1_col::wide_codec::{
    NumImgDigits, SIFT_W128_ABOVE, SIFT_W128_BAD, SIFT_W128_INEXACT, decimal_to_w128,
    numimg_digits, numimg_from_text, numimg_to_text, numimg_valid, w128_to_decimal,
};

#[test]
fn maint_pick_settled_spans_window_cover_and_dv_rekey() {
    let mut st = SettledState::new();
    let cut1 = SettledCut {
        part_kb: 64,
        work_mem_kb: 4096,
        segment_kb: 0,
    };
    st.settle(10, cut1, [1, 2, 3]);
    assert!(st.is_settled(10, cut1, [1, 3].into_iter()));
    assert!(!st.is_settled(10, cut1, [1, 4].into_iter()));
    assert!(!st.is_settled(11, cut1, [1].into_iter()));

    assert!(share_superblock(&[(0, 5), (10, 12)], &[(4, 6)], 1));
    assert!(!share_superblock(&[(0, 5)], &[(5, 10)], 1));
    assert!(spans_apart(vec![(0, 2, 0), (2, 5, 1), (6, 9, 2)], 1));
    assert!(!spans_apart(vec![(0, 5, 0), (2, 6, 1)], 2));

    assert_eq!(cheapest_window_start(&[100, 10, 20, 30, 500], 3), 1);
    let mut intervals = [(10i64, 20i64), (15, 25), (30, 32)];
    assert_eq!(span_cover(&mut intervals), 19.0);

    let moves = relocated_moves_from_recut(7, 9, 0b1010);
    assert_eq!(
        moves[0],
        DvMove {
            gen_old: 7,
            unit_old: 0,
            nunits: 1,
            gen_new: 9,
            unit_new: 0
        }
    );
    assert_eq!(dv_rekey_lookup(&moves, 7, 0), Some((9, 0)));
    assert_eq!(dv_rekey_lookup(&moves, 7, 1), None);
    assert_eq!(dv_rekey_lookup(&moves, 7, 2), Some((9, 2)));
    assert_ne!(
        dir_stamp_step(1, 2, 55, false),
        dir_stamp_step(1, 2, 55, true)
    );
}

#[test]
fn f1_c_logic_build_spool_pagg_and_rollup() {
    assert_eq!(par_participants(300_000.0, 3, true, 8), 1);
    assert!(par_participants(10_000_000.0, 13, false, 8) >= 2);
    assert!(merge_slice_room(&[10_000, 20_000], 4096, 2, 100) >= 2);

    assert_eq!(spool_dict_cap(2, 128 << 10), 5461);
    let (rows, fits) = spool_plan_chunk_rows(1 << 20, 4096, 16384, 64.0, 512, 16384);
    assert!(fits && (512..=16384).contains(&rows));
    assert!(spool_layer_gain_ok(1000, 750, 20));
    assert!(!spool_layer_gain_ok(1000, 850, 20));

    assert_eq!(float_net(100.0, 20.0, 5), Some(80.0));
    assert_eq!(float_net(100.0, 99.9, 5), None);
    assert_eq!(float_net(100.0, 100.0, 0), Some(0.0));

    let mut h_count = [10u32, 20];
    let mut h_nn = [10u32, 20];
    let mut h_sum = [100i128, 200];
    let mut h_meas = [MeasColsMut {
        nn: &mut h_nn,
        sum: Some(&mut h_sum),
        sumf: None,
    }];
    let x_meas = [MeasColsRef {
        nn: &[3u32],
        sum: Some(&[30i128]),
        sumf: None,
    }];
    let bad = hist_subtract_groups(
        &[1, 2],
        false,
        &mut h_count,
        &[5],
        &mut h_meas,
        &[2],
        false,
        &[3],
        &[5],
        &x_meas,
    )
    .unwrap();
    assert_eq!(bad, vec![false]);
    assert_eq!(h_count, [10, 17]);
    assert_eq!(h_sum, [100, 170]);

    let mut r_count = [5u32, 8];
    let mut r_nn = [5u32, 8];
    let mut r_sum = [50i128, 80];
    let mut r_meas = [MeasColsMut {
        nn: &mut r_nn,
        sum: Some(&mut r_sum),
        sumf: None,
    }];
    let r_dims = [RollupDimRef {
        keys: &[10, 20],
        isnull: None,
    }];
    let x_dims = [RollupDimRef {
        keys: &[20],
        isnull: None,
    }];
    let bad_r = rollup_subtract_tuples(
        &[1],
        &r_dims,
        &mut r_count,
        &[5],
        &mut r_meas,
        &[1],
        &x_dims,
        &[3],
        &[5],
        &x_meas,
    )
    .unwrap();
    assert_eq!(bad_r, vec![false]);
    assert_eq!(r_count, [5, 5]);
    assert_eq!(r_sum, [50, 50]);

    assert!(rollup_cap_hits(1, 10));
    assert!(!rollup_cap_hits(1, 11));
    assert!(rollup_is_done(&[(1, 5, 99)], 1, 5, 99));
    assert_eq!(
        rollup_find_pop(&[(1, 10, true), (1, 11, false)], 1, 0),
        Some(1)
    );
    assert_eq!(rollup_find_finish(&[(1, 10, 7)], 1, 10, 7), Some(0));
}

#[test]
fn wide_codec_decimal_and_numimg_order_roundtrip() {
    let v = decimal_to_w128(b"-123.45", 2).unwrap();
    assert_eq!(v, -12345);
    let mut txt = [0u8; 48];
    let n = w128_to_decimal(v, 2, &mut txt);
    assert_eq!(&txt[..n], b"-123.45");
    assert_eq!(decimal_to_w128(b"1.234", 2), Err(SIFT_W128_INEXACT));
    assert_eq!(decimal_to_w128(b"abc", 2), Err(SIFT_W128_BAD));
    assert_eq!(
        decimal_to_w128(b"9999999999999999999999999999999999999999", 0),
        Err(SIFT_W128_ABOVE)
    );

    let ordered_inputs: &[&[u8]] = &[
        b"-Infinity",
        b"-100.5",
        b"-1.25",
        b"0.00",
        b"0.5",
        b"12.34",
        b"1000",
        b"Infinity",
        b"NaN",
    ];
    let mut imgs = Vec::new();
    for &inp in ordered_inputs {
        let (img, ds) = numimg_from_text(inp).unwrap();
        assert!(numimg_valid(&img));
        let mut out = [0u8; 64];
        let len = numimg_to_text(&img, ds, &mut out) as usize;
        assert_eq!(&out[..len], inp);
        imgs.push(img);
    }
    for w in imgs.windows(2) {
        assert!(w[0] < w[1], "order violated: {:?} vs {:?}", w[0], w[1]);
    }
    let (img, _) = numimg_from_text(b"-12.34").unwrap();
    let mut dig = [0u8; 16];
    assert_eq!(
        numimg_digits(&img, &mut dig),
        NumImgDigits::Finite {
            neg: true,
            exp10: 2,
            nd: 4
        }
    );
    assert_eq!(&dig[..4], &[1, 2, 3, 4]);
}

#[test]
fn choices_logic_paths_notice_and_caps_formatting() {
    use sift_f1_col::choices_logic::{
        CHOICE_ADVICE, CHOICE_AUTO, ChoiceSummaryItem, after_auto, choice_kind_bit,
        filter_point_tid_list, format_choices_notice, format_col_caps, select_order_minor,
        short_choice_value, split_auto_paths,
    };

    assert_eq!(choice_kind_bit("auto"), CHOICE_AUTO);
    assert_eq!(choice_kind_bit("advice"), CHOICE_ADVICE);
    assert_eq!(after_auto("auto: a, b"), Some("a, b"));
    assert_eq!(after_auto("manual"), None);
    assert_eq!(short_choice_value("short"), "short");

    let (js, ar) = split_auto_paths("tags[] text, +meta.id int4, items[] int8");
    assert_eq!(js, "meta.id int4");
    assert_eq!(ar, "tags, items");
    assert_eq!(
        filter_point_tid_list(" id, user_id, sku", Some("id")),
        "user_id, sku"
    );
    assert_eq!(select_order_minor(true, false, false, false), 44);
    assert_eq!(select_order_minor(false, true, false, false), 42);
    assert_eq!(select_order_minor(false, false, false, true), 40);

    let items = [
        ChoiceSummaryItem {
            kind_bit: CHOICE_AUTO,
            choice: "key_order",
            value: "ts, id",
        },
        ChoiceSummaryItem {
            kind_bit: CHOICE_ADVICE,
            choice: "hot_updates",
            value: "updated_at",
        },
    ];
    let (head, detail) = format_choices_notice("idx", &items).unwrap();
    assert!(head.contains("1 automatic choice") && head.contains("1 advice"));
    assert!(detail.contains("advice: hot_updates = updated_at"));
    assert!(detail.contains("key_order = ts, id"));

    let caps = format_col_caps(
        10,
        10,
        10,
        10,
        true,
        false,
        &["cat"],
        &[8],
        &["k1"],
        &[false],
        &[2],
        &[0],
        &[0],
        &["a, b"],
        &[true],
        &[9],
    );
    assert_eq!(caps.len(), 3);
    assert_eq!(caps[0], ("cube-dim-no-histogram", "cat".to_owned()));
    assert_eq!(caps[1], ("keys-bloom-filter", "k1".to_owned()));
    assert_eq!(caps[2], ("rollup-not-written", "a, b".to_owned()));
}
