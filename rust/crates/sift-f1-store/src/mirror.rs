#![forbid(unsafe_code)]

//! The mirror in the header page of a segment: copies of the ranges of the stream that a reader asks for first.

use crate::abi_consts::MIRROR_MAGIC;
use crate::seg_blocks::seg_mirror_sum;

/// Magic, number of ranges, bytes of the block, checksum of what follows.
pub const MIRROR_HEAD: usize = 24;
pub const MIRROR_RANGE: usize = 16;

/// `len` bytes from `off` of the stream are copied `at` bytes into the block.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MirrorRange {
    pub off: u64,
    pub len: u32,
    pub at: u32,
}
impl MirrorRange {
    fn decode(raw: &[u8; MIRROR_RANGE]) -> Self {
        let v = u128::from_le_bytes(*raw);
        Self { off: v as u64, len: (v >> 64) as u32, at: (v >> 96) as u32 }
    }
    fn encode(self) -> [u8; MIRROR_RANGE] {
        (u128::from(self.off) | u128::from(self.len) << 64 | u128::from(self.at) << 96).to_le_bytes()
    }
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MirrorDamage {
    Size { len: u64, nranges: u32 },
    Range(u32),
}
/// A block whose ranges lie inside it and the stream, in ascending order.
#[derive(Copy, Clone, Debug)]
pub struct Mirror<'a> {
    block: &'a [u8],
    ranges: &'a [[u8; MIRROR_RANGE]],
    sum: u64,
}
impl<'a> Mirror<'a> {
    /// The mirror at the start of `page`, for a stream of `stream` bytes. None: there is none.
    pub fn parse(page: &'a [u8], stream: u64) -> Result<Option<Self>, MirrorDamage> {
        let Some((head, _)) = page.split_first_chunk::<MIRROR_HEAD>() else {
            return Ok(None);
        };
        let ([counts, len, sum], _) = head.as_chunks::<8>() else {
            return Ok(None);
        };
        let (counts, len, sum) = (u64::from_le_bytes(*counts), u64::from_le_bytes(*len), u64::from_le_bytes(*sum));
        let nranges = (counts >> 32) as u32;
        if counts as u32 != MIRROR_MAGIC {
            return Ok(None);
        }
        let dir = nranges as usize * MIRROR_RANGE;
        if len > page.len() as u64 || len < (MIRROR_HEAD + dir) as u64 {
            return Err(MirrorDamage::Size { len, nranges });
        }
        let block = &page[..len as usize];
        let mirror = Self { block, ranges: block[MIRROR_HEAD..][..dir].as_chunks().0, sum };
        let mut prev_end = 0;
        for (i, raw) in mirror.ranges.iter().enumerate() {
            let r = MirrorRange::decode(raw);
            let end = r.off.saturating_add(u64::from(r.len));
            if r.len == 0 || u64::from(r.at) + u64::from(r.len) > len || end > stream || r.off < prev_end {
                return Err(MirrorDamage::Range(i as u32));
            }
            prev_end = end;
        }
        Ok(Some(mirror))
    }
    pub fn bytes(&self) -> &'a [u8] {
        self.block
    }
    /// Each range with its copy.
    pub fn ranges(&self) -> impl Iterator<Item = (MirrorRange, &'a [u8])> + use<'a> {
        let block = self.block;
        self.ranges.iter().map(move |raw| {
            let r = MirrorRange::decode(raw);
            (r, &block[r.at as usize..][..r.len as usize])
        })
    }
    /// Whether the checksum is the one of the ranges and their copies.
    pub fn is_sound(&self) -> bool {
        self.sum == seg_mirror_sum(&self.block[MIRROR_HEAD..])
    }
    /// The copy of `len` bytes from `off` of the stream, when one range covers them.
    pub fn find(&self, off: u64, len: usize) -> Option<&'a [u8]> {
        let ends_before = |raw: &[u8; MIRROR_RANGE]| {
            let r = MirrorRange::decode(raw);
            r.off + u64::from(r.len) <= off
        };
        let r = MirrorRange::decode(self.ranges.get(self.ranges.partition_point(ends_before))?);
        let skip = off.checked_sub(r.off)? as usize;
        self.block[r.at as usize..][..r.len as usize].get(skip..)?.get(..len)
    }
}
/// Writes the head and the ranges of `block`, which holds the copies.
pub fn seal_mirror(block: &mut [u8], ranges: &[MirrorRange]) {
    for (raw, r) in block[MIRROR_HEAD..].chunks_exact_mut(MIRROR_RANGE).zip(ranges) {
        raw.copy_from_slice(&r.encode());
    }
    let (len, sum) = (block.len() as u64, seg_mirror_sum(&block[MIRROR_HEAD..]));
    block[..4].copy_from_slice(&MIRROR_MAGIC.to_le_bytes());
    block[4..8].copy_from_slice(&(ranges.len() as u32).to_le_bytes());
    block[8..16].copy_from_slice(&len.to_le_bytes());
    block[16..MIRROR_HEAD].copy_from_slice(&sum.to_le_bytes());
}
