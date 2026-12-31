use sift_f1_col::wide_codec::{
    NumImgDigits, SIFT_W128_ABOVE, SIFT_W128_BAD, SIFT_W128_INEXACT, decimal_to_w128, numimg_digits, numimg_from_text,
    numimg_to_text, numimg_valid, w128_to_decimal,
};

#[test]
fn wide_codec_decimal_and_numimg_order_roundtrip() {
    let v = decimal_to_w128(b"-123.45", 2).unwrap();
    assert_eq!(v, -12345);
    let mut txt = [0u8; 48];
    let n = w128_to_decimal(v, 2, &mut txt);
    assert_eq!(&txt[..n], b"-123.45");
    assert_eq!(decimal_to_w128(b"1.234", 2), Err(SIFT_W128_INEXACT));
    assert_eq!(decimal_to_w128(b"abc", 2), Err(SIFT_W128_BAD));
    assert_eq!(decimal_to_w128(b"9999999999999999999999999999999999999999", 0), Err(SIFT_W128_ABOVE));

    let ordered_inputs: &[&[u8]] =
        &[b"-Infinity", b"-100.5", b"-1.25", b"0.00", b"0.5", b"12.34", b"1000", b"Infinity", b"NaN"];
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
    assert_eq!(numimg_digits(&img, &mut dig), NumImgDigits::Finite { neg: true, exp10: 2, nd: 4 });
    assert_eq!(&dig[..4], &[1, 2, 3, 4]);
}

#[test]
fn numimg_digits_rejects_special_and_truncated_images() {
    let mut dig = [0u8; 16];

    for special in [b"NaN".as_slice(), b"Infinity".as_slice(), b"-Infinity".as_slice()] {
        let (img, _) = numimg_from_text(special).unwrap();
        assert_eq!(numimg_digits(&img, &mut dig), NumImgDigits::InvalidOrSpecial);
        let mut with_extra = img.clone();
        with_extra.push(0);
        assert_eq!(numimg_digits(&with_extra, &mut dig), NumImgDigits::InvalidOrSpecial);
    }

    let (zero, _) = numimg_from_text(b"0.00").unwrap();
    assert_eq!(numimg_digits(&zero, &mut dig), NumImgDigits::Zero);
    assert_eq!(numimg_digits(&[zero[0], 0], &mut dig), NumImgDigits::InvalidOrSpecial);

    assert_eq!(numimg_digits(&[], &mut dig), NumImgDigits::InvalidOrSpecial);
    let (pos, _) = numimg_from_text(b"12.34").unwrap();
    for len in 0..5 {
        assert_eq!(numimg_digits(&pos[..len], &mut dig), NumImgDigits::InvalidOrSpecial, "pos len={len}");
    }
    let (neg, _) = numimg_from_text(b"-12.34").unwrap();
    for len in 0..neg.len() {
        assert_eq!(numimg_digits(&neg[..len], &mut dig), NumImgDigits::InvalidOrSpecial, "neg len={len}");
    }
    for img in [&pos, &neg] {
        let mut short = [0u8; 2];
        assert_eq!(numimg_digits(img, &mut short), NumImgDigits::InvalidOrSpecial);
    }
}

#[test]
fn choices_logic_paths_notice_and_caps_formatting() {
    use sift_f1_col::choices_logic::{
        CHOICE_ADVICE, CHOICE_AUTO, ChoiceSummaryItem, after_auto, choice_kind_bit, filter_point_tid_list,
        format_choices_notice, format_col_caps, select_order_minor, short_choice_value, split_auto_paths,
    };

    assert_eq!(choice_kind_bit("auto"), CHOICE_AUTO);
    assert_eq!(choice_kind_bit("advice"), CHOICE_ADVICE);
    assert_eq!(after_auto("auto: a, b"), Some("a, b"));
    assert_eq!(after_auto("manual"), None);
    assert_eq!(short_choice_value("short"), "short");

    let (js, ar) = split_auto_paths("tags[] text, +meta.id int4, items[] int8");
    assert_eq!(js, "meta.id int4");
    assert_eq!(ar, "tags, items");
    assert_eq!(filter_point_tid_list(" id, user_id, sku", Some("id")), "user_id, sku");
    assert_eq!(select_order_minor(true, false, false, false), 44);
    assert_eq!(select_order_minor(false, true, false, false), 42);
    assert_eq!(select_order_minor(false, false, false, true), 40);

    let items = [
        ChoiceSummaryItem { kind_bit: CHOICE_AUTO, choice: "key_order", value: "ts, id" },
        ChoiceSummaryItem { kind_bit: CHOICE_ADVICE, choice: "hot_updates", value: "updated_at" },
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
