#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::SiftStatus;
use sift_shred::{
    LikeNeedle, LikePattern, LikeShape, LikeVerdict, fold_ascii, has_high_byte, parse_like_shape,
};

#[test]
fn like_fast_paths_escapes_and_utf8_underscore() {
    assert_eq!(
        LikePattern::compile_like("exact").unwrap().shape(),
        LikeShape::Equal
    );
    assert_eq!(
        LikePattern::compile_like("pre%").unwrap().shape(),
        LikeShape::Prefix
    );
    assert_eq!(
        LikePattern::compile_like("%suf").unwrap().shape(),
        LikeShape::Suffix
    );
    assert_eq!(
        LikePattern::compile_like("%mid%").unwrap().shape(),
        LikeShape::Contains
    );
    assert_eq!(
        LikePattern::compile_like("%%mid%%").unwrap().shape(),
        LikeShape::Contains
    );
    assert_eq!(
        LikePattern::compile_like("pre%suf").unwrap().shape(),
        LikeShape::Other
    );

    let p_all = LikePattern::compile_like("%%%").unwrap();
    assert!(p_all.matches(""));
    assert!(p_all.matches("anything 🦀"));

    let p_exact = LikePattern::compile_like("Hello").unwrap();
    assert!(p_exact.matches("Hello"));
    assert!(!p_exact.matches("hello"));
    assert!(!p_exact.matches("Hello!"));

    let p_pre = LikePattern::compile_like("Row_1%").unwrap();
    assert!(p_pre.matches("RowA123"));
    assert!(p_pre.matches("Row_1"));
    assert!(!p_pre.matches("Row123"));

    let p_pre_esc = LikePattern::compile_like(r"Row\_1%").unwrap();
    assert_eq!(p_pre_esc.shape(), LikeShape::Prefix);
    assert!(p_pre_esc.matches("Row_123"));
    assert!(!p_pre_esc.matches("RowA123"));

    let p_ps = LikePattern::compile_like("foo%bar").unwrap();
    assert!(p_ps.matches("foobar"));
    assert!(p_ps.matches("foo_middle_bar"));
    assert!(!p_ps.matches("fooba"));

    let p_bang = LikePattern::compile("100!% !_done!!", false, Some('!')).unwrap();
    assert!(p_bang.matches("100% _done!"));
    assert!(!p_bang.matches("1000 _done!"));
    assert!(!p_bang.matches("100% Xdone!"));

    let p_noesc = LikePattern::compile(r"a\b%", false, None).unwrap();
    assert!(p_noesc.matches(r"a\bcde"));
    assert!(!p_noesc.matches("abcde"));

    assert_eq!(
        LikePattern::compile(r"abc\", false, Some('\\'))
            .unwrap_err()
            .status(),
        SiftStatus::ErrInvalidParam
    );

    let p_one = LikePattern::compile_like("_").unwrap();
    assert!(p_one.matches("a"));
    assert!(p_one.matches("é"));
    assert!(p_one.matches("中"));
    assert!(p_one.matches("🦀"));
    assert!(!p_one.matches(""));
    assert!(!p_one.matches("ab"));
    assert!(!p_one.matches("éé"));

    let p_three = LikePattern::compile_like("___").unwrap();
    assert!(p_three.matches("é中🦀"));
    assert!(!p_three.matches("é中"));
    assert!(!p_three.matches("é中🦀!"));

    let p_utf8_mix = LikePattern::compile_like("%é_").unwrap();
    assert!(p_utf8_mix.matches("café🦀"));
    assert!(p_utf8_mix.matches("é中"));
    assert!(!p_utf8_mix.matches("café"));
    assert!(!p_utf8_mix.matches("caféab"));
}

#[test]
fn ilike_ascii_unicode_and_verdict_parity() {
    let p_alpha = LikePattern::compile_ilike("%alpha%").unwrap();
    assert!(p_alpha.matches("Row_1_ALPHA_xyz"));
    assert!(p_alpha.matches("row_2_Alpha_xyz"));
    assert!(!p_alpha.matches("Row_3_BETA_xyz"));
    assert_eq!(p_alpha.test_bytes(b"Row_1_ALPHA"), LikeVerdict::Yes);
    assert_eq!(p_alpha.test_bytes("CAFÉ".as_bytes()), LikeVerdict::No);

    let p_ik = LikePattern::compile_ilike("%ik%").unwrap();
    assert!(p_ik.matches("İK"));
    assert!(p_ik.matches("xİx_ik"));
    assert_eq!(p_ik.test_bytes("İK".as_bytes()), LikeVerdict::Maybe);
    assert_eq!(p_ik.test_bytes(b"IK"), LikeVerdict::Yes);
    assert_eq!(p_ik.test_bytes(b"abc"), LikeVerdict::No);

    let p_kelvin = LikePattern::compile_ilike("%kelvin%").unwrap();
    assert!(p_kelvin.matches("\u{212A}elvin"));
    assert_eq!(
        p_kelvin.test_bytes("\u{212A}elvin".as_bytes()),
        LikeVerdict::Maybe
    );

    let p_cafe = LikePattern::compile_ilike("%café%").unwrap();
    assert!(p_cafe.matches("CAFÉ naïve"));
    assert!(p_cafe.matches("cafÉ"));
    assert!(!p_cafe.matches("cafe"));

    let p_cyr = LikePattern::compile_ilike("клю_").unwrap();
    assert!(p_cyr.matches("КЛЮЧ"));
    assert!(p_cyr.matches("Ключ"));
    assert!(!p_cyr.matches("КЛЮЧИ"));
}

#[test]
fn like_needle_twoway_adversarial_and_dict_scan() {
    let mut hay = vec![b'a'; 6000];
    hay.push(b'b');
    let mut needle_bytes = vec![b'a'; 64];
    needle_bytes.push(b'b');

    let nd = LikeNeedle::new(&needle_bytes, false);
    assert_eq!(nd.find(&hay), Some(6000 - 64));
    assert_eq!(nd.find_twoway(&hay), Some(6000 - 64));

    let nd_per = LikeNeedle::new(b"ABABABAC", true);
    let hay_per = b"xxababababababaczz";
    assert_eq!(nd_per.find(hay_per), Some(8));
    assert_eq!(nd_per.find_twoway(hay_per), Some(8));

    let entries: &[&[u8]] = &[b"foo", b"bar", b"xOOBAy", "xİKz".as_bytes(), b"none"];
    let mut offsets = vec![0u32];
    let mut blob = Vec::new();
    for e in entries {
        blob.extend_from_slice(e);
        offsets.push(blob.len() as u32);
    }
    let nd_ooba = LikeNeedle::new(b"ooba", true);
    let mut m_bits = [0u64; 1];
    let mut maybe_bits = [0u64; 1];
    let nfound = nd_ooba.scan_dict(&offsets, &blob, &mut m_bits, Some(&mut maybe_bits));
    assert_eq!(nfound, 1);
    assert_eq!(m_bits[0], 1u64 << 2);
    assert_eq!(maybe_bits[0], 0);

    let nd_ik = LikeNeedle::new(b"ik", true);
    let nfound_ik = nd_ik.scan_dict(&offsets, &blob, &mut m_bits, Some(&mut maybe_bits));
    assert_eq!(nfound_ik, 1);
    assert_eq!(m_bits[0], 0);
    assert_eq!(maybe_bits[0], 1u64 << 3);

    assert!(!has_high_byte(b"pure ascii 1234567890!@#"));
    assert!(has_high_byte("ascii then é".as_bytes()));
    let mut dst = vec![0u8; 20];
    assert!(!fold_ascii(b"Hello World 01234567", &mut dst));
    assert_eq!(&dst, b"hello world 01234567");

    let (shape, lit) = parse_like_shape(br"%%foo\_bar%%", Some(b'\\'));
    assert_eq!(shape, LikeShape::Contains);
    assert_eq!(lit, b"foo_bar");
    let (shape2, lit2) = parse_like_shape(br"a%longest_piece%b", Some(b'\\'));
    assert_eq!(shape2, LikeShape::Other);
    assert_eq!(lit2, b"longest");
}
