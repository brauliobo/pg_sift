//! Unit tests for safe algorithms extracted into `sift_granule::granule_algo`.

use sift_granule::granule_algo::{
    SkipIntCompact, analyze_skip_int_col, array_layout_from_dense_vals, array_layout_from_lengths,
    array_layout_from_sparse_vals, assign_dict_row_codes, bitmap_popcount_rows, bitmap_rank_set,
    collect_str_trigrams, count_nonnull_under_limit, dict_lookup_exact, dict_lower_bound,
    dict_set_code_range, dict_set_equal_codes, fsst_live_decode_cap, invert_bits,
    set_doc_valid_all, skip_gen_tab_insert, str_total_bytes, validate_key_present_rows,
};

#[test]
fn bitmask_fsst_and_dict_matching() {
    let mut bits = [0b0101u64, 0];
    invert_bits(&mut bits, 4);
    assert_eq!(bits[0], 0b1010);
    let mut full = [0u64; 2];
    invert_bits(&mut full, 66);
    assert_eq!(full[0], u64::MAX);
    assert_eq!(full[1], 0b11);

    assert!(bitmap_rank_set(None, 5));
    assert!(bitmap_rank_set(Some(&[1u64 << 7]), 7));
    assert!(!bitmap_rank_set(Some(&[1u64 << 7]), 6));

    let clen = [2i64, 4, 6, 8];
    assert_eq!(
        fsst_live_decode_cap(&[0b1010u64], &clen, 1000, 16),
        8 * (4 + 8) + 16
    );
    assert_eq!(fsst_live_decode_cap(&[0b1010u64], &clen, 50, 16), 66);

    // Sorted dictionary: ["alpha", "beta", "delta", "gamma", "omega"]
    let bytes = b"alphabetadeltagammaomega";
    let off = [0u32, 5, 9, 14, 19, 24];
    assert_eq!(dict_lower_bound(bytes, &off, 5, b"delta"), 2);
    assert_eq!(dict_lower_bound(bytes, &off, 5, b"charlie"), 2);
    assert_eq!(dict_lookup_exact(bytes, &off, 5, b"gamma"), Some(3));
    assert_eq!(dict_lookup_exact(bytes, &off, 5, b"zeta"), None);

    let mut mask = [0u64; 2];
    dict_set_code_range(&mut mask, 1, 4);
    assert_eq!(mask[0], 0b1110);

    // Small-M binary search path
    let mut sm = [0u64; 1];
    dict_set_equal_codes(&mut sm, &[b"omega", b"beta", b"missing"], bytes, &off, 5);
    assert_eq!(sm[0], (1u64 << 1) | (1u64 << 4));

    // Large-M sort-merge path (m > 8)
    let mut lg = [0u64; 1];
    let many: Vec<&[u8]> = vec![
        b"z", b"omega", b"a", b"alpha", b"c", b"d", b"e", b"f", b"g", b"delta",
    ];
    dict_set_equal_codes(&mut lg, &many, bytes, &off, 5);
    assert_eq!(lg[0], (1u64 << 0) | (1u64 << 2) | (1u64 << 4));
}

