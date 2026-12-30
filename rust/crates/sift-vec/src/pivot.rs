//! 64×64 bit-matrix transposition (`src/agg/filter/pivot.c`).

/// Maximum distinct `FILTER` clauses evaluated together (`SIFT_PIVOT_MAX_FILTERS`).
pub const PIVOT_MAX_FILTERS: usize = 64;

/// In-place 64×64 bit-matrix transposition (`sift_pivot_transpose64` in `src/agg/filter/pivot.c`):
/// `out[r] bit f = in[f] bit r`.
pub fn pivot_transpose64(a: &mut [u64; 64]) {
    let mut m: u64 = 0x0000_0000_FFFF_FFFF;
    let mut j = 32usize;
    while j != 0 {
        for blk in (0..64).step_by(j * 2) {
            for k in blk..blk + j {
                let t = ((a[k] >> j) ^ a[k + j]) & m;
                a[k] ^= t << j;
                a[k + j] ^= t;
            }
        }
        j >>= 1;
        m ^= m << j;
    }
}
