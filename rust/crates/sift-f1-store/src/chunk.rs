#![forbid(unsafe_code)]

//! The chunk of one leaf in a unit of Format 1: its parser, and its decoders.

use crate::abi_consts::{
    SIFT_COLC_KINDS, SIFT_COLC_NULLS, SIFT_COLC_OVF, SIFT_COLC_TAGS, SIFT_COLENC_CC, SIFT_COLENC_CONST,
    SIFT_COLENC_FOR, SIFT_COLENC_ISTR, SIFT_COLENC_PACK, SIFT_COLENC_STRS,
};
use crate::chunk_codec::{decode_for_i64, decode_for_sel_i64, istr_split_slice};
use crate::chunk_enc::{ChunkZoneSummary, istr_zone_slice, words_of, zone_jnull, zone_keys_slice};
use sift_abi::col::{
    SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_JNULL, SIFT_COLTAG_MAX, SIFT_COLTAG_NUMBER, SIFT_COLTAG_OVF_MAX,
    SIFT_COLTAG_STRING, SIFT_COLTAG_UNKNOWN,
};
use sift_codec::{CcChunk, decode_strs, f8_from_key};
use sift_host::{Host, SiftError};

const HEAD: usize = 16;
const MAX_CHUNK_ROWS: u32 = 1 << 28;
const TAGS: usize = SIFT_COLTAG_MAX as usize + 1;
const KINDS_ALLOWED: u8 =
    (1 << SIFT_COLTAG_STRING) | (1 << SIFT_COLTAG_NUMBER) | (1 << SIFT_COLTAG_BOOLEAN) | (1 << SIFT_COLTAG_JNULL);

/// One bit for each row, as stored. A chunk without the bitmap has an empty one, in which no bit is set.
#[derive(Copy, Clone, Debug, Default)]
pub struct Bitmap<'b>(&'b [[u8; 8]]);

impl<'b> Bitmap<'b> {
    /// The bitmap over the start of `raw`, and the bytes after it.
    fn split(raw: &'b [u8], rows: u32) -> Option<(Self, &'b [u8])> {
        let (bits, rest) = raw.split_at_checked(words_of(rows) * 8)?;
        Some((Self(bits.as_chunks().0), rest))
    }

    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    #[must_use]
    pub fn get(self, row: u32) -> bool {
        (self.word(row as usize / 64) >> (row % 64)) & 1 != 0
    }

    #[inline]
    #[must_use]
    pub fn word(self, at: usize) -> u64 {
        self.0.get(at).map_or(0, |word| u64::from_le_bytes(*word))
    }

    #[inline]
    pub fn words(self) -> impl Iterator<Item = u64> + 'b {
        self.0.iter().map(|word| u64::from_le_bytes(*word))
    }

    /// The words as stored.
    #[must_use]
    pub const fn stored(self) -> &'b [[u8; 8]] {
        self.0
    }

    #[must_use]
    pub fn count(self) -> usize {
        self.words().map(|word| word.count_ones() as usize).sum()
    }

    /// The rows whose bit is set, in order.
    pub fn rows(self) -> impl Iterator<Item = usize> + 'b {
        self.words().enumerate().flat_map(|(at, word)| {
            core::iter::successors((word != 0).then_some(word), |w| Some(w & (w - 1)).filter(|&w| w != 0))
                .map(move |w| at * 64 + w.trailing_zeros() as usize)
        })
    }

    /// The words, or `None` for a chunk without the bitmap.
    #[must_use]
    pub fn to_words(self) -> Option<Vec<u64>> {
        (!self.is_empty()).then(|| self.words().collect())
    }

    fn overlaps(self, other: Self) -> bool {
        self.words().zip(other.words()).any(|(a, b)| a & b != 0)
    }

    fn within(self, other: Self) -> bool {
        self.words().enumerate().all(|(at, word)| word & !other.word(at) == 0)
    }

    /// No bit is set past the last row.
    fn ends_at(self, rows: u32) -> bool {
        rows.is_multiple_of(64) || self.word(rows as usize / 64) >> (rows % 64) == 0
    }
}

/// A parsed chunk. It borrows the bytes of its unit.
#[derive(Copy, Clone, Debug, Default)]
pub struct Chunk<'b> {
    pub enc: u8,
    pub bits: u8,
    /// Which of the optional parts the chunk stores, as `SIFT_COLC_*`.
    pub flags: u8,
    /// The number of values.
    pub n: u32,
    pub base: i64,
    pub nulls: Bitmap<'b>,
    pub ovf: Bitmap<'b>,
    tags: &'b [u8],
    pub kmask: u8,
    kinds: [Bitmap<'b>; TAGS],
    pub payload: &'b [u8],
}

