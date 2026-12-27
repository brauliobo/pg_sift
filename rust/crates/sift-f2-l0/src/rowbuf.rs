//! Float sort comparator matching `src/col/f2/rowbuf/sort.c`.

use core::cmp::Ordering;

/// Float comparison matching `cmp_f8` in `src/col/f2/rowbuf/sort.c` (NaN sorts last).
#[inline]
pub fn cmp_f8(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
    }
}
