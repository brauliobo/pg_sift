//! Result bit words of the scalar kernels: one bit per row, 64 rows per word.

#[inline(always)]
pub(crate) fn pack_word(hits: impl Iterator<Item = bool>) -> u64 {
    let mut word = 0u64;
    for (j, hit) in hits.enumerate() {
        word |= u64::from(hit) << j;
    }
    word
}

#[inline(always)]
pub(crate) fn scalar_words<T: Copy>(v: &[T], out: &mut [u64], pred: impl Fn(T) -> bool) {
    let n = v.len();
    let words = n.div_ceil(64).min(out.len());
    for (w, slot) in out[..words].iter_mut().enumerate() {
        let mut word = 0u64;
        for (j, &x) in v[w * 64..n.min(w * 64 + 64)].iter().enumerate() {
            word |= u64::from(pred(x)) << j;
        }
        *slot = word;
    }
}
