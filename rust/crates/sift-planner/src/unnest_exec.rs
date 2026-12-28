//! Pure-Rust bitmap & array-layout kernels for `src/agg/expr/pg.h`.

use crate::agg2::unnest_float_to_int;

pub const SIFT_UNNEST_NONE: u32 = u32::MAX;

/// C-ABI mirror of `SiftUnnestCursor` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftUnnestCursor {
    pub parent: u32,
    pub elem: u32,
    pub in_parent: bool,
    pub emitted: bool,
}

#[inline]
pub(crate) const fn range_mask(w: u32, from: u32, to: u32) -> u64 {
    let mut m = !0u64;
    if w == (from >> 6) {
        m &= !0u64 << (from & 63);
    }
    if w == ((to - 1) >> 6) && (to & 63) != 0 {
        m &= (1u64 << (to & 63)) - 1;
    }
    m
}

#[inline]
pub(crate) fn opt_bit_at(mask: Option<&[u64]>, i: u32) -> bool {
    match mask {
        None => true,
        Some(m) => ((m[(i >> 6) as usize] >> (i & 63)) & 1) != 0,
    }
}

#[inline]
pub(crate) fn next_elem(mask: Option<&[u64]>, mut from: u32, to: u32) -> u32 {
    let Some(m) = mask else {
        return from;
    };
    while from < to {
        let w = m[(from >> 6) as usize] >> (from & 63);
        if w != 0 {
            return to.min(from + w.trailing_zeros());
        }
        from = (from | 63) + 1;
    }
    to
}

/// Counts set bits of `bits` in `[lo, hi)`.
pub fn unnest_count_bits(bits: Option<&[u64]>, lo: u32, hi: u32) -> u32 {
    if lo >= hi {
        return 0;
    }
    let Some(b) = bits else {
        return hi - lo;
    };
    let mut n = 0u32;
    let w_lo = lo >> 6;
    let w_hi = (hi - 1) >> 6;
    for w in w_lo..=w_hi {
        n += (b[w as usize] & range_mask(w, lo, hi)).count_ones();
    }
    n
}

#[derive(Debug)]
pub struct UnnestExpandArgs<'a0, 'a1, 'a2, 'a3> {
    pub left: bool,
    pub cur: &'a0 mut CSiftUnnestCursor,
    pub parent_idx: &'a1 mut [u32],
    pub elem_idx: &'a2 mut [u32],
    pub fallback: Option<&'a3 mut [u64]>,
}
/// Expands at most `parent_idx.len()` `(parent_idx, elem_idx)` pairs.
pub fn unnest_expand(
    n_parents: u32,
    offsets: &[u32],
    parent_mask: Option<&[u64]>,
    elem_mask: Option<&[u64]>,
    poison: Option<&[u64]>,
    doc_valid: Option<&[u64]>,
    UnnestExpandArgs {
        left,
        cur,
        parent_idx,
        elem_idx,
        mut fallback,
    }: UnnestExpandArgs<'_, '_, '_, '_>,
) -> u32 {
    let cap = parent_idx.len().min(elem_idx.len()) as u32;
    let mut out = 0u32;
    while cur.parent < n_parents && out < cap {
        let p = if cur.in_parent {
            cur.parent
        } else {
            let next_p = next_elem(parent_mask, cur.parent, n_parents);
            if next_p >= n_parents {
                cur.parent = n_parents;
                break;
            }
            cur.parent = next_p;
            next_p
        };
        if poison.is_some() && opt_bit_at(poison, p) {
            if let Some(fb) = fallback.as_deref_mut() {
                fb[(p >> 6) as usize] |= 1u64 << (p & 63);
            }
            cur.parent = p + 1;
            cur.in_parent = false;
            continue;
        }
        let to = offsets[(p + 1) as usize];
        let mut elem = if cur.in_parent {
            cur.elem
        } else {
            cur.in_parent = true;
            cur.emitted = false;
            if opt_bit_at(doc_valid, p) {
                offsets[p as usize]
            } else {
                to
            }
        };
        let mut emitted = cur.emitted;
        if let Some(em) = elem_mask {
            while elem < to && out < cap {
                let mut e = elem;
                while e < to {
                    let w = em[(e >> 6) as usize] >> (e & 63);
                    if w != 0 {
                        e = to.min(e + w.trailing_zeros());
                        break;
                    }
                    e = (e | 63) + 1;
                }
                if e >= to {
                    elem = to;
                    break;
                }
                parent_idx[out as usize] = p;
                elem_idx[out as usize] = e;
                out += 1;
                elem = e + 1;
                emitted = true;
            }
        } else if elem < to {
            let take = (to - elem).min(cap - out);
            let o = out as usize;
            let t = take as usize;
            parent_idx[o..o + t].fill(p);
            for (dst, e) in elem_idx[o..o + t].iter_mut().zip(elem..elem + take) {
                *dst = e;
            }
            out += take;
            elem += take;
            emitted = true;
        }
        cur.elem = elem;
        cur.emitted = emitted;
        if elem < to {
            break;
        }
        if left && !emitted {
            if out >= cap {
                break;
            }
            parent_idx[out as usize] = p;
            elem_idx[out as usize] = SIFT_UNNEST_NONE;
            out += 1;
        }
        cur.parent = p + 1;
        cur.in_parent = false;
    }
    out
}

