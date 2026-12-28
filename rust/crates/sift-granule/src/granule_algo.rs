//! Safe granule bitmask, sorted-dictionary search/matching, array-layout prefix-sum,
//! and string-dictionary encoding helpers.

use core::cmp::Ordering;

/// Inverts the lowest `n` bits of `bits` and masks off unused tail bits (`cfs_invert_impl`).
pub fn invert_bits(bits: &mut [u64], n: u32) {
    let nw = (n as usize).div_ceil(64).min(bits.len());
    for w in &mut bits[..nw] {
        *w = !*w;
    }
    let rem = n & 63;
    let last = (n >> 6) as usize;
    if rem != 0 && last < nw {
        bits[last] &= (1u64 << rem) - 1;
    }
}

/// Returns `true` when bit `rank` is set in `live` (or `live` is `None`).
#[inline]
pub fn bitmap_rank_set(live: Option<&[u64]>, rank: usize) -> bool {
    match live {
        None => true,
        Some(words) => words
            .get(rank >> 6)
            .is_some_and(|&w| ((w >> (rank & 63)) & 1) != 0),
    }
}

/// Computes worst-case FSST decode buffer capacity for the live ranks in `live`.
pub fn fsst_live_decode_cap(live: &[u64], clen: &[i64], raw_bytes: u64, slack: u64) -> u64 {
    let mut cap = 0u64;
    for (w, &word) in live.iter().enumerate() {
        let mut bits = word;
        while bits != 0 {
            let k = (w << 6) + (bits.trailing_zeros() as usize);
            if k < clen.len() {
                cap = cap.saturating_add(8u64.saturating_mul(clen[k] as u64));
            }
            bits &= bits - 1;
        }
    }
    cap.min(raw_bytes).saturating_add(slack)
}

