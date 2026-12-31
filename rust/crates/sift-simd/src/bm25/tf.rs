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
    // SAFETY: the caller passes a valid position.
    let at = unsafe { &mut *position };
    let total = count as usize;
    for done in (0..total).step_by(TF_BLOCK) {
        // SAFETY: the caller leaves room for whole blocks and pads the streams.
        unsafe {
            let out = &mut *frequencies.add(done).cast::<[u8; TF_BLOCK]>();
            let rank = at.rank as usize + done;
            let mut more = bits_of(&*ones.add(rank / 8).cast(), rank % 8);
            *out = [1; TF_BLOCK];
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
    }
    at.rank += count;
}

/// The 64 bits that begin at bit `shift`, which is below 8.
#[inline(always)]
pub(super) const fn bits_of(bytes: &[u8; 9], shift: usize) -> u64 {
    let [a, b, c, d, e, f, g, h, last] = *bytes;
    u64::from_le_bytes([a, b, c, d, e, f, g, h]) >> shift | (last as u64) << 1 << (63 - shift)
}

/// The position after `count` more frequencies. Panics when a stream ends before its padding does.
pub(super) fn position_after(streams: TfStreams<'_>, at: TfPosition, count: usize) -> TfPosition {
    let end = at.rank as usize + count;
    let ones = &streams.ones[..end.div_ceil(8) + TF_PAD];
    let set = (at.rank as usize..end).filter(|rank| ones[rank / 8] >> (rank % 8) & 1 != 0).count() as u32;
    let nibbles = &streams.nibbles[..(at.nibble + set).div_ceil(2) as usize + TF_PAD];
    let full = |i: u32| nibbles[i as usize / 2] >> (i % 2 * 4) & ESCAPE == ESCAPE;
    let escape = at.escape + (at.nibble..at.nibble + set).filter(|&i| full(i)).count() as u32;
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
