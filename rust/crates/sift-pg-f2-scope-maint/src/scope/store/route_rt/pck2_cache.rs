use super::super::caches::sift_cache_limit_bytes;
use super::super::dj_rt::sift_f2b_hook_pck2_read_hdr;
use super::super::pg_leaf::sift_f2b_hook_bytes_view;
use super::super::route_members::{
    CSiftPairBlockV2, CSiftPairCkptV2Hdr, CSiftScopeMultiKeyList, copy_slice_to_pg,
    finish_route_members_keys, wire_get_var, wire_skip_var,
};
use super::super::{CSiftScopeSection, MAX_ALLOC_SIZE, host_pfree, read_section_into};
use crate::f2::consts::{SIFT_PCK2_BLK_HAS_MULT, SIFT_PCK2_BLK_SINGLETON};
use crate::f2::cube::wire::wire_unzig;
use crate::pg::check_interrupts;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;

const PCK2_DECODED_CACHE_MAX: usize = 16 * 1024 * 1024;
const PCK2_DIR_CACHE_MAX: u64 = 16 * 1024 * 1024;
const PCK2_KEY_INDEX_CACHE_MAX: usize = 4 * 1024 * 1024;
const PCK2_KEY_INDEX_MAX_ENTRIES: usize = 64;
const PCK2_KEY_INDEX_MAX_MEMBERS: usize = 131_072;
const PCK2_KEY_INDEX_MAX_SPAN: u64 = 8_388_608;
const PCK2_KEY_INDEX_BITSET_L1_BYTES: usize = 16 * 1024;
const PCK2_KEY_INDEX_MAX_SCAN_MEMBERS: u64 = 2_000_000;
const PCK2_KEY_PROBE_TRACK_SLOTS: usize = 16;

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
    let Some(mask) = table.len().checked_sub(1) else { return };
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
                if cur == v { break true; }
                if cur == T::empty() { break false; }
                slot = (slot + 1) & mask;
            }
        };
    }
}

#[derive(Debug)]
enum KeyMemberSet {
    Empty,
    Single(i64),
    Bitset { min: i64, span: u64, words: Box<[u64]> },
    Hash32 { table: Box<[u32]>, has_sentinel: bool },
    Hash64 { slots: Box<[u64]>, has_sentinel: bool },
    TooLarge,
}