/// Binary searches a sorted dictionary `(bytes, off[0..=n])` for the first code
/// whose string is `>= needle`.
pub fn dict_lower_bound(bytes: &[u8], off: &[u32], n: u32, needle: &[u8]) -> u32 {
    let mut lo = 0u32;
    let mut hi = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let o0 = off[mid as usize] as usize;
        let o1 = off[mid as usize + 1] as usize;
        if bytes[o0..o1] < *needle {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Looks up `needle` in a sorted dictionary `(bytes, off[0..=n])`, returning its
/// exact code if present.
pub fn dict_lookup_exact(bytes: &[u8], off: &[u32], n: u32, needle: &[u8]) -> Option<u32> {
    let c = dict_lower_bound(bytes, off, n, needle);
    if c < n {
        let o0 = off[c as usize] as usize;
        let o1 = off[c as usize + 1] as usize;
        if &bytes[o0..o1] == needle {
            return Some(c);
        }
    }
    None
}

/// Sets bits `[from, to)` in `bits`.
#[inline]
pub fn dict_set_code_range(bits: &mut [u64], from: u32, to: u32) {
    for c in from..to {
        let w = (c >> 6) as usize;
        if w < bits.len() {
            bits[w] |= 1u64 << (c & 63);
        }
    }
}

/// Marks every dictionary code matching any string in `needles` inside `bits`,
/// using binary search for small needle sets and sort-merge for larger sets.
pub fn dict_set_equal_codes(
    bits: &mut [u64],
    needles: &[&[u8]],
    bytes: &[u8],
    off: &[u32],
    n: u32,
) {
    let m = needles.len();
    if m <= 8 || (m as u64) * 16 < n as u64 {
        for &needle in needles {
            if let Some(c) = dict_lookup_exact(bytes, off, n, needle) {
                dict_set_code_range(bits, c, c + 1);
            }
        }
        return;
    }
    let mut sorted: Vec<&[u8]> = needles.to_vec();
    sorted.sort_unstable();
    let mut j = 0usize;
    for c in 0..n {
        if j >= sorted.len() {
            break;
        }
        let o0 = off[c as usize] as usize;
        let o1 = off[c as usize + 1] as usize;
        let entry = &bytes[o0..o1];
        while j < sorted.len() {
            match entry.cmp(sorted[j]) {
                Ordering::Greater => j += 1,
                Ordering::Equal => {
                    dict_set_code_range(bits, c, c + 1);
                    break;
                }
                Ordering::Less => break,
            }
        }
    }
}

/// Builds per-parent array `lengths`, `offsets`, and 64-row `blocks` prefix sums
/// from `(lens, isnull)`. Returns `Ok(total_elems)` or `Err((row, bad_len, acc))`.
pub fn array_layout_from_lengths(
    lens: &[i64],
    isnull: &[bool],
    lengths: &mut [u32],
    offsets: &mut [u32],
    blocks: &mut [u32],
) -> Result<u32, (usize, i64, u32)> {
    let nu = lens.len().min(isnull.len());
    let nblocks = nu.div_ceil(64) + 1;
    let mut acc = 0u32;
    offsets[0] = 0;
    for i in 0..nu {
        if (i & 63) == 0 {
            blocks[i >> 6] = acc;
        }
        let l = if isnull[i] { 0 } else { lens[i] };
        if l < 0 || l > i64::from(u32::MAX - acc) {
            return Err((i, l, acc));
        }
        let lu = l as u32;
        acc += lu;
        lengths[i] = lu;
        offsets[i + 1] = acc;
    }
    blocks[nblocks - 1] = acc;
    Ok(acc)
}

/// Marks the lowest `n` bits of `doc_valid` as valid (preserving existing bits in partial tail word).
pub fn set_doc_valid_all(doc_valid: &mut [u64], n: usize) {
    let full_w = n >> 6;
    for w in doc_valid.iter_mut().take(full_w) {
        *w = u64::MAX;
    }
    let rem = n & 63;
    if rem != 0 && full_w < doc_valid.len() {
        doc_valid[full_w] |= (1u64 << rem) - 1;
    }
}

/// Builds dense (all-valid) array layout prefix sums from decoded `vals[..n]`.
pub fn array_layout_from_dense_vals(
    vals: &[i64],
    n: usize,
    doc_valid: Option<&mut [u64]>,
    lengths: &mut [u32],
    offsets: &mut [u32],
    blocks: &mut [u32],
) -> Result<u32, (usize, i64, u32)> {
    if let Some(dv) = doc_valid {
        set_doc_valid_all(dv, n);
    }
    let nwords = n.div_ceil(64);
    let mut acc = 0u32;
    offsets[0] = 0;
    for (b, blk_slot) in blocks.iter_mut().enumerate().take(nwords) {
        *blk_slot = acc;
        let base = b << 6;
        let end = (base + 64).min(n);
        for (i, &l) in vals[base..end].iter().enumerate() {
            let row = base + i;
            if l < 0 || l > i64::from(u32::MAX - acc) {
                return Err((row, l, acc));
            }
            let lu = l as u32;
            acc += lu;
            lengths[row] = lu;
            offsets[row + 1] = acc;
        }
    }
    blocks[nwords] = acc;
    Ok(acc)
}

/// Sums string lengths across non-null rows.
pub fn str_total_bytes(slens: &[u32], isnull: Option<&[bool]>) -> u64 {
    match isnull {
        None => slens.iter().map(|&l| l as u64).sum(),
        Some(nu) => slens
            .iter()
            .zip(nu.iter())
            .filter_map(|(&l, &is_n)| (!is_n).then_some(l as u64))
            .sum(),
    }
}

/// Counts non-null strings and returns `None` if any non-null string exceeds `max_len`.
pub fn count_nonnull_under_limit(
    slens: &[u32],
    isnull: Option<&[bool]>,
    max_len: u32,
) -> Option<usize> {
    let mut nn = 0usize;
    for (i, &l) in slens.iter().enumerate() {
        if isnull.is_none_or(|nu| !nu[i]) {
            if l > max_len {
                return None;
            }
            nn += 1;
        }
    }
    Some(nn)
}

/// Maps dense non-null dictionary codes through sorted `rank` into per-row `row_codes`.
pub fn assign_dict_row_codes(
    isnull: Option<&[bool]>,
    code: &[u32],
    rank: &[u32],
    row_codes: &mut [u32],
) {
    let mut k = 0usize;
    for (i, dst) in row_codes.iter_mut().enumerate() {
        if isnull.is_some_and(|nu| nu[i]) {
            *dst = 0;
        } else {
            *dst = rank[code[k] as usize];
            k += 1;
        }
    }
}

#[cold]
#[inline(never)]
fn sparse_vals_overflow(
    vals: &[i64],
    mut k: usize,
    base: usize,
    count: usize,
    mut w: u64,
    mut acc: u32,
) -> (usize, i64, u32) {
    for j in 0..count {
        if (w & 1) != 0 {
            let l = vals[k];
            k += 1;
            if (l as u64) > u64::from(u32::MAX - acc) {
                return (base + j, l, acc);
            }
            acc += l as u32;
        }
        w >>= 1;
    }
    (base, 0, acc)
}

/// Builds sparse (nullable) array layout prefix sums from decoded non-null `vals`
/// and 8-byte-padded validity bitmap bytes `validity_bytes`.
pub fn array_layout_from_sparse_vals(
    vals: &[i64],
    validity_bytes: &[u8],
    n: usize,
    mut doc_valid: Option<&mut [u64]>,
    lengths: &mut [u32],
    offsets: &mut [u32],
    blocks: &mut [u32],
) -> Result<u32, (usize, i64, u32)> {
    let nwords = n.div_ceil(64);
    let mut acc = 0u32;
    let mut k = 0usize;
    offsets[0] = 0;
    for b in 0..nwords {
        let base = b << 6;
        let count = (n - base).min(64);
        let off = b * 8;
        let raw_word = u64::from_ne_bytes([
            validity_bytes[off],
            validity_bytes[off + 1],
            validity_bytes[off + 2],
            validity_bytes[off + 3],
            validity_bytes[off + 4],
            validity_bytes[off + 5],
            validity_bytes[off + 6],
            validity_bytes[off + 7],
        ]);
        let word = if count < 64 {
            raw_word & ((1u64 << count) - 1)
        } else {
            raw_word
        };
        if let Some(ref mut dv) = doc_valid {
            dv[b] |= word;
        }
        blocks[b] = acc;
        if word == 0 {
            lengths[base..base + count].fill(0);
            offsets[base + 1..base + count + 1].fill(acc);
        } else if word == u64::MAX {
            let blk_vals = &vals[k..k + 64];
            let lens_blk = &mut lengths[base..base + 64];
            let offs_blk = &mut offsets[base + 1..base + 65];
            let (in_q, _) = blk_vals.as_chunks::<4>();
            let (len_q, _) = lens_blk.as_chunks_mut::<4>();
            let (off_q, _) = offs_blk.as_chunks_mut::<4>();
            let mut acc64 = u64::from(acc);
            let mut or_bad = 0u64;
            for ((src, ldst), odst) in in_q.iter().zip(len_q).zip(off_q) {
                let (v0, v1, v2, v3) = (src[0] as u64, src[1] as u64, src[2] as u64, src[3] as u64);
                or_bad |= (v0 | v1 | v2 | v3) >> 32;
                let (u0, u1, u2, u3) = (v0 as u32, v1 as u32, v2 as u32, v3 as u32);
                ldst[0] = u0;
                ldst[1] = u1;
                ldst[2] = u2;
                ldst[3] = u3;
                let p01 = u64::from(u0) + u64::from(u1);
                let p23 = u64::from(u2) + u64::from(u3);
                let r1 = acc64 + p01;
                odst[0] = (acc64 + u64::from(u0)) as u32;
                odst[1] = r1 as u32;
                odst[2] = (r1 + u64::from(u2)) as u32;
                acc64 += p01 + p23;
                odst[3] = acc64 as u32;
            }
            if or_bad != 0 || acc64 > u64::from(u32::MAX) {
                return Err(sparse_vals_overflow(vals, k, base, 64, word, acc));
            }
            acc = acc64 as u32;
            k += 64;
        } else {
            let pop = word.count_ones() as usize;
            let blk_vals = &vals[k..k + pop];
            let mut tmp = [0u32; 64];
            let mut or_bad = 0u64;
            for (dst, &v) in tmp[..pop].iter_mut().zip(blk_vals) {
                let vu = v as u64;
                or_bad |= vu >> 32;
                *dst = vu as u32;
            }
            let lens_blk = &mut lengths[base..base + count];
            let offs_blk = &mut offsets[base + 1..base + count + 1];
            let mut acc64 = u64::from(acc);
            let mut idx = 0usize;
            let mut w = word;
            for (len_slot, off_slot) in lens_blk.iter_mut().zip(offs_blk.iter_mut()) {
                let bit = (w & 1) as usize;
                let lu = tmp[idx & 63] & 0u32.wrapping_sub(bit as u32);
                idx += bit;
                w >>= 1;
                acc64 += u64::from(lu);
                *len_slot = lu;
                *off_slot = acc64 as u32;
            }
            if or_bad != 0 || acc64 > u64::from(u32::MAX) {
                return Err(sparse_vals_overflow(vals, k, base, count, word, acc));
            }
            acc = acc64 as u32;
            k += pop;
        }
    }
    blocks[nwords] = acc;
    Ok(acc)
}

/// Counts set bits in the lowest `nrows` bits of an 8-byte-padded bitmap slice.
pub fn bitmap_popcount_rows(bm: &[u8], nrows: usize) -> u32 {
    let mut n = 0u32;
    let mut w = 0usize;
    while w * 64 < nrows {
        let off = w * 8;
        let mut word = u64::from_ne_bytes([
            bm[off],
            bm[off + 1],
            bm[off + 2],
            bm[off + 3],
            bm[off + 4],
            bm[off + 5],
            bm[off + 6],
            bm[off + 7],
        ]);
        let rem = nrows - w * 64;
        if rem < 64 {
            word &= (1u64 << rem) - 1;
        }
        n += word.count_ones();
        w += 1;
    }
    n
}

/// Validates strictly ascending key-present row indices within `0..nrows`.
/// Returns `Err(bad_index)` on first invalid entry.
pub fn validate_key_present_rows(rows: &[u16], nrows: usize) -> Result<(), usize> {
    for (i, &r) in rows.iter().enumerate() {
        if (r as usize) >= nrows || (i > 0 && r <= rows[i - 1]) {
            return Err(i);
        }
    }
    Ok(())
}

/// Classification of an integer column for skip-index exact/bitset64 generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SkipIntCompact {
    Empty,
    Bitset64 { base: i64, bits: u64 },
    ExactSet(Vec<u64>),
    TooMany,
}

/// Analyzes an integer column slice for `SIFT_SKIP_INT_BITSET64` or `SIFT_SKIP_EXACT_SET`.
pub fn analyze_skip_int_col(
    vals: &[i64],
    isnull: Option<&[bool]>,
    span_limit: u64,
    exact_max: usize,
) -> SkipIntCompact {
    let mut min_v = i64::MAX;
    let mut max_v = i64::MIN;
    let mut any = false;
    for (r, &v) in vals.iter().enumerate() {
        if isnull.is_some_and(|nu| nu[r]) {
            continue;
        }
        any = true;
        if v < min_v {
            min_v = v;
        }
        if v > max_v {
            max_v = v;
        }
    }
    if !any {
        return SkipIntCompact::Empty;
    }
    if (max_v as u64).wrapping_sub(min_v as u64) < span_limit {
        let mut bits = 0u64;
        for (r, &v) in vals.iter().enumerate() {
            if isnull.is_some_and(|nu| nu[r]) {
                continue;
            }
            let d = (v as u64).wrapping_sub(min_v as u64);
            bits |= 1u64 << d;
        }
        return SkipIntCompact::Bitset64 { base: min_v, bits };
    }
    let mut uniq = Vec::with_capacity(exact_max);
    for (r, &v) in vals.iter().enumerate() {
        if isnull.is_some_and(|nu| nu[r]) {
            continue;
        }
        if !uniq.contains(&v) {
            if uniq.len() < exact_max {
                uniq.push(v);
            } else {
                return SkipIntCompact::TooMany;
            }
        }
    }
    uniq.sort_unstable();
    SkipIntCompact::ExactSet(uniq.into_iter().map(|x| x as u64).collect())
}

/// Extracts unique 3-byte trigrams from `s` into `(tri_tab, tris, nt)`, returning
/// `false` if saturation limit `saturate` is reached.
pub fn collect_str_trigrams(
    s: &[u8],
    tri_tab: &mut [u32],
    tris: &mut [u32],
    nt: &mut usize,
    saturate: usize,
) -> bool {
    if s.len() < 3 || tri_tab.is_empty() {
        return true;
    }
    let mask = tri_tab.len() - 1;
    for w in s.windows(3) {
        let t = (((w[0] as u32) << 16) | ((w[1] as u32) << 8) | (w[2] as u32)) + 1;
        let mut at = (t.wrapping_mul(0x9E37_79B1) >> 17) as usize & mask;
        while tri_tab[at] != 0 && tri_tab[at] != t {
            at = (at + 1) & mask;
        }
        if tri_tab[at] == 0 {
            if *nt == saturate {
                return false;
            }
            tri_tab[at] = t;
            tris[*nt] = t - 1;
            *nt += 1;
        }
    }
    true
}

/// Inserts a non-zero hash `h` into a generation-stamped open-addressing hash table.
/// Returns `true` if `h` is newly inserted for generation `cur_g`.
#[inline]
pub fn skip_gen_tab_insert(tab: &mut [u64], tgen: &mut [u32], cur_g: u32, h: u64) -> bool {
    let mask = tab.len() - 1;
    let mut at = ((h >> 40) as usize) & mask;
    while tgen[at] == cur_g && tab[at] != h {
        at = (at + 1) & mask;
    }
    if tgen[at] != cur_g {
        tgen[at] = cur_g;
        tab[at] = h;
        true
    } else {
        false
    }
}
