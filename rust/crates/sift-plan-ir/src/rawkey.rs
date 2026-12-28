//! Pure-Rust raw byte-slice interner mapping arbitrary byte keys to `u32` codes.
//!
//! Stores keys `<= 8` bytes inline inside each entry and longer keys in a contiguous
//! byte arena. Callers supply the 64-bit hash function so the interner stays decoupled
//! from SIMD/host hash implementations.

use core::mem::size_of;

const RAW_FIRST_TABLE: usize = 64;
const RAW_INLINE: usize = 8;

/// Error returned when a `RawKeysCore` table reaches its `u32::MAX` entry limit.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct RawKeysLimitError;

#[derive(Clone, Copy, Debug)]
struct RawEntry {
    at: u64,
    len: u32,
    hash: u32,
    code: u32,
}

/// Pure-Rust open-addressed raw byte-key interner (`SiftRawKeys`).
#[derive(Debug)]
pub struct RawKeysCore {
    tab: Vec<u32>, // 1-based entry index; 0 = empty
    ent: Vec<RawEntry>,
    bytes: Vec<u8>,
}

impl Default for RawKeysCore {
    fn default() -> Self {
        Self::new()
    }
}

impl RawKeysCore {
    pub fn new() -> Self {
        Self {
            tab: vec![0; RAW_FIRST_TABLE],
            ent: Vec::new(),
            bytes: Vec::new(),
        }
    }

    pub fn presize(&mut self, n: u32) {
        if !self.ent.is_empty() {
            return;
        }
        let clamped = (n as usize).min(65_536);
        let mut slots = self.tab.len();
        while slots < 65_536 && clamped.saturating_mul(2) > slots {
            slots <<= 1;
        }
        if slots > self.tab.len() {
            self.tab = vec![0; slots];
        }
        if clamped > RAW_FIRST_TABLE {
            self.ent.reserve(clamped);
        }
    }

    #[inline]
    fn fold_hash(h: u64) -> u32 {
        (h ^ (h >> 32)) as u32
    }

    fn grow_table(&mut self) -> Result<(), RawKeysLimitError> {
        let old = self.tab.len();
        if old > (u32::MAX as usize) / 2 {
            return Err(RawKeysLimitError);
        }
        let new_slots = old << 1;
        let mut tab = vec![0u32; new_slots];
        let mask = new_slots - 1;
        for (idx, e) in self.ent.iter().enumerate() {
            let mut at = (e.hash as usize) & mask;
            while tab[at] != 0 {
                at = (at + 1) & mask;
            }
            tab[at] = (idx + 1) as u32;
        }
        self.tab = tab;
        Ok(())
    }

    /// Looks up or inserts `p` using `hash64` and returns a mutable reference to its `u32` code.
    #[inline]
    pub fn code_mut(
        &mut self,
        p: &[u8],
        hash64: impl FnOnce(&[u8]) -> u64,
    ) -> Result<&mut u32, RawKeysLimitError> {
        let hash = Self::fold_hash(hash64(p));
        let tab = self.tab.as_slice();
        if tab.is_empty() {
            return Err(RawKeysLimitError);
        }
        let mask = tab.len() - 1;
        let plen = p.len();
        let mut at = (hash as usize) & mask;
        if plen <= RAW_INLINE {
            let inl = sift_abi::bytes::word_at_le(p);
            loop {
                let slot = tab[at];
                if slot == 0 {
                    break;
                }
                let idx = (slot - 1) as usize;
                let e = &self.ent[idx];
                if e.hash == hash && e.len as usize == plen && e.at == inl {
                    return Ok(&mut self.ent[idx].code);
                }
                at = (at + 1) & mask;
            }
            return self.insert(p, hash, at, inl);
        }
        let bytes = self.bytes.as_slice();
        let p_lo = u64::from_ne_bytes(p[..8].try_into().unwrap());
        let p_hi = u64::from_ne_bytes(p[plen - 8..].try_into().unwrap());
        loop {
            let slot = tab[at];
            if slot == 0 {
                break;
            }
            let idx = (slot - 1) as usize;
            let e = &self.ent[idx];
            if e.hash == hash && e.len as usize == plen {
                let start = e.at as usize;
                let s = &bytes[start..start + plen];
                if u64::from_ne_bytes(s[..8].try_into().unwrap()) == p_lo
                    && u64::from_ne_bytes(s[plen - 8..].try_into().unwrap()) == p_hi
                    && (plen <= 16 || s[8..plen - 8] == p[8..plen - 8])
                {
                    return Ok(&mut self.ent[idx].code);
                }
            }
            at = (at + 1) & mask;
        }
        self.insert(p, hash, at, 0)
    }

    #[cold]
    #[inline(never)]
    fn insert(
        &mut self,
        p: &[u8],
        hash: u32,
        at: usize,
        inl: u64,
    ) -> Result<&mut u32, RawKeysLimitError> {
        if self.ent.len() >= (u32::MAX as usize) - 1 {
            return Err(RawKeysLimitError);
        }
        let at_off = if p.len() <= RAW_INLINE {
            inl
        } else {
            let off = self.bytes.len() as u64;
            self.bytes.extend_from_slice(p);
            off
        };
        let idx = self.ent.len();
        self.ent.push(RawEntry {
            at: at_off,
            len: p.len() as u32,
            hash,
            code: 0,
        });
        self.tab[at] = (idx + 1) as u32;
        if self.ent.len().saturating_mul(2) > self.tab.len() {
            self.grow_table()?;
        }
        Ok(&mut self.ent[idx].code)
    }

    pub fn memory_bytes(&self) -> u64 {
        (self.bytes.capacity()
            + self.ent.capacity() * size_of::<RawEntry>()
            + self.tab.capacity() * size_of::<u32>()) as u64
    }

    pub fn len(&self) -> usize {
        self.ent.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ent.is_empty()
    }

    pub fn reset(&mut self) {
        self.ent.clear();
        self.ent.shrink_to_fit();
        self.bytes.clear();
        self.bytes.shrink_to_fit();
        self.tab = vec![0; RAW_FIRST_TABLE];
    }
}