#[test]
fn array_layout_key_present_and_skip_helpers() {
    let mut lengths = [0u32; 4];
    let mut offsets = [0u32; 5];
    let mut blocks = [0u32; 2];
    let tot = array_layout_from_lengths(
        &[2, 99, 3, 0],
        &[false, true, false, false],
        &mut lengths,
        &mut offsets,
        &mut blocks,
    )
    .expect("layout");
    assert_eq!(tot, 5);
    assert_eq!(lengths, [2, 0, 3, 0]);
    assert_eq!(offsets, [0, 2, 2, 5, 5]);
    assert_eq!(blocks, [0, 5]);
    assert_eq!(
        array_layout_from_lengths(&[-1], &[false], &mut lengths, &mut offsets, &mut blocks),
        Err((0, -1, 0))
    );

    let mut dv = [0u64; 1];
    set_doc_valid_all(&mut dv, 4);
    assert_eq!(dv[0], 0b1111);

    let mut dv2 = [0u64; 1];
    let tot2 = array_layout_from_dense_vals(
        &[1, 2, 3, 4],
        4,
        Some(&mut dv2),
        &mut lengths,
        &mut offsets,
        &mut blocks,
    )
    .expect("dense layout");
    assert_eq!(tot2, 10);
    assert_eq!(dv2[0], 0b1111);

    // Sparse validity (rows 0 and 2 valid -> bitmask 0b0101)
    let mut slens = [0u32; 4];
    let mut soffs = [0u32; 5];
    let mut sblks = [0u32; 2];
    let mut sdv = [0u64; 1];
    let vbytes = 0b0101u64.to_ne_bytes();
    let stot = array_layout_from_sparse_vals(
        &[3, 7],
        &vbytes,
        4,
        Some(&mut sdv),
        &mut slens,
        &mut soffs,
        &mut sblks,
    )
    .expect("sparse layout");
    assert_eq!(stot, 10);
    assert_eq!(slens, [3, 0, 7, 0]);
    assert_eq!(soffs, [0, 3, 3, 10, 10]);
    assert_eq!(sdv[0], 0b0101);

    let bm = 0xFFFF_FFFF_FFFF_FFFFu64.to_ne_bytes();
    assert_eq!(bitmap_popcount_rows(&bm, 13), 13);
    assert!(validate_key_present_rows(&[0, 3, 9], 10).is_ok());
    assert_eq!(validate_key_present_rows(&[0, 3, 3], 10), Err(2));
    assert_eq!(validate_key_present_rows(&[0, 10], 10), Err(1));

    assert_eq!(str_total_bytes(&[3, 5, 7], Some(&[false, true, false])), 10);
    assert_eq!(
        count_nonnull_under_limit(&[3, 50, 7], Some(&[false, true, false]), 10),
        Some(2)
    );
    assert_eq!(count_nonnull_under_limit(&[3, 50], None, 10), None);
    let mut rc = [0u32; 4];
    assign_dict_row_codes(
        Some(&[false, true, false, false]),
        &[1, 0, 1],
        &[5, 2],
        &mut rc,
    );
    assert_eq!(rc, [2, 0, 5, 2]);

    assert_eq!(
        analyze_skip_int_col(&[10, 15, 12], None, 64, 16),
        SkipIntCompact::Bitset64 {
            base: 10,
            bits: (1 << 0) | (1 << 2) | (1 << 5)
        }
    );
    assert_eq!(
        analyze_skip_int_col(&[1000, 10, 1000, 500], None, 64, 16),
        SkipIntCompact::ExactSet(vec![10, 500, 1000])
    );
    assert_eq!(
        analyze_skip_int_col(&[100, 200, 300], None, 64, 2),
        SkipIntCompact::TooMany
    );
    assert_eq!(
        analyze_skip_int_col(&[10], Some(&[true]), 64, 16),
        SkipIntCompact::Empty
    );

    let mut tri_tab = vec![0u32; 256];
    let mut tris = vec![0u32; 16];
    let mut nt = 0usize;
    assert!(collect_str_trigrams(
        b"abcab",
        &mut tri_tab,
        &mut tris,
        &mut nt,
        16
    ));
    assert_eq!(nt, 3); // "abc", "bca", "cab"
    assert!(!collect_str_trigrams(
        b"defghijk",
        &mut tri_tab,
        &mut tris,
        &mut nt,
        4
    ));

    let mut gtab = [0u64; 16];
    let mut ggen = [0u32; 16];
    assert!(skip_gen_tab_insert(
        &mut gtab,
        &mut ggen,
        1,
        0x1234_5678_9abc_def1
    ));
    assert!(!skip_gen_tab_insert(
        &mut gtab,
        &mut ggen,
        1,
        0x1234_5678_9abc_def1
    ));
    assert!(skip_gen_tab_insert(
        &mut gtab,
        &mut ggen,
        2,
        0x1234_5678_9abc_def1
    ));
}
