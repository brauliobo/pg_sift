//! Row readers of a finished star dimension, in the hash form and in the dense form.
#![cfg(feature = "host-pg")]

use sift_pg_agg_exec::shared::plan::abi_star::CSiftStarDim;
use sift_pg_agg_exec::shared::plan::consts::SSC_INT;
use sift_pg_agg_plan::plan::star::exec::sift_star_row_hash;
use sift_pg_base::abi::consts_shared::SSC_STR;
use sift_pg_base::zero::FromZeros;

#[test]
fn hash_form_reads_payload_and_compares_keys() {
    let mut arena = *b"abcabcab";
    let (mut key_at, mut key_len, mut key_null) = ([0u64, 3, 6, 0, 0], [3u32, 3, 2, 0, 0], [0u8, 0, 0, 1, 1]);
    let (mut pay, mut pay_len, mut pay_null) = ([7u64, 0, 9, 1, 2], [0u32, 1, 2, 3, 4], [0u8, 1, 0, 0, 0]);
    let mut dim: Box<CSiftStarDim> = Box::new(FromZeros::new_zeroed());
    (dim.shape.nkeys, dim.shape.npay, dim.shape.kcls[0], dim.nrows) = (1, 1, SSC_STR, 5);
    (dim.arena, dim.arena_used) = (arena.as_mut_ptr().cast(), arena.len() as u64);
    (dim.col[0], dim.len[0], dim.null[0]) = (key_at.as_mut_ptr(), key_len.as_mut_ptr(), key_null.as_mut_ptr());
    (dim.col[1], dim.len[1], dim.null[1]) = (pay.as_mut_ptr(), pay_len.as_mut_ptr(), pay_null.as_mut_ptr());
    // SAFETY: each column holds the five rows that are read.
    unsafe {
        assert_eq!(
            [0, 2].map(|row| (dim.rows().pay_null(0, row), dim.rows().pay_bits(0, row), dim.rows().pay_len(0, row))),
            [(false, 7, 0), (false, 9, 2)]
        );
        assert!(dim.rows().pay_null(0, 1));
        for (a, b, same) in [(0, 1, true), (0, 2, false), (0, 3, false), (3, 4, true)] {
            assert_eq!(dim.rows().same_keys(a, b), same, "rows {a} and {b}");
        }
        assert_eq!([0, 3].map(|row| dim.rows().has_null_key(row)), [false, true]);
        dim.shape.null_safe = 1;
        assert!(!dim.rows().has_null_key(3), "a NULL key of IS NOT DISTINCT FROM matches");
    }
}

#[test]
fn dense_form_extends_the_sign_of_narrow_payload() {
    let mut nulls = [0u64, 2];
    let mut lens = [5u32; 66];
    let mut dim: Box<CSiftStarDim> = Box::new(FromZeros::new_zeroed());
    (dim.dense, dim.shape.nkeys, dim.shape.npay, dim.shape.pcls[0], dim.dcap) = (true, 1, 1, SSC_INT, 66);
    (dim.dnull[0], dim.dlen[0]) = (nulls.as_mut_ptr(), lens.as_mut_ptr());
    let (mut one, mut two, mut four, mut eight) = ([-3i8; 66], [-3i16; 66], [-3i32; 66], [-3i64; 66]);
    for (width, data) in [
        (1, one.as_mut_ptr().cast()),
        (2, two.as_mut_ptr().cast()),
        (4, four.as_mut_ptr().cast()),
        (0, eight.as_mut_ptr().cast::<u8>()),
    ] {
        (dim.shape.pwidth[0], dim.dpay[0]) = (width, data);
        // SAFETY: the payload, null and length arrays hold 66 rows.
        unsafe {
            assert_eq!(dim.rows().pay_bits(0, 64) as i64, -3, "width {width}");
            assert_eq!(
                (dim.rows().pay_null(0, 64), dim.rows().pay_null(0, 65), dim.rows().pay_len(0, 65)),
                (false, true, 5)
            );
            assert!(!dim.rows().has_null_key(0));
        }
    }
}

fn two_key_rows(kcls: u32, columns: &mut [[u64; 4]; 2], lens: &mut [u32; 4], nulls: &mut [u8; 4]) -> Box<CSiftStarDim> {
    let mut dim: Box<CSiftStarDim> = Box::new(FromZeros::new_zeroed());
    (dim.shape.nkeys, dim.nrows) = (2, 4);
    for (key, column) in columns.iter_mut().enumerate() {
        dim.shape.kcls[key] = kcls;
        (dim.col[key], dim.len[key], dim.null[key]) = (column.as_mut_ptr(), lens.as_mut_ptr(), nulls.as_mut_ptr());
    }
    dim
}

/// Links the rows by key, in the way `sift_star_dim_finish` does.
unsafe fn index_rows(dim: &mut CSiftStarDim, heads: &mut [u32; 16], links: &mut [u32; 4]) {
    for row in (0..dim.nrows as usize).rev() {
        // SAFETY: the caller's key columns hold every row.
        let (hash, rows) = unsafe { (sift_star_row_hash(dim, row as u32), dim.rows()) };
        let mut slot = hash as usize % heads.len();
        while heads[slot] != 0 && !rows.same_keys(heads[slot] as usize - 1, row) {
            slot = (slot + 1) % heads.len();
        }
        links[row] = core::mem::replace(&mut heads[slot], row as u32 + 1);
    }
    (dim.ht_cap, dim.head, dim.next) = (heads.len() as u32, heads.as_mut_ptr(), links.as_mut_ptr());
}

