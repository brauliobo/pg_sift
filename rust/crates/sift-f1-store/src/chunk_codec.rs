#![forbid(unsafe_code)]

//! Safe slice-based Format 1 chunk payload codecs (`istr_split`, `bitmap_count`,
//! FOR full/selective decoding) drained from `flip2_f1/chunk.rs`.

/// Splits an inline string chunk payload into `(prefix_blob, string_list)`.
#[inline]
#[must_use]
pub fn istr_split_slice(payload: &[u8]) -> Option<(&[u8], &[u8])> {
    if payload.len() < 8 {
        return None;
    }
    let plen = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    let zero = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    if zero != 0 || plen == 0 || !plen.is_multiple_of(8) || plen + 16 > payload.len() {
        return None;
    }
    Some((&payload[8..8 + plen], &payload[8 + plen..]))
}

/// Counts set bits in the first `n` bits of `words`.
#[must_use]
pub fn bitmap_count_words(words: &[u64], n: u32) -> u32 {
    if n == 0 || words.is_empty() {
        return 0;
    }
    let full = (n / 64) as usize;
    let rem = n % 64;
    let mut cnt = 0u32;
    for (w, &word) in words.iter().enumerate() {
        let masked = if w == full {
            word & ((1u64 << rem) - 1)
        } else {
            word
        };
        cnt += masked.count_ones();
    }
    cnt
}

/// Decodes a FOR-encoded integer array (`8`, `16`, `32`, or `64` bit deltas from `base`) into `dst`.
pub fn decode_for_i64(payload: &[u8], bits: u8, base: i64, dst: &mut [i64]) {
    match bits {
        8 => {
            for (d, &b) in dst.iter_mut().zip(payload) {
                *d = base.wrapping_add(i64::from(b));
            }
        }
        16 => {
            for (d, ch) in dst.iter_mut().zip(payload.chunks_exact(2)) {
                let v = u16::from_le_bytes([ch[0], ch[1]]);
                *d = base.wrapping_add(i64::from(v));
            }
        }
        32 => {
            for (d, ch) in dst.iter_mut().zip(payload.chunks_exact(4)) {
                let v = u32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]);
                *d = base.wrapping_add(i64::from(v));
            }
        }
        _ => {
            for (d, ch) in dst.iter_mut().zip(payload.chunks_exact(8)) {
                let v =
                    u64::from_le_bytes([ch[0], ch[1], ch[2], ch[3], ch[4], ch[5], ch[6], ch[7]]);
                *d = base.wrapping_add(v as i64);
            }
        }
    }
}

/// Selectively decodes indices `idx` of a FOR-encoded integer array into `dst`.
pub fn decode_for_sel_i64(payload: &[u8], bits: u8, base: i64, idx: &[u32], dst: &mut [i64]) {
    match bits {
        8 => {
            for (d, &pos) in dst.iter_mut().zip(idx) {
                *d = base.wrapping_add(i64::from(payload[pos as usize]));
            }
        }
        16 => {
            for (d, &pos) in dst.iter_mut().zip(idx) {
                let o = (pos as usize) * 2;
                let v = u16::from_le_bytes([payload[o], payload[o + 1]]);
                *d = base.wrapping_add(i64::from(v));
            }
        }
        32 => {
            for (d, &pos) in dst.iter_mut().zip(idx) {
                let o = (pos as usize) * 4;
                let v = u32::from_le_bytes([
                    payload[o],
                    payload[o + 1],
                    payload[o + 2],
                    payload[o + 3],
                ]);
                *d = base.wrapping_add(i64::from(v));
            }
        }
        _ => {
            for (d, &pos) in dst.iter_mut().zip(idx) {
                let o = (pos as usize) * 8;
                let b = &payload[o..o + 8];
                let v = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                *d = base.wrapping_add(v as i64);
            }
        }
    }
}