#[must_use]
pub const fn codec_valid(enc: u8, bits: u8) -> bool {
    match enc {
        SIFT_COLENC_CONST | SIFT_COLENC_CC | SIFT_COLENC_STRS | SIFT_COLENC_ISTR => bits == 0,
        SIFT_COLENC_FOR => matches!(bits, 8 | 16 | 32 | 64),
        SIFT_COLENC_PACK => bits >= 1 && bits <= 31 && bits != 8 && bits != 16,
        _ => false,
    }
}

/// The payload of `n` values of `bits` bits, for the encodings whose length follows from them.
#[must_use]
pub const fn payload_bytes(enc: u8, bits: u8, n: u32) -> usize {
    match enc {
        SIFT_COLENC_CONST => 0,
        SIFT_COLENC_FOR => n as usize * (bits as usize / 8),
        _ => words_of(n) * 8 * bits as usize,
    }
}

/// The bytes that store the types of `tags` values.
#[must_use]
pub const fn tags_bytes(tags: usize) -> usize {
    tags.div_ceil(2).next_multiple_of(8)
}

const fn nibble(tags: &[u8], at: usize) -> u8 {
    (tags[at / 2] >> (at % 2 * 4)) & 0xF
}

fn unpack(payload: &[u8], bits: u8, at: usize) -> u32 {
    let bit = at * bits as usize;
    let rest = &payload[bit / 8..];
    let word = match rest.first_chunk::<8>() {
        Some(word) => u64::from_le_bytes(*word),
        None => rest.iter().rev().fold(0, |word, &byte| word << 8 | u64::from(byte)),
    };
    ((word >> (bit % 8)) & ((1 << bits) - 1)) as u32
}

fn clear_nulls<T: Copy>(nulls: Bitmap<'_>, dst: &mut [T], null: T) {
    for (mut word, dst) in nulls.words().zip(dst.chunks_mut(64)) {
        while word != 0 {
            dst[word.trailing_zeros() as usize] = null;
            word &= word - 1;
        }
    }
}

impl<'b> Chunk<'b> {
    /// The chunk in `raw`, or `None` when the bytes break a rule of the format.
    #[must_use]
    pub fn parse(raw: &'b [u8]) -> Option<Self> {
        let (head, mut rest) = raw.split_first_chunk::<HEAD>()?;
        let [enc, bits, flags, _, n0, n1, n2, n3, base @ ..] = *head;
        let mut chunk = Self {
            enc,
            bits,
            flags,
            n: u32::from_le_bytes([n0, n1, n2, n3]),
            base: i64::from_le_bytes(base),
            ..Self::default()
        };
        let has = |flag| flags & flag != 0;
        if flags & !(SIFT_COLC_NULLS | SIFT_COLC_OVF | SIFT_COLC_TAGS | SIFT_COLC_KINDS) != 0
            || has(SIFT_COLC_OVF) && !has(SIFT_COLC_NULLS)
            || has(SIFT_COLC_TAGS) && !has(SIFT_COLC_OVF)
            || !codec_valid(enc, bits)
            || chunk.n > MAX_CHUNK_ROWS
        {
            return None;
        }
        if has(SIFT_COLC_NULLS) {
            (chunk.nulls, rest) = Bitmap::split(rest, chunk.n)?;
        }
        if has(SIFT_COLC_OVF) {
            (chunk.ovf, rest) = Bitmap::split(rest, chunk.n)?;
        }
        if has(SIFT_COLC_TAGS) {
            (chunk.tags, rest) = rest.split_at_checked(tags_bytes(chunk.ovf.count()))?;
        }
        if has(SIFT_COLC_KINDS) {
            let (mask, after) = rest.split_first_chunk::<8>()?;
            let [kmask, 0, 0, 0, 0, 0, 0, 0] = *mask else { return None };
            if kmask == 0 || kmask & !KINDS_ALLOWED != 0 {
                return None;
            }
            (chunk.kmask, rest) = (kmask, after);
            for tag in (0..TAGS).filter(|tag| kmask >> tag & 1 != 0) {
                (chunk.kinds[tag], rest) = Bitmap::split(rest, chunk.n)?;
            }
        }
        chunk.payload = match enc {
            SIFT_COLENC_CC | SIFT_COLENC_STRS | SIFT_COLENC_ISTR => {
                (!rest.is_empty() && rest.len().is_multiple_of(8) && chunk.n > 0).then_some(rest)?
            }
            _ => rest.get(..payload_bytes(enc, bits, chunk.n))?,
        };
        if enc == SIFT_COLENC_ISTR {
            istr_split_slice(chunk.payload)?;
        }
        chunk.is_consistent().then_some(chunk)
    }