/// Sets `true_out[p]` if parent `p` has any hit in `hits` and `known_out[p]` if valid.
pub fn unnest_any(
    n_parents: u32,
    offsets: &[u32],
    hits: Option<&[u64]>,
    parent_mask: Option<&[u64]>,
    doc_valid: Option<&[u64]>,
    true_out: &mut [u64],
    known_out: &mut [u64],
) {
    true_out.fill(0);
    known_out.fill(0);
    for p in 0..n_parents {
        if !opt_bit_at(parent_mask, p) || !opt_bit_at(doc_valid, p) {
            continue;
        }
        let from = offsets[p as usize];
        let to = offsets[(p + 1) as usize];
        let hit = next_elem(hits, from, to) < to;
        let w = (p >> 6) as usize;
        let b = p & 63;
        known_out[w] |= 1u64 << b;
        true_out[w] |= u64::from(hit) << b;
    }
}

#[derive(Debug)]
pub struct UnnestWeightsArgs<'a5, 'a6> {
    pub left: bool,
    pub weight: &'a5 mut [u32],
    pub fallback: Option<&'a6 mut [u64]>,
}
/// Computes per-parent pair counts into `weight` and returns their sum.
pub fn unnest_weights(
    n_parents: u32,
    offsets: &[u32],
    parent_mask: Option<&[u64]>,
    elem_mask: Option<&[u64]>,
    poison: Option<&[u64]>,
    doc_valid: Option<&[u64]>,
    UnnestWeightsArgs {
        left,
        weight,
        mut fallback,
    }: UnnestWeightsArgs<'_, '_>,
) -> u64 {
    weight.fill(0);
    let mut total = 0u64;
    let mut p = next_elem(parent_mask, 0, n_parents);
    while p < n_parents {
        if poison.is_some() && opt_bit_at(poison, p) {
            if let Some(fb) = fallback.as_deref_mut() {
                fb[(p >> 6) as usize] |= 1u64 << (p & 63);
            }
        } else {
            let mut w = if opt_bit_at(doc_valid, p) {
                unnest_count_bits(elem_mask, offsets[p as usize], offsets[(p + 1) as usize])
            } else {
                0
            };
            if w == 0 && left {
                w = 1;
            }
            weight[p as usize] = w;
            total += u64::from(w);
        }
        p = next_elem(parent_mask, p + 1, n_parents);
    }
    total
}

/// Builds the surviving element bitmap across live non-poison parents, returning `(count, lo, hi)`.
pub fn unnest_elem_mask(
    n_parents: u32,
    offsets: &[u32],
    parent_mask: Option<&[u64]>,
    elem_mask: Option<&[u64]>,
    poison: Option<&[u64]>,
    doc_valid: Option<&[u64]>,
    out: &mut [u64],
) -> (u32, u32, u32) {
    let lo_v = offsets[0];
    let hi_v = offsets[n_parents as usize];
    if lo_v >= hi_v {
        return (0, lo_v, hi_v);
    }
    let w_start = (lo_v >> 6) as usize;
    let w_end = ((hi_v - 1) >> 6) as usize;
    out[w_start..=w_end].fill(0);
    let mut p = next_elem(parent_mask, 0, n_parents);
    while p < n_parents {
        let from = offsets[p as usize];
        let to = offsets[(p + 1) as usize];
        let keep_parent =
            from < to && opt_bit_at(doc_valid, p) && !(poison.is_some() && opt_bit_at(poison, p));
        if keep_parent {
            for w in (from >> 6)..=((to - 1) >> 6) {
                let em = elem_mask.map_or(!0u64, |m| m[w as usize]);
                out[w as usize] |= range_mask(w, from, to) & em;
            }
        }
        p = next_elem(parent_mask, p + 1, n_parents);
    }
    (unnest_count_bits(Some(out), lo_v, hi_v), lo_v, hi_v)
}

