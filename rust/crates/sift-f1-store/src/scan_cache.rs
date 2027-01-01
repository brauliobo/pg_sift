use sift_abi::format::SIFT_OFFMASK_WORDS;
#[inline]
pub fn set_ones(bits: &mut [u64], n: u32) {
    let full = (n / 64) as usize;
    bits[..full].fill(u64::MAX);
    if n % 64 != 0 {
        bits[full] = (1u64 << (n % 64)) - 1;
    }
}
#[derive(Debug, Default)]
pub struct UnitMasks {
    pub keep: Vec<u64>,
    pub setcut: Vec<u64>,
}
impl UnitMasks {
    pub fn reset(&mut self, units: u32) {
        let words = sift_abi::bits::mask_words(units as usize);
        self.keep.clear();
        self.keep.resize(words, 0);
        set_ones(&mut self.keep, units);
        self.setcut.clear();
        self.setcut.resize(words, 0);
    }
}

const HF_BLOCKS_MAX: usize = 1 << 17;
const HF_SEEN_MAX: u32 = 1 << 24;
#[derive(Clone, Debug, Default)]
pub struct HeapBlock {
    blk: u32,
    used: bool,
    pub any: Option<bool>,
    pub gone: Option<(bool, [u64; SIFT_OFFMASK_WORDS])>,
}

#[derive(Debug, Default)]
pub struct HeapBlocks {
    generation: u64,
    count: usize,
    entries: Vec<HeapBlock>,
    seen: Vec<u64>,
}
#[inline]
const fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}
impl HeapBlocks {
    pub fn entry(&mut self, index: usize) -> &mut HeapBlock {
        &mut self.entries[index]
    }
    fn position(&self, blk: u32) -> usize {
        let mask = self.entries.len() - 1;
        let mut i = hash_u32(blk) as usize & mask;
        while self.entries[i].used && self.entries[i].blk != blk {
            i = (i + 1) & mask;
        }
        i
    }

    pub fn slot(&mut self, generation: u64, blk: u32) -> Option<usize> {
        if blk >= HF_SEEN_MAX {
            return None;
        }
        if self.generation != generation {
            *self = Self { generation, ..Self::default() };
        }
        let word = blk as usize / 64;
        if word >= self.seen.len() {
            self.seen.resize((word + 1).max(self.seen.len() * 2), 0);
        }
        let bit = 1u64 << (blk % 64);
        if self.seen[word] & bit == 0 {
            self.seen[word] |= bit;
            return None;
        }
        if self.entries.is_empty() {
            self.entries.resize(64, HeapBlock::default());
        }
        let mut slot = self.position(blk);
        if self.entries[slot].used {
            return Some(slot);
        }
        if self.count >= self.entries.len() / 2 {
            if self.entries.len() >= HF_BLOCKS_MAX {
                return None;
            }
            let grown = vec![HeapBlock::default(); self.entries.len() * 2];
            for entry in core::mem::replace(&mut self.entries, grown).into_iter().filter(|e| e.used) {
                let i = self.position(entry.blk);
                self.entries[i] = entry;
            }
            slot = self.position(blk);
        }
        self.entries[slot] = HeapBlock { blk, used: true, ..Default::default() };
        self.count += 1;
        Some(slot)
    }
}
