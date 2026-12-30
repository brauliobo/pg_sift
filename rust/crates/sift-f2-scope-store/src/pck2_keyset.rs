//! Compact membership index for PCK2 route-runtime key member sets.

use core::mem::size_of;

pub const PCK2_KEY_INDEX_MAX_MEMBERS: usize = 131_072;
pub const PCK2_KEY_INDEX_MAX_SPAN: u64 = 8_388_608;
const PCK2_KEY_INDEX_BITSET_L1_BYTES: usize = 16 * 1024;

trait HashSlot: Copy + Eq {
    fn empty() -> Self;
    fn from_member(m: i64) -> Option<Self>;
    fn hash(self) -> usize;
}

impl HashSlot for u32 {
    #[inline(always)]
    fn empty() -> Self {
        u32::MAX
    }
    #[inline(always)]
    fn from_member(m: i64) -> Option<Self> {
        ((m as u64) <= u64::from(u32::MAX)).then_some(m as u32)
    }
    #[inline(always)]
    fn hash(self) -> usize {
        let mut x = self ^ (self >> 16);
        x = x.wrapping_mul(0x45D9_F3B);
        (x ^ (x >> 16)) as usize
    }
}

impl HashSlot for u64 {
    #[inline(always)]
    fn empty() -> Self {
        u64::MAX
    }
    #[inline(always)]
    fn from_member(m: i64) -> Option<Self> {
        Some(m as u64)
    }
    #[inline(always)]
    fn hash(self) -> usize {
        let mut x = self ^ (self >> 30);
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        (x ^ (x >> 27)) as usize
    }
}

fn build_hash_table<T: HashSlot>(members: &[i64], cap: usize) -> (Box<[T]>, bool) {
    let mut table = vec![T::empty(); cap].into_boxed_slice();
    let (mask, mut has_sentinel) = (cap - 1, false);
    for &m in members {
        let Some(v) = T::from_member(m) else { continue };
        if v == T::empty() {
            has_sentinel = true;
            continue;
        }
        let mut slot = v.hash() & mask;
        while table[slot] != T::empty() && table[slot] != v {
            slot = (slot + 1) & mask;
        }
        table[slot] = v;
    }
    (table, has_sentinel)
}

#[inline(always)]
fn probe_bitset_chunk(lo: i64, span: u64, words: &[u64], members: &[i64], keep: &mut [bool]) {
    for (dst, &mem) in keep.iter_mut().zip(members) {
        let off = (mem as u64).wrapping_sub(lo as u64);
        *dst = off <= span && ((words[(off >> 6) as usize] >> (off & 63)) & 1) != 0;
    }
}

#[inline(always)]
fn probe_hash_chunk<T: HashSlot>(table: &[T], hs: bool, members: &[i64], keep: &mut [bool]) {
    let Some(mask) = table.len().checked_sub(1) else {
        return;
    };
    for (dst, &mem) in keep.iter_mut().zip(members) {
        let Some(v) = T::from_member(mem) else {
            *dst = false;
            continue;
        };
        *dst = if v == T::empty() {
            hs
        } else {
            let mut slot = v.hash() & mask;
            loop {
                let cur = table[slot];
                if cur == v {
                    break true;
                }
                if cur == T::empty() {
                    break false;
                }
                slot = (slot + 1) & mask;
            }
        };
    }
}

#[derive(Debug)]
pub enum KeyMemberSet {
    Empty,
    Single(i64),
    Bitset {
        min: i64,
        span: u64,
        words: Box<[u64]>,
    },
    Hash32 {
        table: Box<[u32]>,
        has_sentinel: bool,
    },
    Hash64 {
        slots: Box<[u64]>,
        has_sentinel: bool,
    },
    TooLarge,
}

impl KeyMemberSet {
    pub fn from_sorted_members(members: &[i64]) -> Self {
        match members {
            [] => return Self::Empty,
            [m0] => return Self::Single(*m0),
            _ => {}
        }
        let (min, max) = (members[0], members[members.len() - 1]);
        let span = (max as u64).wrapping_sub(min as u64);
        let (can_bitset, can_hash) = (
            span <= PCK2_KEY_INDEX_MAX_SPAN,
            members.len() <= PCK2_KEY_INDEX_MAX_MEMBERS,
        );
        if !can_bitset && !can_hash {
            return Self::TooLarge;
        }
        let fits_u32 = min >= 0 && max <= i64::from(u32::MAX);
        let bitset_words = if can_bitset {
            (span as usize) / 64 + 1
        } else {
            usize::MAX
        };
        let bitset_bytes = bitset_words.saturating_mul(size_of::<u64>());
        let hash_cap = if can_hash {
            (members.len() * 2).next_power_of_two().max(8)
        } else {
            usize::MAX
        };
        let slot_size = if fits_u32 {
            size_of::<u32>()
        } else {
            size_of::<u64>()
        };
        let hash_bytes = hash_cap.saturating_mul(slot_size);
        if can_bitset
            && (!can_hash
                || bitset_bytes <= hash_bytes
                || bitset_bytes <= PCK2_KEY_INDEX_BITSET_L1_BYTES)
        {
            let mut words = vec![0u64; bitset_words].into_boxed_slice();
            for &m in members {
                let off = (m as u64).wrapping_sub(min as u64) as usize;
                words[off >> 6] |= 1u64 << (off & 63);
            }
            return Self::Bitset { min, span, words };
        }
        if fits_u32 {
            let (table, has_sentinel) = build_hash_table::<u32>(members, hash_cap);
            return Self::Hash32 {
                table,
                has_sentinel,
            };
        }
        let (slots, has_sentinel) = build_hash_table::<u64>(members, hash_cap);
        Self::Hash64 {
            slots,
            has_sentinel,
        }
    }

    #[inline]
    pub fn byte_size(&self) -> usize {
        match self {
            Self::Empty | Self::Single(_) | Self::TooLarge => 0,
            Self::Bitset { words, .. } => words.len() * size_of::<u64>(),
            Self::Hash32 { table, .. } => table.len() * size_of::<u32>(),
            Self::Hash64 { slots, .. } => slots.len() * size_of::<u64>(),
        }
    }

    pub fn probe_slice_with<E>(
        &self,
        members: &[i64],
        keep: &mut [bool],
        mut check_interrupts: impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        if matches!(self, Self::Empty) {
            keep.fill(false);
            return Ok(());
        }
        if matches!(self, Self::TooLarge) {
            return Ok(());
        }
        for (mc, kc) in members.chunks(4096).zip(keep.chunks_mut(4096)) {
            check_interrupts()?;
            match self {
                Self::Single(m0) => {
                    let target = *m0;
                    for (dst, &mem) in kc.iter_mut().zip(mc) {
                        *dst = mem == target;
                    }
                }
                Self::Bitset { min, span, words } => probe_bitset_chunk(*min, *span, words, mc, kc),
                Self::Hash32 {
                    table,
                    has_sentinel,
                } => {
                    probe_hash_chunk(table, *has_sentinel, mc, kc);
                }
                Self::Hash64 {
                    slots,
                    has_sentinel,
                } => {
                    probe_hash_chunk(slots, *has_sentinel, mc, kc);
                }
                Self::Empty | Self::TooLarge => {}
            }
        }
        Ok(())
    }

    pub fn probe_slice(&self, members: &[i64], keep: &mut [bool]) {
        let _ = self.probe_slice_with(members, keep, || Ok::<(), ()>(()));
    }
}
