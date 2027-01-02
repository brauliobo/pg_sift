/// Bytes that must follow the last one a stream needs, so that whole vectors can be read.
pub const TF_PAD: usize = 64;
/// Frequencies are written in blocks of this many.
pub const TF_BLOCK: usize = 64;

pub(super) const ESCAPE: u8 = 15;
/// The frequency of nibble 0, and what an escape byte counts from.
pub(super) const NIBBLE_BASE: u8 = 2;
pub(super) const ESCAPE_BASE: u8 = ESCAPE + NIBBLE_BASE;

/// The stored frequencies of a term: a bit for each document with more than one occurrence, a nibble
/// for each such bit, and a byte for each nibble that is full.
#[derive(Copy, Clone, Debug)]
pub struct TfStreams<'a> {
    pub ones: &'a [u8],
    pub nibbles: &'a [u8],
    pub escapes: &'a [u8],
}

/// Where decoding goes on in each of the streams.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TfPosition {
    pub rank: u32,
    pub nibble: u32,
    pub escape: u32,
}

/// A run of frequencies to decode, for callers that have made sure of the padding themselves.
#[derive(Debug)]
pub struct TfRun {
    /// Room for whole blocks of [`TF_BLOCK`].
    pub frequencies: *mut u8,
    /// The streams, each with [`TF_PAD`] readable bytes after the last one that the run needs.
    pub ones: *const u8,
    pub nibbles: *const u8,
    pub escapes: *const u8,
    /// Moved to the frequency after the run.
    pub position: *mut TfPosition,
    pub count: u32,
}

/// Decodes a run of frequencies.
///
/// # Safety
/// The pointers of the run are what its fields say.
#[inline]
pub unsafe fn tf_decode_scalar(run: TfRun) {
    let TfRun { frequencies, ones, nibbles, escapes, position, count } = run;
    let total = count as usize;
    // SAFETY: the caller passes a valid position, leaves room for whole blocks and pads the streams.
    unsafe {
        let at = &mut *position;
        let freqs = core::slice::from_raw_parts_mut(frequencies, total.next_multiple_of(TF_BLOCK));
        let ones = core::slice::from_raw_parts(ones, (at.rank as usize + total).div_ceil(8) + TF_PAD);
        for (blk, out) in freqs.chunks_exact_mut(TF_BLOCK).enumerate() {
            let done = blk * TF_BLOCK;
            let rank = at.rank as usize + done;
            let mut more = ones[rank / 8..].first_chunk::<9>().map_or(0, |w| bits_of(w, rank % 8));
            out.fill(1);
            if total - done < TF_BLOCK {
                more &= (1 << (total - done)) - 1;
            }
            while more != 0 {
                let nibble = *nibbles.add(at.nibble as usize / 2) >> (at.nibble % 2 * 4) & ESCAPE;
                at.nibble += 1;
                let value = &mut out[more.trailing_zeros() as usize % TF_BLOCK];
                *value = nibble + NIBBLE_BASE;
                if nibble == ESCAPE {
                    *value = (*escapes.add(at.escape as usize)).saturating_add(ESCAPE_BASE);
                    at.escape += 1;
                }
                more &= more - 1;
            }
        }
        at.rank += count;
    }
}

/// The 64 bits that begin at bit `shift`, which is below 8.
#[inline(always)]
pub(super) const fn bits_of(bytes: &[u8; 9], shift: usize) -> u64 {
    let [a, b, c, d, e, f, g, h, last] = *bytes;
    u64::from_le_bytes([a, b, c, d, e, f, g, h]) >> shift | (last as u64) << 1 << (63 - shift)
}

/// Counts set bits in `bytes` over the bit range `[start, end)`.
fn count_bits_range(bytes: &[u8], start: usize, end: usize) -> u32 {
    if start >= end {
        return 0;
    }
    let first_byte = start / 8;
    let last_byte = (end - 1) / 8;
    if first_byte == last_byte {
        let lo = start & 7;
        let len = end - start;
        let mask = ((1_u16 << len) - 1) as u8;
        return ((bytes[first_byte] >> lo) & mask).count_ones();
    }
    let mut total = (bytes[first_byte] >> (start & 7)).count_ones();
    let mid = &bytes[first_byte + 1..last_byte];
    let (chunks, rem) = mid.as_chunks::<8>();
    for chunk in chunks {
        total += u64::from_le_bytes(*chunk).count_ones();
    }
    for &b in rem {
        total += b.count_ones();
    }
    let tail_bits = (end - 1) & 7;
    let tail_mask = (1_u16 << (tail_bits + 1)).wrapping_sub(1) as u8;
    total + (bytes[last_byte] & tail_mask).count_ones()
}

/// Counts nibbles equal to `0xF` in `bytes` over nibble indices `[start, end)`.
fn count_full_nibbles(bytes: &[u8], start: usize, end: usize) -> u32 {
    if start >= end {
        return 0;
    }
    let mut total = 0_u32;
    let mut i = start;
    if i & 1 != 0 {
        total += u32::from((bytes[i / 2] >> 4) == ESCAPE);
        i += 1;
    }
    let end_even = end & !1;
    if i < end_even {
        let mid = &bytes[i / 2..end_even / 2];
        let (chunks, rem) = mid.as_chunks::<8>();
        for chunk in chunks {
            let x = u64::from_le_bytes(*chunk);
            let eq = x & (x >> 1) & (x >> 2) & (x >> 3) & 0x1111_1111_1111_1111;
            total += eq.count_ones();
        }
        for &b in rem {
            total += u32::from((b & ESCAPE) == ESCAPE) + u32::from((b >> 4) == ESCAPE);
        }
    }
    if end & 1 != 0 {
        total += u32::from((bytes[end_even / 2] & ESCAPE) == ESCAPE);
    }
    total
}

/// The position after `count` more frequencies. Panics when a stream ends before its padding does.
pub(super) fn position_after(streams: TfStreams<'_>, at: TfPosition, count: usize) -> TfPosition {
    let start = at.rank as usize;
    let end = start + count;
    let ones = &streams.ones[..end.div_ceil(8) + TF_PAD];
    let set = count_bits_range(ones, start, end);
    let nib_start = at.nibble as usize;
    let nib_end = nib_start + set as usize;
    let nibbles = &streams.nibbles[..nib_end.div_ceil(2) + TF_PAD];
    let escape = at.escape + count_full_nibbles(nibbles, nib_start, nib_end);
    assert!(streams.escapes.len() >= escape as usize + TF_PAD, "the escape bytes end before their padding");
    TfPosition { rank: end as u32, nibble: at.nibble + set, escape }
}

/// For each byte value, which set bit each position takes; 0x80 where the bit is clear.
#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
pub const EXPAND: [[u8; 8]; 256] = {
    let mut table = [[0x80; 8]; 256];
    let mut value = 0;
    while value != 256 {
        let (mut bit, mut rank) = (0, 0);
        while bit != 8 {
            if value >> bit & 1 != 0 {
                table[value][bit] = rank;
                rank += 1;
            }
            bit += 1;
        }
        value += 1;
    }
    table
};