#[derive(Debug)]
pub struct UnnestCountCodesArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub code0: &'a0 [u32],
    pub valid0: Option<&'a1 [u64]>,
    pub code1: Option<&'a2 [u32]>,
    pub valid1: Option<&'a3 [u64]>,
    pub ncodes1: u32,
    pub sel: Option<&'a4 [u64]>,
    pub lo: u32,
    pub hi: u32,
    pub cells: &'a5 mut [u64],
}
/// Counts selected elements in `[lo, hi)` directly into a 1D or 2D dictionary-code cell table.
pub fn unnest_count_codes(
    UnnestCountCodesArgs {
        code0,
        valid0,
        code1,
        valid1,
        ncodes1,
        sel,
        lo,
        hi,
        cells,
    }: UnnestCountCodesArgs<'_, '_, '_, '_, '_, '_>,
) {
    if lo >= hi {
        return;
    }
    let stride = if code1.is_some() { ncodes1 + 1 } else { 1 };
    for w in (lo >> 6)..=((hi - 1) >> 6) {
        let sel_w = sel.map_or(!0u64, |s| s[w as usize]);
        let mut bits = sel_w & range_mask(w, lo, hi);
        while bits != 0 {
            let e = w * 64 + bits.trailing_zeros();
            bits &= bits - 1;
            let s0 = if opt_bit_at(valid0, e) {
                code0[e as usize] + 1
            } else {
                0
            };
            let s1 = match code1 {
                Some(c1) if opt_bit_at(valid1, e) => c1[e as usize] + 1,
                _ => 0,
            };
            let idx = (u64::from(s0) * u64::from(stride) + u64::from(s1)) as usize;
            cells[idx] += 1;
        }
    }
}

#[derive(Debug)]
pub struct UnnestSemiArgs<'a5, 'a6> {
    pub hit_out: &'a5 mut [u64],
    pub fallback: Option<&'a6 mut [u64]>,
}
/// Evaluates EXISTS / semi-hit over elements for each live parent.
pub fn unnest_semi(
    n_parents: u32,
    offsets: &[u32],
    parent_mask: Option<&[u64]>,
    elem_mask: Option<&[u64]>,
    poison: Option<&[u64]>,
    doc_valid: Option<&[u64]>,
    UnnestSemiArgs {
        hit_out,
        mut fallback,
    }: UnnestSemiArgs<'_, '_>,
) -> u32 {
    hit_out.fill(0);
    let mut n = 0u32;
    let mut p = next_elem(parent_mask, 0, n_parents);
    while p < n_parents {
        if poison.is_some() && opt_bit_at(poison, p) {
            if let Some(fb) = fallback.as_deref_mut() {
                fb[(p >> 6) as usize] |= 1u64 << (p & 63);
            }
        } else if opt_bit_at(doc_valid, p) {
            let from = offsets[p as usize];
            let to = offsets[(p + 1) as usize];
            if next_elem(elem_mask, from, to) < to {
                hit_out[(p >> 6) as usize] |= 1u64 << (p & 63);
                n += 1;
            }
        }
        p = next_elem(parent_mask, p + 1, n_parents);
    }
    n
}

/// Converts raw `u64` cells (bit-cast `f64`s) in place to signed integers of width `bits`,
/// marking failing parents in `poison`.
pub fn unnest_int_cells(
    offsets: &[u32],
    bits: i32,
    null_raises: bool,
    cells: &mut [u64],
    valid: Option<&[u64]>,
    poison: &mut [u64],
) {
    let mut p = 0u32;
    for (e_idx, cell) in cells.iter_mut().enumerate() {
        let e = e_idx as u32;
        let ok = if opt_bit_at(valid, e) {
            if bits == 0 {
                true
            } else if let Some(iv) = unnest_float_to_int(bits, f64::from_bits(*cell)) {
                *cell = iv as u64;
                true
            } else {
                false
            }
        } else {
            !null_raises
        };
        if ok {
            continue;
        }
        while offsets[(p + 1) as usize] <= e {
            p += 1;
        }
        poison[(p >> 6) as usize] |= 1u64 << (p & 63);
    }
}