    fn is_consistent(&self) -> bool {
        let tagged = self.ovf.count();
        let tags_fit = |(at, tag): (usize, u8)| if at < tagged { tag <= SIFT_COLTAG_OVF_MAX } else { tag == 0 };
        let nibbles = (0..self.tags.len() * 2).map(|at| nibble(self.tags, at));
        self.nulls.ends_at(self.n)
            && self.ovf.ends_at(self.n)
            && self.ovf.within(self.nulls)
            && nibbles.enumerate().all(tags_fit)
            && (0..TAGS).filter(|&tag| !self.kinds[tag].is_empty()).all(|tag| self.is_kind_consistent(tag))
    }

    fn is_kind_consistent(&self, tag: usize) -> bool {
        let rows = self.kinds[tag];
        let of_nulls = tag == SIFT_COLTAG_JNULL as usize;
        rows.ends_at(self.n)
            && !rows.overlaps(self.ovf)
            && (if of_nulls { rows.within(self.nulls) } else { !rows.overlaps(self.nulls) })
            && !self.kinds[..tag].iter().any(|other| rows.overlaps(*other))
            && rows.words().any(|word| word != 0)
    }

    /// The rows whose value has the type `tag`, for the types that are not kept beside an overflow.
    #[must_use]
    pub fn kind(&self, tag: u8) -> Bitmap<'b> {
        self.kinds.get(tag as usize).copied().unwrap_or_default()
    }

    /// The chunk with `codes` of 32 bits, as bytes, in the place of its texts.
    #[must_use]
    pub const fn with_codes<'c>(self, codes: &'c [u8]) -> Chunk<'c>
    where
        'b: 'c,
    {
        Chunk { enc: SIFT_COLENC_FOR, bits: 32, base: 0, payload: codes, ..self }
    }

    fn corrupt(what: &str) -> SiftError {
        SiftError::corrupt_data(format!("invalid column chunk: {what}"))
    }

    fn packed<H: Host>(&self, verify: bool, host: &H) -> Result<CcChunk<'b>, SiftError> {
        CcChunk::open_rows(self.payload, verify, self.n, host)
    }

    /// The offsets and the bytes of the texts of the chunk.
    pub fn texts<H: Host>(&self, host: &H) -> Result<(Vec<u32>, Vec<u8>), SiftError> {
        let texts = match self.enc {
            SIFT_COLENC_STRS => self.payload,
            SIFT_COLENC_ISTR => {
                istr_split_slice(self.payload).ok_or_else(|| Self::corrupt("the inline text payload is malformed"))?.1
            }
            enc => return Err(Self::corrupt(&format!("encoding {enc} holds no strings"))),
        };
        decode_strs(texts, self.n, host)
    }

    /// The prefixes of the inline texts, or `None` when the chunk has none.
    pub fn text_prefixes<H: Host>(&self, host: &H) -> Result<Option<CcChunk<'b>>, SiftError> {
        if self.enc != SIFT_COLENC_ISTR {
            return Ok(None);
        }
        istr_split_slice(self.payload).map(|(pre, _)| CcChunk::open_rows(pre, false, self.n, host)).transpose()
    }

    /// Writes the key of each value, 0 for a null. The key of a text is its length.
    pub fn keys_into<H: Host>(&self, host: &H, dst: &mut [i64]) -> Result<(), SiftError> {
        let dst = &mut dst[..self.n as usize];
        match self.enc {
            SIFT_COLENC_STRS | SIFT_COLENC_ISTR => {
                let (ends, _) = self.texts(host)?;
                dst.iter_mut().zip(ends.windows(2)).for_each(|(dst, end)| *dst = i64::from(end[1] - end[0]));
            }
            SIFT_COLENC_CC => self.packed(false, host)?.decode(dst)?,
            SIFT_COLENC_CONST => dst.fill(self.base),
            SIFT_COLENC_FOR => decode_for_i64(self.payload, self.bits, self.base, dst),
            _ => dst.iter_mut().enumerate().for_each(|(at, dst)| *dst = self.unpacked(at)),
        }
        clear_nulls(self.nulls, dst, 0);
        Ok(())
    }

    pub fn keys<H: Host>(&self, host: &H) -> Result<Vec<i64>, SiftError> {
        let mut keys = vec![0; self.n as usize];
        self.keys_into(host, &mut keys)?;
        Ok(keys)
    }

    /// Writes the keys of the values at `rows`.
    pub fn keys_at<H: Host>(&self, host: &H, rows: &[u32], dst: &mut [i64]) -> Result<(), SiftError> {
        let dst = &mut dst[..rows.len()];
        match self.enc {
            SIFT_COLENC_STRS | SIFT_COLENC_ISTR => {
                let (ends, _) = self.texts(host)?;
                let length = |row: usize| i64::from(ends[row + 1] - ends[row]);
                dst.iter_mut().zip(rows).for_each(|(dst, &row)| *dst = length(row as usize));
            }
            SIFT_COLENC_CC => self.packed(false, host)?.decode_sel(rows, dst)?,
            SIFT_COLENC_CONST => dst.fill(self.base),
            SIFT_COLENC_FOR => decode_for_sel_i64(self.payload, self.bits, self.base, rows, dst),
            _ => dst.iter_mut().zip(rows).for_each(|(dst, &row)| *dst = self.unpacked(row as usize)),
        }
        if !self.nulls.is_empty() {
            dst.iter_mut().zip(rows).filter(|(_, row)| self.nulls.get(**row)).for_each(|(dst, _)| *dst = 0);
        }
        Ok(())
    }

    fn unpacked(&self, at: usize) -> i64 {
        self.base.wrapping_add(i64::from(unpack(self.payload, self.bits, at)))
    }

    /// Writes the low 32 bits of each key.
    pub fn codes_into<H: Host>(&self, host: &H, dst: &mut [u32]) -> Result<(), SiftError> {
        let dst = &mut dst[..self.n as usize];
        if self.enc == SIFT_COLENC_CC {
            self.packed(false, host)?.decode_u32(dst)?;
            clear_nulls(self.nulls, dst, 0);
        } else {
            dst.iter_mut().zip(self.keys(host)?).for_each(|(dst, key)| *dst = key as u32);
        }
        Ok(())
    }

    /// Writes the codes, which index a dictionary of `entries` texts and the null.
    pub fn dict_codes_into<H: Host>(&self, host: &H, entries: u32, dst: &mut [u32]) -> Result<(), SiftError> {
        self.codes_into(host, dst)?;
        codes_below(&dst[..self.n as usize], entries.saturating_add(1))
    }

    /// Writes the number each key stands for.
    pub fn floats_into<H: Host>(&self, host: &H, dst: &mut [f64]) -> Result<(), SiftError> {
        let dst = &mut dst[..self.n as usize];
        if self.enc == SIFT_COLENC_CC {
            self.packed(false, host)?.decode_f8(dst)?;
            clear_nulls(self.nulls, dst, 0.0);
        } else {
            dst.iter_mut().zip(self.keys(host)?).for_each(|(dst, key)| *dst = f8_from_key(key));
        }
        Ok(())
    }

    /// Writes the type of each value, and says whether the chunk stores types.
    pub fn tags_into(&self, dst: &mut [u8]) -> bool {
        if self.tags.is_empty() && self.kmask == 0 {
            return false;
        }
        dst[..self.n as usize].fill(SIFT_COLTAG_UNKNOWN);
        if !self.tags.is_empty() {
            self.ovf.rows().enumerate().for_each(|(at, row)| dst[row] = nibble(self.tags, at));
        }
        for (tag, rows) in self.kinds.iter().enumerate() {
            rows.rows().for_each(|row| dst[row] = tag as u8);
        }
        true
    }

    /// Writes the rows whose value has the type `tag`.
    pub fn rows_of_tag(&self, tag: u8, dst: &mut [u64]) {
        let dst = &mut dst[..words_of(self.n)];
        let typed = self.kind(tag);
        dst.iter_mut().enumerate().for_each(|(at, dst)| *dst = typed.word(at));
        let stored = |at| if self.tags.is_empty() { SIFT_COLTAG_UNKNOWN } else { nibble(self.tags, at) };
        for (_, row) in self.ovf.rows().enumerate().filter(|(at, _)| stored(*at) == tag) {
            dst[row / 64] |= 1 << (row % 64);
        }
    }

    /// The zone of the values, computed from them, for a column stored as `store`. Checks the sums of the bytes.
    pub fn zone<H: Host>(
        &self,
        host: &H,
        store: u8,
        text_key: impl Fn(&[u8]) -> i64,
    ) -> Result<ChunkZoneSummary, SiftError> {
        let (nulls, ovf) = (self.nulls.to_words(), self.ovf.to_words());
        let mut zone = if self.enc == SIFT_COLENC_ISTR {
            let (ends, bytes) = self.texts(host)?;
            istr_zone_slice(nulls.as_deref(), ovf.as_deref(), self.n, &ends, &bytes, text_key)
        } else {
            if self.enc == SIFT_COLENC_CC {
                self.packed(true, host)?;
            }
            zone_keys_slice(&self.keys(host)?, nulls.as_deref(), ovf.as_deref(), self.n, store)
        };
        zone.flags |= zone_jnull(u32::from(self.kmask));
        Ok(zone)
    }
}

/// Fails when a code is not below `limit`, the number of entries of the table it indexes.
pub fn codes_below(codes: &[u32], limit: u32) -> Result<(), SiftError> {
    if codes.iter().any(|&code| code >= limit) {
        return Err(Chunk::corrupt(&format!("a code is past the table it indexes ({limit} entries)")));
    }
    Ok(())
}
