use sift_pg_core::bm25::simd::{SiftGrp, SiftKernels, sift_kern_scalar};

fn check_groups(k: &SiftKernels) {
    let widths = [1, 2, 4, 8, 16, 24, 32, 40, 48, 56, 64];
    for wa in widths {
        for wb in widths {
            let mut x = [0u8; 257];
            let mut y = [0u8; 257];
            for (i, byte) in x[1..].iter_mut().enumerate() {
                *byte = (i as u8).wrapping_mul(37);
                y[i + 1] = !(i as u8).wrapping_mul(13);
            }
            let mut left = x;
            let a =
                SiftGrp { gid: 9, w: wa, pages: [3, 0, 1, 1 << 63], off: left[1..].as_mut_ptr(), ..SiftGrp::default() };
            let b = SiftGrp { gid: 9, w: wb, pages: [2, 1, 1, 1 << 63], off: y[1..].as_ptr(), ..SiftGrp::default() };
            let mut out = SiftGrp::default();
            let mut buf = [0u8; 5 * 64];
            let mask = [2, 0, 0, 1 << 63];
            let w = wa.min(wb) as usize;
            let mut expected = Vec::new();
            let mut pages = [0; 4];
            for (i, j, word) in [(1, 0, 0), (3, 3, 3)] {
                let row: Vec<_> = (0..w).map(|q| x[1 + i * wa as usize + q] & y[1 + j * wb as usize + q]).collect();
                if row.iter().any(|&v| v != 0) {
                    pages[word] = mask[word];
                    expected.extend(row);
                }
            }
            // SAFETY: the inputs contain four packed rows each. AND may compact into its left operand.
            unsafe {
                (k.and2)(&a, &b, mask.as_ptr(), &mut out, buf.as_mut_ptr());
                assert_eq!(out.pages, pages);
                assert_eq!(&buf[..expected.len()], expected);
                let count = expected.iter().map(|b| u64::from(b.count_ones())).sum::<u64>();
                assert_eq!((k.count_mask)(&out, core::ptr::null()), count);
                (k.and2)(&a, &b, mask.as_ptr(), &mut out, a.off.cast_mut());
                assert_eq!(out.pages, pages);
                assert_eq!(&left[1..1 + expected.len()], expected);
            }
        }
    }
}

#[test]
fn packed_intersections() {
    check_groups(&sift_kern_scalar);
    #[cfg(all(target_arch = "x86_64", not(feature = "simd-none")))]
    if is_x86_feature_detected!("avx2")
        && is_x86_feature_detected!("bmi1")
        && is_x86_feature_detected!("bmi2")
        && is_x86_feature_detected!("popcnt")
    {
        check_groups(&sift_pg_core::bm25::simd::sift_kern_avx2);
    }
}
