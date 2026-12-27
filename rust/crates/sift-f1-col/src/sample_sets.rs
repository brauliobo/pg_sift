#![forbid(unsafe_code)]

//! Safe open-addressed hash-set sampling and pair-cardinality counting
//! drained from `src/col/f1/keycols/pg_sample.c` + in-memory rowfile block queue
//! drained from `src/col/f1/rowfile.c`.

const SIFT_FIB64_MUL: u64 = 0x9E37_79B9_7F4A_7C15;
use sift_abi::hash::SIFT_XXP64_2;

/// Fibonacci hash helper matching `sift_fib64` in `src/core/hash.h`.
#[inline]
#[must_use]
pub(crate) const fn fib64(x: u64) -> u64 {
    x.wrapping_mul(SIFT_FIB64_MUL)
}

/// Inserts a non-zero key `k` into a power-of-two open-addressed `set`, incrementing `*seen`
/// iff newly inserted (`pg_sample.c:sift_r3_kc_cube_sample`).
#[inline]
pub fn cube_set_insert(set: &mut [u64], seen: &mut u32, k: u64) -> bool {
    let mask = set.len() - 1;
    let mut at = ((k >> 40) as usize) & mask;
    loop {
        if set[at] == 0 {
            set[at] = k;
            *seen += 1;
            return true;
        }
        if set[at] == k {
            return false;
        }
        at = (at + 1) & mask;
    }
}

/// Counts distinct `(x, y)` key pairs up to `limit` using an open-addressed table `tab`
/// (`pg_sample.c:sift_r3_kc_rows_sample`). Returns `Some(cells)` if `cells <= limit`, else `None`.
pub fn rows_pair_count_cells(kx: &[u64], ky: &[u64], limit: u32, tab: &mut [u64]) -> Option<u32> {
    tab.fill(0);
    let mask = tab.len() - 1;
    let mut cells = 0u32;
    for (&a, &b) in kx.iter().zip(ky) {
        if cells > limit {
            return None;
        }
        let h = fib64(a ^ b.wrapping_mul(SIFT_XXP64_2)) | 1;
        let mut at = ((h >> 40) as usize) & mask;
        loop {
            if tab[at] == 0 {
                tab[at] = h;
                cells += 1;
                break;
            }
            if tab[at] == h {
                break;
            }
            at = (at + 1) & mask;
        }
    }
    (cells <= limit).then_some(cells)
}

/// Inserts hash `h` into a 50%-capped open-addressed array/element sample set (`pg_sample.c:arr_set_add`).
pub fn arr_set_insert(slot: &mut [u64], count: &mut u64, mut h: u64) -> bool {
    let mask = (slot.len() as u64) - 1;
    h |= 1;
    if *count >= (mask >> 1) {
        return false;
    }
    let mut p = (h >> 20) & mask;
    loop {
        let idx = p as usize;
        if slot[idx] == h {
            return false;
        }
        if slot[idx] == 0 {
            slot[idx] = h;
            *count += 1;
            return true;
        }
        p = (p + 1) & mask;
    }
}
