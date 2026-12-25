//! Block-wise drivers of the vector kernels: `block` takes each full fixed-size block, `tail` the remaining elements.
//! They are `inline(always)`, so that they and their closures compile with the target features of the calling kernel.

#[inline(always)]
pub(crate) fn map_chunks<S, D, R, const N: usize>(
    src: &[S],
    dst: &mut [D],
    mut block: impl FnMut(&[S; N], &mut [D; N]),
    tail: impl FnOnce(&[S], &mut [D]) -> R,
) -> R {
    let n = src.len().min(dst.len());
    let (src, src_rest) = src[..n].as_chunks::<N>();
    let (dst, dst_rest) = dst[..n].as_chunks_mut::<N>();
    for (s, d) in src.iter().zip(dst) {
        block(s, d);
    }
    tail(src_rest, dst_rest)
}

#[inline(always)]
pub(crate) fn zip_chunks<D, A, B, const N: usize>(
    dst: &mut [D],
    a: &[A],
    b: &[B],
    mut block: impl FnMut(&mut [D; N], &[A; N], &[B; N]),
    tail: impl FnOnce(&mut [D], &[A], &[B]),
) {
    let n = dst.len().min(a.len()).min(b.len());
    let (dst, dst_rest) = dst[..n].as_chunks_mut::<N>();
    let (a, a_rest) = a[..n].as_chunks::<N>();
    let (b, b_rest) = b[..n].as_chunks::<N>();
    for ((d, a), b) in dst.iter_mut().zip(a).zip(b) {
        block(d, a, b);
    }
    tail(dst_rest, a_rest, b_rest);
}

/// One result word per 64 rows of `v`: `block` fills the words of the full groups, `tail` the last partial one.
#[inline(always)]
pub(crate) fn word_blocks<T>(
    v: &[T],
    out: &mut [u64],
    mut block: impl FnMut(&[T; 64], &mut u64),
    tail: impl FnOnce(&[T], &mut [u64]),
) {
    let words = v.len().div_ceil(64).min(out.len());
    let (groups, _) = v.as_chunks::<64>();
    let full = groups.len().min(words);
    for (rows, slot) in groups.iter().zip(&mut out[..full]) {
        block(rows, slot);
    }
    if full < words {
        tail(&v[full * 64..], &mut out[full..words]);
    }
}

/// Joins the `L`-bit masks of the lane groups of 64 rows into one word.
#[inline(always)]
pub(crate) fn lanes_word<T, const L: usize>(
    rows: &[T; 64],
    mut mask: impl FnMut(&[T; L]) -> u64,
) -> u64 {
    let mut word = 0u64;
    for (k, lanes) in rows.as_chunks::<L>().0.iter().enumerate() {
        word |= mask(lanes) << (k * L);
    }
    word
}
