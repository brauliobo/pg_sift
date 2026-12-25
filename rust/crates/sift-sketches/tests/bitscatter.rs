#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::bits::words_for;
use sift_sketches::bitscatter::{
    compact_indices, compact_slice, count_valid, gather_valid, last_word_mask, mask_tail_bits,
    scatter_valid,
};

fn reference_scatter(dense: &[u64], valid: &[u64], nrows: usize) -> Vec<u64> {
    let nwords = words_for(nrows);
    let mut row = vec![0u64; nwords];
    let mut k = 0usize;
    for r in 0..nrows {
        if ((valid[r >> 6] >> (r & 63)) & 1) != 0 {
            let bit = (dense[k >> 6] >> (k & 63)) & 1;
            row[r >> 6] |= bit << (r & 63);
            k += 1;
        }
    }
    row
}

#[test]
fn empty_and_single_row_cases() {
    let mut row = [];
    assert_eq!(scatter_valid(&mut row, &[], &[], 0).unwrap(), 0);
    assert_eq!(gather_valid(&mut row, &[], &[], 0).unwrap(), 0);
    assert_eq!(count_valid(&[], 0).unwrap(), 0);

    let mut row1 = [u64::MAX];
    assert_eq!(scatter_valid(&mut row1, &[1], &[u64::MAX], 1).unwrap(), 1);
    assert_eq!(row1[0], 1);

    let mut dense1 = [u64::MAX];
    assert_eq!(gather_valid(&mut dense1, &[1], &[u64::MAX], 1).unwrap(), 1);
    assert_eq!(dense1[0], 1);
}

#[test]
fn scatter_and_gather_roundtrip_across_patterns_and_word_boundaries() {
    let sizes = [1, 7, 63, 64, 65, 127, 128, 129, 255, 256, 317];
    for &nrows in &sizes {
        let nwords = words_for(nrows);
        // Mix of all-ones (fast path), all-zeros, and sparse words
        let mut valid = Vec::with_capacity(nwords);
        for w in 0..nwords {
            let pat = match w % 4 {
                0 => u64::MAX,
                1 => 0xAAAA_5555_0F0F_F0F0,
                2 => 0,
                _ => 0x8000_0001_0001_0003,
            };
            valid.push(pat);
        }
        let nvalid = count_valid(&valid, nrows).unwrap();
        let dwords = words_for(nvalid);
        let dense: Vec<u64> = (0..dwords)
            .map(|i| {
                let mut x = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5A5A_A5A5_F00D_CAFE;
                if i + 1 == dwords && (nvalid & 63) != 0 {
                    x &= last_word_mask(nvalid);
                }
                x
            })
            .collect();

        let mut row = vec![u64::MAX; nwords];
        let scattered = scatter_valid(&mut row, &dense, &valid, nrows).unwrap();
        assert_eq!(scattered, nvalid);
        assert_eq!(row, reference_scatter(&dense, &valid, nrows));

        // Tail bits past nrows must be zero
        if (nrows & 63) != 0 {
            assert_eq!(row[nwords - 1] & !last_word_mask(nrows), 0);
        }

        // Roundtrip back via gather_valid
        let mut gathered = vec![u64::MAX; dwords];
        let n_gathered = gather_valid(&mut gathered, &row, &valid, nrows).unwrap();
        assert_eq!(n_gathered, nvalid);
        assert_eq!(gathered, dense);
    }
}

#[test]
fn compact_indices_and_slice_and_tail_mask() {
    // 70 rows: valid at 0, 3, 63, 64, 69; bit 70 (past nrows) set and ignored
    let valid = [
        (1u64 << 0) | (1u64 << 3) | (1u64 << 63),
        (1u64 << 0) | (1u64 << 5) | (1u64 << 6),
    ];
    let mut idx = Vec::new();
    let n = compact_indices(&valid, 70, &mut idx).unwrap();
    assert_eq!(n, 5);
    assert_eq!(idx, vec![0, 3, 63, 64, 69]);

    let src: Vec<i32> = (0..70).map(|i| i * 10).collect();
    let mut compacted = Vec::new();
    let m = compact_slice(&src, &valid, &mut compacted).unwrap();
    assert_eq!(m, 5);
    assert_eq!(compacted, vec![0, 30, 630, 640, 690]);

    let mut bits = [u64::MAX, u64::MAX];
    mask_tail_bits(&mut bits, 70).unwrap();
    assert_eq!(bits[0], u64::MAX);
    assert_eq!(bits[1], (1u64 << 6) - 1);
}

#[test]
fn rejects_undersized_slices_cleanly() {
    let mut row = [0u64; 1];
    assert!(scatter_valid(&mut row, &[0], &[1, 1], 65).is_err());
    assert!(scatter_valid(&mut [0u64; 2], &[], &[1, 0], 65).is_err());
    assert!(gather_valid(&mut [], &[1], &[1], 1).is_err());
    assert!(count_valid(&[], 1).is_err());
    assert!(compact_indices(&[], 1, &mut Vec::new()).is_err());
    assert!(compact_slice(&[10, 20], &[], &mut Vec::new()).is_err());
    assert!(mask_tail_bits(&mut [], 1).is_err());
}