#[test]
fn an_integer_is_found_when_all_keys_hold_it() {
    let (mut columns, mut lens, mut nulls) = ([[5u64, 6, 7, 5], [5u64, 8, 7, 5]], [0u32; 4], [0u8; 4]);
    let mut dim = two_key_rows(SSC_INT, &mut columns, &mut lens, &mut nulls);
    let (mut heads, mut links) = ([0; 16], [0; 4]);
    // SAFETY: the key columns hold the four rows of the dimension, and the index outlives it.
    unsafe {
        index_rows(&mut dim, &mut heads, &mut links);
        assert_eq!([5, 6, 7, 8].map(|key| dim.rows().find_int(key)), [1, 0, 3, 0]);
        assert_eq!([1, 3, 4, 0].map(|row| dim.rows().next_row(row)), [4, 0, 0, 0]);
        assert_eq!([1, 3, 0].map(|row| dim.rows().chain(row).collect::<Vec<_>>()), [vec![1, 4], vec![3], vec![]]);
        assert!(!dim.rows().keys_unique());
    }
}

#[test]
fn equal_strings_at_different_places_are_one_key() {
    let mut arena = *b"ababcdef";
    let (mut columns, mut lens, mut nulls) = ([[0u64, 2, 4, 6]; 2], [2u32; 4], [0u8; 4]);
    let mut dim = two_key_rows(SSC_STR, &mut columns, &mut lens, &mut nulls);
    (dim.arena, dim.arena_used) = (arena.as_mut_ptr().cast(), arena.len() as u64);
    let (mut heads, mut links) = ([0; 16], [0; 4]);
    // SAFETY: as above, and the arena holds each string.
    unsafe {
        index_rows(&mut dim, &mut heads, &mut links);
        assert!(!dim.rows().keys_unique());
        let holds = |text: &[u8]| (0..4).map(|row| dim.rows().key_is_str(1, row, text)).collect::<Vec<_>>();
        assert_eq!([holds(b"ab"), holds(b"a")], [vec![true, true, false, false], vec![false; 4]]);
    }
}

#[test]
fn dense_form_finds_the_slots_it_holds() {
    let mut held = [1u64 << 3, 1];
    let mut dim: Box<CSiftStarDim> = Box::new(FromZeros::new_zeroed());
    (dim.dense, dim.shape.nkeys, dim.dbase, dim.dcap, dim.dhas) = (true, 1, -2, 65, held.as_mut_ptr());
    // SAFETY: the bitmap covers the 65 slots.
    unsafe {
        assert_eq!([1, 62, 0, 63, -3, i64::MIN].map(|key| dim.rows().find_int(key)), [4, 65, 0, 0, 0, 0]);
        assert!(dim.rows().keys_unique());
    }
}

#[test]
fn payload_compares_by_value_and_reads_intervals() {
    let mut arena = [0u8; 40];
    arena[..4].copy_from_slice(b"abab");
    arena[8..16].copy_from_slice(&5i64.to_ne_bytes());
    arena[16..20].copy_from_slice(&6i32.to_ne_bytes());
    arena[20..24].copy_from_slice(&7i32.to_ne_bytes());
    let (mut text, mut days, mut spans) = ([0u64, 2, 1, 0], [3u64, 3, 4, 3], [8u64; 4]);
    let (mut lens, mut nulls, mut none) = ([2u32; 4], [0u8, 0, 0, 1], [0u8; 4]);
    let mut dim: Box<CSiftStarDim> = Box::new(FromZeros::new_zeroed());
    (dim.shape.npay, dim.nrows, dim.arena, dim.arena_used) = (3, 4, arena.as_mut_ptr().cast(), 24);
    dim.shape.pcls[..3].copy_from_slice(&[SSC_STR, SSC_INT, SSC_STR]);
    for (pay, column) in [&mut text, &mut days, &mut spans].into_iter().enumerate() {
        (dim.col[pay], dim.len[pay], dim.null[pay]) = (column.as_mut_ptr(), lens.as_mut_ptr(), none.as_mut_ptr());
    }
    dim.null[0] = nulls.as_mut_ptr();
    // SAFETY: the columns hold four rows and the arena holds each string and the interval.
    let rows = unsafe { dim.rows() };
    for (a, b, mask, same) in [(0, 1, 3, true), (0, 2, 1, false), (0, 2, 2, false), (0, 3, 1, false), (0, 3, 2, true)] {
        assert_eq!(rows.same_payload(a, b, mask), same, "rows {a} and {b}, payload {mask:b}");
    }
    let interval = |pay, row| rows.pay_interval(pay, row).map(|iv| (iv.time, iv.day, iv.month));
    assert_eq!([interval(0, 3), interval(1, 2), interval(2, 0)], [None, Some((0, 4, 0)), Some((5, 6, 7))]);
}