impl KeyMemberSet {
    fn from_sorted_members(members: &[i64]) -> Self {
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
        let bitset_words = if can_bitset { (span as usize) / 64 + 1 } else { usize::MAX };
        let bitset_bytes = bitset_words.saturating_mul(size_of::<u64>());
        let hash_cap = if can_hash {
            (members.len() * 2).next_power_of_two().max(8)
        } else {
            usize::MAX
        };
        let slot_size = if fits_u32 { size_of::<u32>() } else { size_of::<u64>() };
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
            return Self::Hash32 { table, has_sentinel };
        }
        let (slots, has_sentinel) = build_hash_table::<u64>(members, hash_cap);
        Self::Hash64 { slots, has_sentinel }
    }

    #[inline]
    fn byte_size(&self) -> usize {
        match self {
            Self::Empty | Self::Single(_) | Self::TooLarge => 0,
            Self::Bitset { words, .. } => words.len() * size_of::<u64>(),
            Self::Hash32 { table, .. } => table.len() * size_of::<u32>(),
            Self::Hash64 { slots, .. } => slots.len() * size_of::<u64>(),
        }
    }

    fn probe_slice(&self, members: &[i64], keep: &mut [bool]) -> Result<(), SiftError> {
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
                Self::Hash32 { table, has_sentinel } => {
                    probe_hash_chunk(table, *has_sentinel, mc, kc);
                }
                Self::Hash64 { slots, has_sentinel } => {
                    probe_hash_chunk(slots, *has_sentinel, mc, kc);
                }
                Self::Empty | Self::TooLarge => {}
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
struct KeyIndexEntry {
    key: i64,
    set: KeyMemberSet,
    bytes: usize,
    last_used: u64,
}

#[derive(Copy, Clone, Debug, Default)]
struct KeyProbeTrack {
    key: i64,
    calls: u16,
    probed: u32,
}

#[derive(Debug)]
struct DecodedPck2Block {
    members: Box<[i64]>,
    keys: Box<[i64]>,
    offs: Box<[u32]>,
}

impl DecodedPck2Block {
    #[inline]
    fn keys_at(&self, idx: usize) -> &[i64] {
        if self.offs.is_empty() {
            &self.keys[idx..idx + 1]
        } else {
            let s = self.offs[idx] as usize;
            let e = self.offs[idx + 1] as usize;
            &self.keys[s..e]
        }
    }

    #[inline]
    fn byte_size(&self) -> usize {
        self.members.len() * size_of::<i64>()
            + self.keys.len() * size_of::<i64>()
            + self.offs.len() * size_of::<u32>()
    }

    fn collect_key_members(&self, key: i64, out: &mut Vec<i64>) {
        if self.offs.is_empty() {
            for (&m, &k) in self.members.iter().zip(self.keys.iter()) {
                if k == key {
                    out.push(m);
                }
            }
        } else {
            for (i, &m) in self.members.iter().enumerate() {
                let ks = self.keys_at(i);
                let hit = if ks.len() == 1 {
                    ks[0] == key
                } else {
                    ks.binary_search(&key).is_ok()
                };
                if hit {
                    out.push(m);
                }
            }
        }
    }

    #[inline]
    fn bsearch_range(ms: &[i64], lo: usize, hi: usize, member: i64, hint: &mut usize) -> Option<usize> {
        match ms[lo..hi].binary_search(&member) {
            Ok(off) => {
                let pos = lo + off;
                *hint = pos;
                Some(pos)
            }
            Err(off) => {
                *hint = lo + off;
                None
            }
        }
    }

    fn find_member(&self, member: i64, hint_idx: &mut usize) -> Option<usize> {
        let ms = &self.members;
        let len = ms.len();
        if len == 0 {
            return None;
        }
        let h = *hint_idx;
        if h < len {
            let cur = ms[h];
            if cur == member {
                return Some(h);
            }
            if cur < member {
                let next = h + 1;
                if next >= len || member > ms[len - 1] {
                    *hint_idx = len;
                    return None;
                }
                let nv = ms[next];
                if nv == member {
                    *hint_idx = next;
                    return Some(next);
                }
                if nv > member {
                    return None;
                }
                let mut lo = next + 1;
                let mut step = 1usize;
                while lo + step < len && ms[lo + step] < member {
                    lo += step;
                    step <<= 1;
                }
                return Self::bsearch_range(ms, lo, (lo + step + 1).min(len), member, hint_idx);
            }
            if member < ms[0] {
                *hint_idx = 0;
                return None;
            }
            return Self::bsearch_range(ms, 0, h, member, hint_idx);
        }
        if member < ms[0] {
            *hint_idx = 0;
            return None;
        }
        if member > ms[len - 1] {
            *hint_idx = len;
            return None;
        }
        Self::bsearch_range(ms, 0, len, member, hint_idx)
    }
}

fn decode_pck2_block(
    s: *const CSiftScopeSection,
    hdr: &CSiftPairCkptV2Hdr,
    blk: &CSiftPairBlockV2,
) -> Result<DecodedPck2Block, SiftError> {
    unsafe {
        let mut owned = ptr::null_mut();
        let view = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
            crate::status_of(
                eb,
                sift_f2b_hook_bytes_view(
                    &*s,
                    hdr.data_off + blk.data_off,
                    u64::from(blk.data_len),
                    &mut owned,
                    output,
                ),
            )
        })?;
        let n = usize::from(blk.nmembers);
        let singleton = (blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
        let has_mult = (blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
        let mut cur_p = view;
        let cur_end = view.add(blk.data_len as usize);
        let mut cur_bad = false;
        let mut cur_mem = blk.first_member;
        let out = if singleton && !has_mult {
            let mut members = Vec::with_capacity(n);
            let mut keys = Vec::with_capacity(n);
            for i in 0..n {
                if i != 0 {
                    let (np, delta, nb) = wire_get_var(cur_p, cur_end);
                    cur_p = np;
                    cur_bad |= nb;
                    cur_mem = cur_mem.wrapping_add(delta as i64);
                }
                let (np, v, nb) = wire_get_var(cur_p, cur_end);
                cur_p = np;
                cur_bad |= nb;
                if cur_bad {
                    break;
                }
                members.push(cur_mem);
                keys.push(wire_unzig(v));
            }
            DecodedPck2Block {
                members: members.into_boxed_slice(),
                keys: keys.into_boxed_slice(),
                offs: Box::new([]),
            }
        } else {
            let mut members = Vec::with_capacity(n);
            let mut offs = Vec::with_capacity(n + 1);
            let mut keys = Vec::with_capacity(n * 2);
            for i in 0..n {
                if i != 0 {
                    let (np, delta, nb) = wire_get_var(cur_p, cur_end);
                    cur_p = np;
                    cur_bad |= nb;
                    cur_mem = (cur_mem as u64).wrapping_add(delta) as i64;
                }
                let nd = if singleton {
                    1u64
                } else {
                    let (np, v, nb) = wire_get_var(cur_p, cur_end);
                    cur_p = np;
                    cur_bad |= nb;
                    v
                };
                if cur_bad {
                    break;
                }
                let start = keys.len();
                offs.push(start as u32);
                let mut k = 0i64;
                let mut prev_k = 0i64;
                let mut unsorted = false;
                for j in 0..nd {
                    let (np, v, nb) = wire_get_var(cur_p, cur_end);
                    cur_p = np;
                    cur_bad |= nb;
                    if cur_bad {
                        break;
                    }
                    k = if j == 0 {
                        wire_unzig(v)
                    } else {
                        (k as u64).wrapping_add(v) as i64
                    };
                    if has_mult {
                        let (mp, mb) = wire_skip_var(cur_p, cur_end);
                        cur_p = mp;
                        cur_bad |= mb;
                        if cur_bad {
                            break;
                        }
                    }
                    if j == 0 || k != prev_k {
                        if j > 0 && k < prev_k {
                            unsorted = true;
                        }
                        keys.push(k);
                        prev_k = k;
                    }
                }
                if cur_bad {
                    offs.pop();
                    keys.truncate(start);
                    break;
                }
                if unsorted {
                    keys[start..].sort_unstable();
                    let mut w = start;
                    for r in start..keys.len() {
                        if w == start || keys[r] != keys[w - 1] {
                            keys[w] = keys[r];
                            w += 1;
                        }
                    }
                    keys.truncate(w);
                }
                members.push(cur_mem);
            }
            offs.push(keys.len() as u32);
            DecodedPck2Block {
                members: members.into_boxed_slice(),
                keys: keys.into_boxed_slice(),
                offs: offs.into_boxed_slice(),
            }
        };
        if !owned.is_null() {
            host_pfree(owned);
        }
        Ok(out)
    }
}

#[derive(Debug)]
pub struct Pck2Cache {
    valid: bool,
    hdr: CSiftPairCkptV2Hdr,
    first_members: Box<[i64]>,
    blocks: Box<[CSiftPairBlockV2]>,
    decoded: Box<[Option<DecodedPck2Block>]>,
    decoded_bytes: usize,
    last_blk_idx: usize,
    last_member_idx: usize,
    key_index_budget: usize,
    key_index_bytes: usize,
    key_index_clock: u64,
    key_indexes: Vec<KeyIndexEntry>,
    key_probe_track: [KeyProbeTrack; PCK2_KEY_PROBE_TRACK_SLOTS],
    key_probe_next: usize,
}

impl Pck2Cache {
    pub(super) unsafe fn open(s: *const CSiftScopeSection) -> Result<Option<Self>, SiftError> {
        unsafe {
            if s.is_null() || (*s).len == 0 {
                return Ok(None);
            }
            let mut hdr = CSiftPairCkptV2Hdr::default();
            let ok = sift_pg_base::guard::host_out(false, |output, eb| {
                crate::status_of(eb, sift_f2b_hook_pck2_read_hdr(s, &mut hdr, output))
            })?;
            let limit = sift_cache_limit_bytes();
            let key_index_budget = if limit == 0 {
                0
            } else {
                PCK2_KEY_INDEX_CACHE_MAX.min(limit / 4)
            };
            if !ok || hdr.nblocks == 0 {
                return Ok(Some(Self::empty_with_budget(hdr, key_index_budget)));
            }
            let dir_bytes = hdr
                .nblocks
                .saturating_mul(size_of::<CSiftPairBlockV2>() as u64);
            if dir_bytes > (MAX_ALLOC_SIZE as u64).min(PCK2_DIR_CACHE_MAX) {
                return Ok(None);
            }
            let nblocks = hdr.nblocks as usize;
            let mut blocks = vec![CSiftPairBlockV2::default(); nblocks];
            read_section_into(s, hdr.blocks_off, dir_bytes, blocks.as_mut_ptr().cast())?;
            let first_members: Box<[i64]> = blocks.iter().map(|b| b.first_member).collect();
            let mut decoded = Vec::with_capacity(nblocks);
            decoded.resize_with(nblocks, || None);
            let mut cache = Self::empty_with_budget(hdr, key_index_budget);
            cache.valid = true;
            cache.first_members = first_members;
            cache.blocks = blocks.into_boxed_slice();
            cache.decoded = decoded.into_boxed_slice();
            Ok(Some(cache))
        }
    }

    fn empty_with_budget(hdr: CSiftPairCkptV2Hdr, key_index_budget: usize) -> Self {
        Self {
            valid: false,
            hdr,
            first_members: Box::new([]),
            blocks: Box::new([]),
            decoded: Box::new([]),
            decoded_bytes: 0,
            last_blk_idx: usize::MAX,
            last_member_idx: 0,
            key_index_budget,
            key_index_bytes: 0,
            key_index_clock: 0,
            key_indexes: Vec::new(),
            key_probe_track: [KeyProbeTrack::default(); PCK2_KEY_PROBE_TRACK_SLOTS],
            key_probe_next: 0,
        }
    }

    #[inline]
    fn locate_block(
        &self,
        member: i64,
        hint_bidx: &mut usize,
        hint_idx: &mut usize,
    ) -> Option<usize> {
        let nb = self.first_members.len();
        if nb == 0 {
            return None;
        }
        let h = *hint_bidx;
        if h < nb && member >= self.first_members[h] {
            if h + 1 == nb || member < self.first_members[h + 1] {
                return Some(h);
            }
            let next = h + 1;
            if next + 1 == nb || member < self.first_members[next + 1] {
                *hint_bidx = next;
                *hint_idx = 0;
                return Some(next);
            }
            let mut lo = next + 1;
            let mut step = 2usize;
            while lo + step < nb && self.first_members[lo + step] <= member {
                lo += step;
                step <<= 1;
            }
            let hi = (lo + step).min(nb);
            let off = self.first_members[lo..hi].partition_point(|&fm| fm <= member);
            let bidx = lo + off - 1;
            *hint_bidx = bidx;
            *hint_idx = 0;
            return Some(bidx);
        }
        let pos = self.first_members.partition_point(|&fm| fm <= member);
        if pos == 0 {
            return None;
        }
        let bidx = pos - 1;
        *hint_bidx = bidx;
        *hint_idx = 0;
        Some(bidx)
    }

    fn with_member_keys<R>(
        &mut self,
        s: *const CSiftScopeSection,
        member: i64,
        hint_bidx: &mut usize,
        hint_idx: &mut usize,
        f: impl FnOnce(&[i64]) -> R,
    ) -> Result<Option<R>, SiftError> {
        if !self.valid {
            return Ok(None);
        }
        let Some(bidx) = self.locate_block(member, hint_bidx, hint_idx) else {
            return Ok(None);
        };
        if let Some(ref blk) = self.decoded[bidx] {
            return Ok(blk
                .find_member(member, hint_idx)
                .map(|idx| f(blk.keys_at(idx))));
        }
        let blk = decode_pck2_block(s, &self.hdr, &self.blocks[bidx])?;
        let res = blk
            .find_member(member, hint_idx)
            .map(|idx| f(blk.keys_at(idx)));
        let bsize = blk.byte_size();
        if self.decoded_bytes.saturating_add(bsize) <= PCK2_DECODED_CACHE_MAX {
            self.decoded_bytes += bsize;
            self.decoded[bidx] = Some(blk);
        }
        Ok(res)
    }

    fn find_key_index(&mut self, key: i64) -> Option<usize> {
        let pos = self.key_indexes.iter().position(|e| e.key == key)?;
        self.key_index_clock = self.key_index_clock.wrapping_add(1);
        self.key_indexes[pos].last_used = self.key_index_clock;
        if pos != 0 {
            self.key_indexes.swap(0, pos);
        }
        Some(0)
    }

    fn record_key_probe(&mut self, key: i64, count: usize) -> (u16, u32) {
        let add = count.min(u32::MAX as usize) as u32;
        for slot in &mut self.key_probe_track {
            if slot.calls != 0 && slot.key == key {
                slot.calls = slot.calls.saturating_add(1);
                slot.probed = slot.probed.saturating_add(add);
                return (slot.calls, slot.probed);
            }
        }
        let idx = self.key_probe_next;
        self.key_probe_next = (idx + 1) % PCK2_KEY_PROBE_TRACK_SLOTS;
        self.key_probe_track[idx] = KeyProbeTrack {
            key,
            calls: 1,
            probed: add,
        };
        (1, add)
    }

    fn build_key_index(
        &mut self,
        s: *const CSiftScopeSection,
        key: i64,
    ) -> Result<KeyMemberSet, SiftError> {
        let mut matched: Vec<i64> = Vec::new();
        for bidx in 0..self.blocks.len() {
            if (bidx & 63) == 0 {
                check_interrupts()?;
            }
            if let Some(ref blk) = self.decoded[bidx] {
                blk.collect_key_members(key, &mut matched);
            } else {
                let blk = decode_pck2_block(s, &self.hdr, &self.blocks[bidx])?;
                blk.collect_key_members(key, &mut matched);
                let bsize = blk.byte_size();
                if self.decoded_bytes.saturating_add(bsize) <= PCK2_DECODED_CACHE_MAX {
                    self.decoded_bytes += bsize;
                    self.decoded[bidx] = Some(blk);
                }
            }
            if matched.len() > PCK2_KEY_INDEX_MAX_MEMBERS {
                let span = (matched[matched.len() - 1] as u64).wrapping_sub(matched[0] as u64);
                if span > PCK2_KEY_INDEX_MAX_SPAN {
                    return Ok(KeyMemberSet::TooLarge);
                }
            }
        }
        Ok(KeyMemberSet::from_sorted_members(&matched))
    }

    fn insert_key_index(&mut self, key: i64, set: KeyMemberSet) -> Option<usize> {
        let bytes = set.byte_size();
        if bytes > self.key_index_budget {
            return None;
        }
        while self.key_indexes.len() >= PCK2_KEY_INDEX_MAX_ENTRIES
            || self.key_index_bytes.saturating_add(bytes) > self.key_index_budget
        {
            let Some((evict_idx, _)) = self
                .key_indexes
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
            else {
                break;
            };
            let removed = self.key_indexes.swap_remove(evict_idx);
            self.key_index_bytes = self.key_index_bytes.saturating_sub(removed.bytes);
        }
        self.key_index_clock = self.key_index_clock.wrapping_add(1);
        self.key_index_bytes += bytes;
        self.key_indexes.push(KeyIndexEntry {
            key,
            set,
            bytes,
            last_used: self.key_index_clock,
        });
        let last = self.key_indexes.len() - 1;
        if last != 0 {
            self.key_indexes.swap(0, last);
        }
        Some(0)
    }

    fn probe_single_key(
        &mut self,
        s: *const CSiftScopeSection,
        k0: i64,
        members: &[i64],
        keep: &mut [bool],
    ) -> Result<(), SiftError> {
        if members.is_empty() {
            return Ok(());
        }
        if let Some(pos) = self.find_key_index(k0) {
            if !matches!(self.key_indexes[pos].set, KeyMemberSet::TooLarge) {
                return self.key_indexes[pos].set.probe_slice(members, keep);
            }
        } else if self.key_index_budget > 0 && self.hdr.nmembers <= PCK2_KEY_INDEX_MAX_SCAN_MEMBERS
        {
            let (calls, probed) = self.record_key_probe(k0, members.len());
            let should_build = (calls >= 2 && probed >= 64) || members.len() >= 256;
            if should_build {
                let set = self.build_key_index(s, k0)?;
                let usable = !matches!(set, KeyMemberSet::TooLarge);
                if usable {
                    set.probe_slice(members, keep)?;
                }
                let _ = self.insert_key_index(k0, set);
                if usable {
                    return Ok(());
                }
            }
        }
        let mut bidx = self.last_blk_idx;
        let mut idx = self.last_member_idx;
        for (i, &mem) in members.iter().enumerate() {
            if (i & 1023) == 0 {
                check_interrupts()?;
            }
            let hit = self
                .with_member_keys(s, mem, &mut bidx, &mut idx, |mk| {
                    if mk.len() == 1 {
                        mk[0] == k0
                    } else {
                        mk.binary_search(&k0).is_ok()
                    }
                })?
                .unwrap_or(false);
            keep[i] = hit;
        }
        self.last_blk_idx = bidx;
        self.last_member_idx = idx;
        Ok(())
    }

    pub fn probe_members_clean(
        &mut self,
        s: *const CSiftScopeSection,
        keys: &[i64],
        members: &[i64],
        keep: &mut [bool],
    ) -> Result<(), SiftError> {
        if !self.valid || keys.is_empty() {
            keep.fill(false);
            return Ok(());
        }
        if keys.len() == 1 {
            let k0 = keys[0];
            if let Some(first) = self.key_indexes.first_mut() {
                if first.key == k0 && !matches!(first.set, KeyMemberSet::TooLarge) {
                    self.key_index_clock = self.key_index_clock.wrapping_add(1);
                    first.last_used = self.key_index_clock;
                    return first.set.probe_slice(members, keep);
                }
            }
            return self.probe_single_key(s, k0, members, keep);
        }
        let mut skeys = keys.to_vec();
        skeys.sort_unstable();
        skeys.dedup();
        if skeys.len() == 1 {
            return self.probe_single_key(s, skeys[0], members, keep);
        }
        let mut bidx = self.last_blk_idx;
        let mut idx = self.last_member_idx;
        let small = skeys.len() <= 8;
        for (i, &mem) in members.iter().enumerate() {
            if (i & 1023) == 0 {
                check_interrupts()?;
            }
            let hit = self
                .with_member_keys(s, mem, &mut bidx, &mut idx, |mk| {
                    if small {
                        mk.iter().any(|k| skeys.contains(k))
                    } else {
                        mk.iter().any(|k| skeys.binary_search(k).is_ok())
                    }
                })?
                .unwrap_or(false);
            keep[i] = hit;
        }
        self.last_blk_idx = bidx;
        self.last_member_idx = idx;
        Ok(())
    }

    pub(super) unsafe fn route_members_keys(
        &mut self,
        s: *const CSiftScopeSection,
        members: &[i64],
        keys_out: &mut *mut i64,
        nkeys_out: &mut u32,
        multi_out: *mut CSiftScopeMultiKeyList,
        keyless_out: &mut *mut i64,
        nkeyless_out: &mut u32,
    ) -> Result<(), SiftError> {
        unsafe {
            ptr::write_bytes(multi_out, 0, 1);
            if members.is_empty() {
                let (kbuf, klbuf) = (
                    copy_slice_to_pg::<i64>(&[], 16)?,
                    copy_slice_to_pg::<i64>(&[], 1)?,
                );
                (*keys_out, *keyless_out, *nkeys_out, *nkeyless_out) = (kbuf, klbuf, 0, 0);
                return Ok(());
            }
            if !self.valid {
                let (kbuf, klbuf) = (
                    copy_slice_to_pg::<i64>(&[], 16)?,
                    copy_slice_to_pg(members, 1)?,
                );
                (*keys_out, *nkeys_out, *keyless_out, *nkeyless_out) =
                    (kbuf, 0, klbuf, members.len() as u32);
                return Ok(());
            }
            let mut keys_vec: Vec<i64> = Vec::with_capacity(members.len().max(16));
            let mut keyless_vec: Vec<i64> = Vec::new();
            let mut multi_offs: Vec<u32> = Vec::new();
            let mut multi_cnts: Vec<u32> = Vec::new();
            let mut multi_keys: Vec<i64> = Vec::new();
            let mut bidx = self.last_blk_idx;
            let mut idx = self.last_member_idx;
            for (i, &mem) in members.iter().enumerate() {
                if (i & 1023) == 0 {
                    check_interrupts()?;
                }
                let found = self.with_member_keys(s, mem, &mut bidx, &mut idx, |mk| {
                    if mk.len() == 1 {
                        keys_vec.push(mk[0]);
                        true
                    } else if !mk.is_empty() {
                        multi_offs.push(multi_keys.len() as u32);
                        multi_cnts.push(mk.len() as u32);
                        multi_keys.extend_from_slice(mk);
                        true
                    } else {
                        false
                    }
                })?;
                if !found.unwrap_or(false) {
                    keyless_vec.push(mem);
                }
            }
            self.last_blk_idx = bidx;
            self.last_member_idx = idx;
            finish_route_members_keys(
                &mut keys_vec,
                &keyless_vec,
                &multi_offs,
                &multi_cnts,
                &multi_keys,
                keys_out,
                nkeys_out,
                multi_out,
                keyless_out,
                nkeyless_out,
            )
        }
    }

    pub fn from_decoded_blocks(
        blocks_in: Vec<(Vec<i64>, Vec<Vec<i64>>)>,
        key_index_budget: usize,
    ) -> Self {
        let (mut first_members, mut blocks, mut decoded) = (Vec::new(), Vec::new(), Vec::new());
        let (mut nmembers, mut decoded_bytes) = (0u64, 0usize);
        for (ms, ks) in blocks_in {
            first_members.push(ms[0]);
            nmembers += ms.len() as u64;
            blocks.push(CSiftPairBlockV2 {
                first_member: ms[0],
                nmembers: ms.len() as u16,
                ..Default::default()
            });
            let blk = if ks.iter().all(|v| v.len() == 1) {
                DecodedPck2Block {
                    members: ms.into_boxed_slice(),
                    keys: ks.into_iter().map(|v| v[0]).collect(),
                    offs: Box::new([]),
                }
            } else {
                let (mut offs, mut flat) = (Vec::with_capacity(ks.len() + 1), Vec::new());
                for v in ks {
                    offs.push(flat.len() as u32);
                    flat.extend(v);
                }
                offs.push(flat.len() as u32);
                DecodedPck2Block {
                    members: ms.into_boxed_slice(),
                    keys: flat.into_boxed_slice(),
                    offs: offs.into_boxed_slice(),
                }
            };
            decoded_bytes += blk.byte_size();
            decoded.push(Some(blk));
        }
        let hdr = CSiftPairCkptV2Hdr {
            nmembers,
            nblocks: blocks.len() as u64,
            ..Default::default()
        };
        let mut cache = Self::empty_with_budget(hdr, key_index_budget);
        cache.valid = !blocks.is_empty();
        cache.first_members = first_members.into_boxed_slice();
        cache.blocks = blocks.into_boxed_slice();
        cache.decoded = decoded.into_boxed_slice();
        cache.decoded_bytes = decoded_bytes;
        cache
    }

    pub fn key_index_bytes(&self) -> usize {
        self.key_index_bytes
    }

    pub fn has_key_index(&self, key: i64) -> bool {
        self.key_indexes.iter().any(|e| e.key == key)
    }

    pub fn key_index_kind(&self, key: i64) -> Option<&'static str> {
        self.key_indexes.iter().find(|e| e.key == key).map(|e| match e.set {
            KeyMemberSet::Empty => "empty",
            KeyMemberSet::Single(_) => "single",
            KeyMemberSet::Bitset { .. } => "bitset",
            KeyMemberSet::Hash32 { .. } => "hash32",
            KeyMemberSet::Hash64 { .. } => "hash64",
            KeyMemberSet::TooLarge => "too_large",
        })
    }

    pub fn key_index_is_hash_with_sentinel(&self, key: i64) -> bool {
        self.key_indexes.iter().any(|e| {
            e.key == key
                && matches!(
                    e.set,
                    KeyMemberSet::Hash32 { has_sentinel: true, .. }
                        | KeyMemberSet::Hash64 { has_sentinel: true, .. }
                )
        })
    }
}
