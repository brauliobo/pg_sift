use sift_codec::fsst::{FSST_ESCAPE, FsstTable};
use sift_codec::fsst_c_table::{
    SiftFsst, index_table, load_le_bytes, longest_code, set_symbol, write_rust_table_to_c,
};

#[test]
fn fsst_c_table_longest_match_and_fallback() {
    let mut t = SiftFsst {
        nsym: 3,
        ..SiftFsst::default()
    };
    set_symbol(&mut t, 0, b"a");
    set_symbol(&mut t, 1, b"ab");
    set_symbol(&mut t, 2, b"abcd");
    index_table(&mut t);

    let w_abcd = load_le_bytes(b"abcdef");
    assert_eq!(longest_code(&t, w_abcd, 6), 2);
    assert_eq!(longest_code(&t, w_abcd, 3), 1);
    assert_eq!(longest_code(&t, w_abcd, 1), 0);

    let w_miss = load_le_bytes(b"zzzz");
    assert_eq!(longest_code(&t, w_miss, 4), FSST_ESCAPE);
}

#[test]
fn fsst_c_table_train_bridge_roundtrip() {
    let samples: Vec<&[u8]> = vec![
        b"https://example.com/api/data/users",
        b"https://example.com/api/data/orders",
        b"https://example.com/api/data/products",
        b"https://example.com/api/data/reviews",
    ];
    let (trained, _permille) = FsstTable::train(&samples);
    let mut c_tbl = SiftFsst::default();
    write_rust_table_to_c(&trained, &mut c_tbl);

    assert_eq!(c_tbl.nsym as usize, trained.nsym());
    let probe = b"https://example.com";
    let w = load_le_bytes(probe);
    let code = longest_code(&c_tbl, w, probe.len());
    assert_ne!(code, FSST_ESCAPE);
    let sym_len = usize::from(c_tbl.len[usize::from(code)]);
    assert!(sym_len >= 1 && sym_len <= 8);
    assert_eq!(&c_tbl.sym[usize::from(code)][..sym_len], &probe[..sym_len]);
}
