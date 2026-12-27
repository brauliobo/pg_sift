//! The rows a granule correction has to take out of its groups.

pub const PREAGG_DEAD_MAX: usize = 1228;
pub(crate) const PREAGG_DEAD_PCT: u64 = 15;

/// Most rows a granule of `nrows` may have taken out instead of being scanned.
#[must_use]
pub fn excluded_cap(nrows: u32) -> usize {
    let share = u64::from(nrows) * PREAGG_DEAD_PCT / 100;
    PREAGG_DEAD_MAX.min(share as usize)
}

/// Merges two ascending row lists into `out`; `None` when the union is too large for a
/// correction of a granule of `nrows`.
#[must_use]
pub fn merge_excluded(a: &[u16], b: &[u16], nrows: u32, out: &mut [u16]) -> Option<usize> {
    let cap = excluded_cap(nrows).min(out.len());
    let (mut i, mut j, mut n) = (0, 0, 0);
    while i < a.len() || j < b.len() {
        let take_a = j == b.len() || (i < a.len() && a[i] <= b[j]);
        let v = if take_a { a[i] } else { b[j] };
        if n == cap {
            return None;
        }
        out[n] = v;
        n += 1;
        i += usize::from(a.get(i) == Some(&v));
        j += usize::from(b.get(j) == Some(&v));
    }
    Some(n)
}

/// Sets the bit of every listed row.
pub fn mask_rows(rows: &[u16], dead: &mut [u64]) {
    for &r in rows {
        if let Some(word) = dead.get_mut(usize::from(r) >> 6) {
            *word |= 1 << (r & 63);
        }
    }
}
