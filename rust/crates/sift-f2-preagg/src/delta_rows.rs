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
    let (mut ra, mut rb, mut n) = (a, b, 0usize);
    while !ra.is_empty() || !rb.is_empty() {
        let take_a = rb.is_empty() || (!ra.is_empty() && ra[0] <= rb[0]);
        let v = if take_a { ra[0] } else { rb[0] };
        if n == cap {
            return None;
        }
        out[n] = v;
        n += 1;
        if ra.first() == Some(&v) {
            ra = &ra[1..];
        }
        if rb.first() == Some(&v) {
            rb = &rb[1..];
        }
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
