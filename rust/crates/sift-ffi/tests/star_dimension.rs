//! Row readers of a finished star dimension, in the hash form and in the dense form.
#![cfg(feature = "host-pg")]

use sift_pg_agg_exec::shared::plan::abi_star::CSiftStarDim;
use sift_pg_agg_exec::shared::plan::consts::SSC_INT;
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
