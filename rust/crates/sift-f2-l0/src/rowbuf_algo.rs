//! Safe `SiftRowBuf` sort-key ordering, permutation generation, and element
//! gather/reorder planning (`f2_part_l0_ffi/{rowbuf_sort,rowbuf_reorder}.rs`).

use core::cmp::Ordering;

use crate::wire::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};

/// Compares two null indicators according to `SIFT_KEY_NULLS_FIRST`.
#[inline]
pub const fn cmp_nulls(n1: bool, n2: bool, flags: u8) -> Ordering {
    if n1 == n2 {
        Ordering::Equal
    } else if (n1 && (flags & (SIFT_KEY_NULLS_FIRST as u8)) != 0)
        || (!n1 && (flags & (SIFT_KEY_NULLS_FIRST as u8)) == 0)
    {
        Ordering::Less
    } else {
        Ordering::Greater
    }
}

/// Computes an order-preserving `i64` radix key for a leading integer sort column.
#[inline]
pub const fn first_key_image_int(is_null: bool, val: i64, flags: u8) -> i64 {
    if is_null {
        return if (flags & (SIFT_KEY_NULLS_FIRST as u8)) != 0 {
            i64::MIN
        } else {
            i64::MAX
        };
    }
    if (flags & (SIFT_KEY_DESC as u8)) != 0 {
        !val
    } else {
        val
    }
}

/// Builds a sort permutation `perm_out` using a leading integer column fast key
/// with `cmp_rows` as tie-breaker.
pub fn build_int_keyed_perm(
    isnull: &[bool],
    vals: &[i64],
    flags: u8,
    cmp_rows: impl Fn(usize, usize) -> Ordering,
    perm_dst: &mut [i32],
) {
    let n = perm_dst.len();
    let mut keyed: Vec<(i64, i32)> = Vec::with_capacity(n);
    for row in 0..n {
        keyed.push((
            first_key_image_int(isnull[row], vals[row], flags),
            row as i32,
        ));
    }
    sift_host::sort::sort_unstable_by(&mut keyed[..], &mut |a, b| {
        a.0.cmp(&b.0)
            .then_with(|| cmp_rows(a.1 as usize, b.1 as usize))
    });
    for (dst, &(_, row)) in perm_dst.iter_mut().zip(keyed.iter()) {
        *dst = row;
    }
}

/// Builds a generic sort permutation `perm_out` over `0..perm_out.len()`.
pub fn build_generic_perm(cmp_rows: impl Fn(usize, usize) -> Ordering, perm_dst: &mut [i32]) {
    for (row, dst) in perm_dst.iter_mut().enumerate() {
        *dst = row as i32;
    }
    sift_host::sort::sort_unstable_by(&mut perm_dst[..], &mut |&a, &b| {
        cmp_rows(a as usize, b as usize)
    });
}

/// Returns `true` when `0..n` is already non-decreasing under `cmp_rows`.
pub fn is_already_ordered(n: usize, cmp_rows: impl Fn(usize, usize) -> Ordering) -> bool {
    for row in 1..n {
        if cmp_rows(row - 1, row) == Ordering::Greater {
            return false;
        }
    }
    true
}

/// Copies elements from `src` into `dst` according to row permutation `perm`.
#[inline]
pub fn apply_perm_copy<T: Copy>(src: &[T], perm: &[i32], dst: &mut [T]) {
    for (slot, &pr) in dst.iter_mut().zip(perm.iter()) {
        *slot = src[pr as usize];
    }
}

/// Gathers variable-length element spans `(src_start[k], cnt[k])` from `src` into `dst`.
pub fn gather_elem_spans<T: Copy>(src: &[T], src_start: &[u32], cnt: &[u32], dst: &mut [T]) {
    let mut at = 0usize;
    for (&s0, &n_el) in src_start.iter().zip(cnt.iter()) {
        let len = n_el as usize;
        if len > 0 {
            let s = s0 as usize;
            dst[at..at + len].copy_from_slice(&src[s..s + len]);
            at += len;
        }
    }
}

/// Computes `(src_start, cnt)` for an element group's `estart` array under `perm`,
/// and writes the new permuted prefix sums back into `estart`.
pub fn plan_and_rewrite_estart(estart: &mut [u32], perm: &[i32]) -> (Vec<u32>, Vec<u32>) {
    let n = perm.len();
    let mut src = vec![0u32; n];
    let mut cnt = vec![0u32; n];
    for (k, &pk) in perm.iter().enumerate() {
        let pr = pk as usize;
        let s0 = estart[pr];
        let s1 = estart[pr + 1];
        src[k] = s0;
        cnt[k] = s1 - s0;
    }
    let mut total = 0u32;
    for (k, &c_el) in cnt.iter().enumerate() {
        estart[k] = total;
        total += c_el;
    }
    estart[n] = total;
    (src, cnt)
}

/// Finds the first index of the trailing run of `subxid == sub` (`ordered` subxact rollback/commit).
#[inline]
pub fn trailing_sub_run_start(subxids: &[u32], sub: u32) -> usize {
    let mut first = subxids.len();
    while first > 0 && subxids[first - 1] == sub {
        first -= 1;
    }
    first
}
