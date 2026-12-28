//! Pure-Rust 3-tier adaptive per-group `COUNT(DISTINCT)` engine
//! (`src/agg/accumulator.h`).

use core::mem::size_of;

use crate::distinct_du64g::Du64GCore;
use crate::distinct_u64::{SiftDuStats, du64_pair_hash};

const TIER_POOL_CLASSES: usize = 5; // 64B, 128B, 256B, 512B, 1024B
const TIER_MIN_CHUNK: u32 = 4096;
const TIER_MAX_CHUNK: u32 = 65536;
const TIER_BLOCK_MASK: u32 = 1023;
const TIER_CHUNK_SHIFT: u32 = 10;
const TIER_NO_HANDLE: u32 = u32::MAX;

pub(crate) const SIFT_TIER_EMPTY: u64 = 0;
pub const SIFT_TIER_INLINE: u64 = 1;
pub(crate) const SIFT_TIER_SLAB: u64 = 2;
pub(crate) const SIFT_TIER_BITSET: u64 = 3;
pub(crate) const SIFT_TIER_SPILLABLE: u64 = 4;

pub(crate) const SIFT_TIER_TAG_MASK: u64 = 0x7;
pub const SIFT_TIER_NAN_BIT: u64 = 0x8;
pub(crate) const SIFT_TIER_CNT_SHIFT: u32 = 4;
pub(crate) const SIFT_TIER_SLAB_SHIFT: u32 = 8;
pub(crate) const SIFT_TIER_HANDLE_SHIFT: u32 = 32;
pub(crate) const SIFT_TIER2_MAX_BITS: u64 = 8192;

/// Pure-Rust 32-byte accumulator slot mirroring `AggAcc` (`src/agg/ffi.h`).
pub use sift_abi::ffi::CSiftAggAcc as TieredAcc;

#[derive(Debug)]
struct TierPool {
    chunks: Vec<Vec<u64>>,
    chunk_blocks: Vec<u32>,
    used_in_last: u32,
    free_head: u32,
}

impl Default for TierPool {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            chunk_blocks: Vec::new(),
            used_in_last: 0,
            free_head: TIER_NO_HANDLE,
        }
    }
}

/// Pure-Rust backing state for `SiftTieredSet`.
#[derive(Debug)]
pub struct TieredSetCore {
    budget: u64,
    bytes: u64,
    pool: [TierPool; TIER_POOL_CLASSES],
}

#[inline]
const fn class_bytes(cls: usize) -> u32 {
    64u32 << cls
}

#[inline]
const fn class_words(cls: usize) -> usize {
    8usize << cls
}

#[inline]
const fn handle_chunk(h: u32) -> usize {
    (h >> TIER_CHUNK_SHIFT) as usize
}

#[inline]
const fn handle_slot(h: u32) -> usize {
    (h & TIER_BLOCK_MASK) as usize
}

#[inline]
const fn make_handle(chunk: usize, slot: u32) -> u32 {
    ((chunk as u32) << TIER_CHUNK_SHIFT) | slot
}

#[inline]
fn bitset_class_for(span_needed: u64) -> usize {
    let mut cls = 0usize;
    while cls < TIER_POOL_CLASSES - 1 && (512u64 << cls) < span_needed {
        cls += 1;
    }
    cls
}

#[inline]
fn bitset_set(bits: &mut [u64], off: u64) {
    bits[(off >> 6) as usize] |= 1u64 << (off & 63);
}

#[inline]
fn bitset_test_and_set(bits: &mut [u64], off: u64) -> bool {
    let w = &mut bits[(off >> 6) as usize];
    let bit = 1u64 << (off & 63);
    if (*w & bit) != 0 {
        return false;
    }
    *w |= bit;
    true
}

fn bitset_hi(bits: &[u64]) -> u64 {
    for (w, &word) in bits.iter().enumerate().rev() {
        if word != 0 {
            return ((w as u64) << 6) + u64::from(63 - word.leading_zeros());
        }
    }
    0
}

fn bitset_copy_shifted(dst: &mut [u64], src: &[u64], shift: u64) {
    if shift == 0 {
        dst[..src.len()].copy_from_slice(src);
        return;
    }
    for (w, &word) in src.iter().enumerate() {
        let mut m = word;
        while m != 0 {
            let bit = ((w as u64) << 6) + u64::from(m.trailing_zeros());
            bitset_set(dst, bit + shift);
            m &= m - 1;
        }
    }
}

/// Finalizes a `TieredAcc` in place into `{n=0, v0=count, v1=0, aux=has_nan}`.
pub fn tiered_finalize(acc: &mut TieredAcc) {
    let w = acc.n as u64;
    let tag = w & SIFT_TIER_TAG_MASK;
    let has_nan = i64::from((w & SIFT_TIER_NAN_BIT) != 0);
    let cnt = match tag {
        SIFT_TIER_INLINE => (w >> SIFT_TIER_CNT_SHIFT) & 0xF,
        SIFT_TIER_SLAB => (w >> SIFT_TIER_SLAB_SHIFT) & 0xFF,
        SIFT_TIER_BITSET => acc.aux as u64,
        _ => 0,
    };
    *acc = TieredAcc {
        n: 0,
        v0: cnt,
        v1: 0,
        aux: has_nan,
    };
}

struct GrowBitsetArgs<'a0> {
    acc: &'a0 mut TieredAcc,
    bcls: usize,
    h: u32,
    old_base: u64,
    old_nbits: u64,
    new_base: u64,
    nbcls: usize,
    val: u64,
}
struct PromoteBitsetToGflatArgs<'a0, 'a1, 'a2> {
    budget: u64,
    gflat: Option<&'a0 mut Du64GCore>,
    acc: &'a1 mut TieredAcc,
    gid: u32,
    bcls: usize,
    h: u32,
    base: u64,
    nbits: u64,
    val: u64,
    stats: Option<&'a2 mut SiftDuStats>,
}
impl TieredSetCore {
    pub fn new(budget: u64) -> Self {
        Self {
            budget,
            bytes: size_of::<Self>() as u64,
            pool: core::array::from_fn(|_| TierPool::default()),
        }
    }

    #[inline]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    #[inline]
    fn block_slice(&self, cls: usize, h: u32) -> &[u64] {
        let words = class_words(cls);
        let start = handle_slot(h) * words;
        &self.pool[cls].chunks[handle_chunk(h)][start..start + words]
    }

    #[inline]
    fn block_slice_mut(&mut self, cls: usize, h: u32) -> &mut [u64] {
        let words = class_words(cls);
        let start = handle_slot(h) * words;
        &mut self.pool[cls].chunks[handle_chunk(h)][start..start + words]
    }

    fn pool_alloc(&mut self, cls: usize, zero: bool) -> u32 {
        let bbytes = class_bytes(cls);
        if self.pool[cls].free_head != TIER_NO_HANDLE {
            let h = self.pool[cls].free_head;
            let next_free = self.block_slice(cls, h)[0] as u32;
            self.pool[cls].free_head = next_free;
            if zero {
                self.block_slice_mut(cls, h).fill(0);
            }
            return h;
        }
        let need_chunk = {
            let p = &self.pool[cls];
            p.chunks.is_empty() || p.used_in_last == p.chunk_blocks[p.chunks.len() - 1]
        };
        if need_chunk {
            let nchunks = self.pool[cls].chunks.len() as u32;
            let cbytes = TIER_MAX_CHUNK.min(TIER_MIN_CHUNK << nchunks.min(4));
            let blocks = cbytes / bbytes;
            if self.bytes + u64::from(cbytes) > self.budget {
                return TIER_NO_HANDLE;
            }
            self.pool[cls]
                .chunks
                .push(vec![0u64; (cbytes / 8) as usize]);
            self.pool[cls].chunk_blocks.push(blocks);
            self.pool[cls].used_in_last = 0;
            self.bytes += u64::from(cbytes);
        }
        let chunk_idx = self.pool[cls].chunks.len() - 1;
        let slot = self.pool[cls].used_in_last;
        self.pool[cls].used_in_last += 1;
        let h = make_handle(chunk_idx, slot);
        if zero {
            self.block_slice_mut(cls, h).fill(0);
        }
        h
    }

    fn pool_free(&mut self, cls: usize, h: u32) {
        let head = self.pool[cls].free_head;
        self.block_slice_mut(cls, h)[0] = u64::from(head);
        self.pool[cls].free_head = h;
    }

    fn promote_inline_to_slab(&mut self, acc: &mut TieredAcc, val: u64) -> bool {
        let nan_bit = (acc.n as u64) & SIFT_TIER_NAN_BIT;
        let h = self.pool_alloc(0, false);
        if h == TIER_NO_HANDLE {
            return false;
        }
        let vals = [acc.v0, acc.v1 as u64, acc.aux as u64, val];
        self.block_slice_mut(0, h)[..4].copy_from_slice(&vals);
        let mut mn = vals[0] as i64;
        let mut mx = mn;
        for &v in &vals[1..] {
            let x = v as i64;
            mn = mn.min(x);
            mx = mx.max(x);
        }
        acc.v0 = mn as u64;
        acc.v1 = mx;
        acc.aux = 0;
        acc.n = (SIFT_TIER_SLAB
            | nan_bit
            | (4u64 << SIFT_TIER_SLAB_SHIFT)
            | (u64::from(h) << SIFT_TIER_HANDLE_SHIFT)) as i64;
        true
    }

    fn promote_slab_to_bitset(
        &mut self,
        acc: &mut TieredAcc,
        h_slab: u32,
        mn: i64,
        mx: i64,
        val: u64,
    ) -> bool {
        let nan_bit = (acc.n as u64) & SIFT_TIER_NAN_BIT;
        let span = (mx as u64).wrapping_sub(mn as u64).wrapping_add(1);
        let bcls = bitset_class_for(span);
        let nbits = 512u64 << bcls;
        let bh = self.pool_alloc(bcls, true);
        if bh == TIER_NO_HANDLE {
            return false;
        }
        let mut slab_vals = [0u64; 32];
        slab_vals.copy_from_slice(&self.block_slice(2, h_slab)[..32]);
        let base = if (val as i64) < (slab_vals[0] as i64) {
            (mx as u64).wrapping_add(1).wrapping_sub(nbits)
        } else {
            mn as u64
        };
        let bits = self.block_slice_mut(bcls, bh);
        for &v in &slab_vals {
            bitset_set(bits, v.wrapping_sub(base));
        }
        bitset_set(bits, val.wrapping_sub(base));
        self.pool_free(2, h_slab);
        acc.v0 = base;
        acc.v1 = nbits as i64;
        acc.aux = 33;
        acc.n = (SIFT_TIER_BITSET
            | nan_bit
            | ((bcls as u64) << SIFT_TIER_CNT_SHIFT)
            | (u64::from(bh) << SIFT_TIER_HANDLE_SHIFT)) as i64;
        true
    }

    fn promote_slab_to_gflat(
        &mut self,
        budget: u64,
        gflat: Option<&mut Du64GCore>,
        acc: &mut TieredAcc,
        gid: u32,
        h_slab: u32,
        val: u64,
        mut stats: Option<&mut SiftDuStats>,
    ) -> i32 {
        let gb = budget.saturating_sub(self.bytes);
        let Some(d) = gflat else {
            return if gb < 2048 { 0 } else { -1 };
        };
        d.set_budget(gb);
        let mut slab_vals = [0u64; 32];
        slab_vals.copy_from_slice(&self.block_slice(2, h_slab)[..32]);
        for &v in &slab_vals {
            if !d.put_one(gid, v, du64_pair_hash(v, gid), stats.as_deref_mut()) {
                return 0;
            }
        }
        if !d.put_one(gid, val, du64_pair_hash(val, gid), stats) {
            return 0;
        }
        let nan_bit = (acc.n as u64) & SIFT_TIER_NAN_BIT;
        self.pool_free(2, h_slab);
        acc.n = (SIFT_TIER_SPILLABLE | nan_bit) as i64;
        acc.v0 = 0;
        acc.v1 = 0;
        acc.aux = 0;
        1
    }

    fn add_slab(
        &mut self,
        budget: u64,
        gflat: Option<&mut Du64GCore>,
        acc: &mut TieredAcc,
        gid: u32,
        val: u64,
        stats: Option<&mut SiftDuStats>,
    ) -> i32 {
        let w = acc.n as u64;
        let cls = ((w >> SIFT_TIER_CNT_SHIFT) & 0xF) as usize;
        let cnt = ((w >> SIFT_TIER_SLAB_SHIFT) & 0xFF) as usize;
        let h = (w >> SIFT_TIER_HANDLE_SHIFT) as u32;
        if self.block_slice(cls, h)[..cnt].contains(&val) {
            return 1;
        }
        let mn = (acc.v0 as i64).min(val as i64);
        let mx = acc.v1.max(val as i64);
        let cap = class_words(cls);
        if cnt < cap {
            self.block_slice_mut(cls, h)[cnt] = val;
            acc.v0 = mn as u64;
            acc.v1 = mx;
            acc.n = ((w & !0xFF00u64) | (((cnt + 1) as u64) << SIFT_TIER_SLAB_SHIFT)) as i64;
            return 1;
        }
        if cls < 2 {
            let nh = self.pool_alloc(cls + 1, false);
            if nh == TIER_NO_HANDLE {
                return 0;
            }
            let old_copy: Vec<u64> = self.block_slice(cls, h)[..cnt].to_vec();
            let nblk = self.block_slice_mut(cls + 1, nh);
            nblk[..cnt].copy_from_slice(&old_copy);
            nblk[cnt] = val;
            self.pool_free(cls, h);
            acc.v0 = mn as u64;
            acc.v1 = mx;
            acc.n = (SIFT_TIER_SLAB
                | (w & SIFT_TIER_NAN_BIT)
                | (((cls + 1) as u64) << SIFT_TIER_CNT_SHIFT)
                | (((cnt + 1) as u64) << SIFT_TIER_SLAB_SHIFT)
                | (u64::from(nh) << SIFT_TIER_HANDLE_SHIFT)) as i64;
            return 1;
        }
        if (mx as u64).wrapping_sub(mn as u64) < SIFT_TIER2_MAX_BITS {
            i32::from(self.promote_slab_to_bitset(acc, h, mn, mx, val))
        } else {
            self.promote_slab_to_gflat(budget, gflat, acc, gid, h, val, stats)
        }
    }

    fn grow_bitset(
        &mut self,
        GrowBitsetArgs {
            acc,
            bcls,
            h,
            old_base,
            old_nbits,
            new_base,
            nbcls,
            val,
        }: GrowBitsetArgs<'_>,
    ) -> bool {
        let nan_bit = (acc.n as u64) & SIFT_TIER_NAN_BIT;
        let shift = old_base.wrapping_sub(new_base);
        let nwords = (old_nbits >> 6) as usize;
        let nh;
        if nbcls == bcls {
            let mut tmp = [0u64; (SIFT_TIER2_MAX_BITS / 64) as usize];
            {
                let old_bits = &self.block_slice(bcls, h)[..nwords];
                bitset_copy_shifted(&mut tmp[..nwords], old_bits, shift);
                bitset_set(&mut tmp[..nwords], val.wrapping_sub(new_base));
            }
            self.block_slice_mut(bcls, h)[..nwords].copy_from_slice(&tmp[..nwords]);
            nh = h;
        } else {
            nh = self.pool_alloc(nbcls, true);
            if nh == TIER_NO_HANDLE {
                return false;
            }
            let old_copy: Vec<u64> = self.block_slice(bcls, h)[..nwords].to_vec();
            let dst = self.block_slice_mut(nbcls, nh);
            bitset_copy_shifted(dst, &old_copy, shift);
            bitset_set(dst, val.wrapping_sub(new_base));
            self.pool_free(bcls, h);
        }
        acc.v0 = new_base;
        acc.v1 = (512u64 << nbcls) as i64;
        acc.aux += 1;
        acc.n = (SIFT_TIER_BITSET
            | nan_bit
            | ((nbcls as u64) << SIFT_TIER_CNT_SHIFT)
            | (u64::from(nh) << SIFT_TIER_HANDLE_SHIFT)) as i64;
        true
    }

    fn promote_bitset_to_gflat(
        &mut self,
        PromoteBitsetToGflatArgs {
            budget,
            gflat,
            acc,
            gid,
            bcls,
            h,
            base,
            nbits,
            val,
            mut stats,
        }: PromoteBitsetToGflatArgs<'_, '_, '_>,
    ) -> i32 {
        let gb = budget.saturating_sub(self.bytes);
        let Some(d) = gflat else {
            return if gb < 2048 { 0 } else { -1 };
        };
        d.set_budget(gb);
        let nwords = (nbits >> 6) as usize;
        let bits_copy: Vec<u64> = self.block_slice(bcls, h)[..nwords].to_vec();
        for (w, &word) in bits_copy.iter().enumerate() {
            let mut m = word;
            while m != 0 {
                let bit = ((w as u64) << 6) + u64::from(m.trailing_zeros());
                let v = base.wrapping_add(bit);
                if !d.put_one(gid, v, du64_pair_hash(v, gid), stats.as_deref_mut()) {
                    return 0;
                }
                m &= m - 1;
            }
        }
        if !d.put_one(gid, val, du64_pair_hash(val, gid), stats) {
            return 0;
        }
        let nan_bit = (acc.n as u64) & SIFT_TIER_NAN_BIT;
        self.pool_free(bcls, h);
        acc.n = (SIFT_TIER_SPILLABLE | nan_bit) as i64;
        acc.v0 = 0;
        acc.v1 = 0;
        acc.aux = 0;
        1
    }

    fn add_bitset(
        &mut self,
        budget: u64,
        gflat: Option<&mut Du64GCore>,
        acc: &mut TieredAcc,
        gid: u32,
        val: u64,
        stats: Option<&mut SiftDuStats>,
    ) -> i32 {
        let w = acc.n as u64;
        let bcls = ((w >> SIFT_TIER_CNT_SHIFT) & 0xF) as usize;
        let h = (w >> SIFT_TIER_HANDLE_SHIFT) as u32;
        let base = acc.v0;
        let nbits = acc.v1 as u64;
        let off = val.wrapping_sub(base);
        if off < nbits {
            if bitset_test_and_set(self.block_slice_mut(bcls, h), off) {
                acc.aux += 1;
            }
            return 1;
        }
        let back = base.wrapping_sub(val);
        if back < SIFT_TIER2_MAX_BITS {
            let nwords = (nbits >> 6) as usize;
            let hi = bitset_hi(&self.block_slice(bcls, h)[..nwords]);
            let need_span = hi + 1 + back;
            if need_span <= SIFT_TIER2_MAX_BITS && ((acc.aux + 1) as u64) * 32 >= need_span {
                let target = if need_span > nbits - (nbits >> 2) && nbits < SIFT_TIER2_MAX_BITS {
                    SIFT_TIER2_MAX_BITS.min(need_span.max(nbits + 1))
                } else {
                    need_span.max(nbits)
                };
                let nbcls = bitset_class_for(target);
                let new_nbits = 512u64 << nbcls;
                let slack = new_nbits - need_span;
                let shift = back + slack - (slack >> 2);
                return i32::from(self.grow_bitset(GrowBitsetArgs {
                    acc,
                    bcls,
                    h,
                    old_base: base,
                    old_nbits: nbits,
                    new_base: base.wrapping_sub(shift),
                    nbcls,
                    val,
                }));
            }
        } else if off < SIFT_TIER2_MAX_BITS && ((acc.aux + 1) as u64) * 32 > off {
            return i32::from(self.grow_bitset(GrowBitsetArgs {
                acc,
                bcls,
                h,
                old_base: base,
                old_nbits: nbits,
                new_base: base,
                nbcls: bitset_class_for(off + 1),
                val,
            }));
        }
        self.promote_bitset_to_gflat(PromoteBitsetToGflatArgs {
            budget,
            gflat,
            acc,
            gid,
            bcls,
            h,
            base,
            nbits,
            val,
            stats,
        })
    }

    pub fn add_slow_tier(
        ts: Option<&mut Self>,
        gflat: Option<&mut Du64GCore>,
        budget: u64,
        acc: &mut TieredAcc,
        gid: u32,
        val: u64,
        stats: Option<&mut SiftDuStats>,
    ) -> i32 {
        let tag = (acc.n as u64) & SIFT_TIER_TAG_MASK;
        if tag == SIFT_TIER_SPILLABLE {
            let ts_b = ts.as_ref().map_or(0, |t| t.bytes);
            let gb = budget.saturating_sub(ts_b);
            let Some(d) = gflat else {
                return if gb < 2048 { 0 } else { -1 };
            };
            d.set_budget(gb);
            return i32::from(d.put_one(gid, val, du64_pair_hash(val, gid), stats));
        }
        let Some(t) = ts else {
            return 0;
        };
        let gflat_b = gflat.as_ref().map_or(0, |d| d.bytes());
        t.budget = budget.saturating_sub(gflat_b);
        if tag == SIFT_TIER_INLINE {
            return i32::from(t.promote_inline_to_slab(acc, val));
        }
        if tag == SIFT_TIER_SLAB {
            return t.add_slab(budget, gflat, acc, gid, val, stats);
        }
        t.add_bitset(budget, gflat, acc, gid, val, stats)
    }

    pub(crate) fn drain_inline_acc(acc: &mut TieredAcc, out: &mut [u64]) -> u32 {
        let w = acc.n as u64;
        let has_nan = i64::from((w & SIFT_TIER_NAN_BIT) != 0);
        let cnt = ((w >> SIFT_TIER_CNT_SHIFT) & 0xF) as usize;
        let vals = [acc.v0, acc.v1 as u64, acc.aux as u64];
        let take = cnt.min(3).min(out.len());
        out[..take].copy_from_slice(&vals[..take]);
        *acc = TieredAcc {
            n: 0,
            v0: 0,
            v1: 0,
            aux: has_nan,
        };
        take as u32
    }

    pub(crate) fn drain_values(&mut self, acc: &mut TieredAcc, out: &mut [u64]) -> u32 {
        let w = acc.n as u64;
        let tag = w & SIFT_TIER_TAG_MASK;
        let has_nan = i64::from((w & SIFT_TIER_NAN_BIT) != 0);
        if w == 0 {
            return 0;
        }
        if tag == SIFT_TIER_INLINE {
            return Self::drain_inline_acc(acc, out);
        }
        let mut n = 0usize;
        match tag {
            SIFT_TIER_SLAB => {
                let cls = ((w >> SIFT_TIER_CNT_SHIFT) & 0xF) as usize;
                let cnt = ((w >> SIFT_TIER_SLAB_SHIFT) & 0xFF) as usize;
                let h = (w >> SIFT_TIER_HANDLE_SHIFT) as u32;
                let take = cnt.min(out.len());
                out[..take].copy_from_slice(&self.block_slice(cls, h)[..take]);
                n = take;
                self.pool_free(cls, h);
            }
            SIFT_TIER_BITSET => {
                let bcls = ((w >> SIFT_TIER_CNT_SHIFT) & 0xF) as usize;
                let h = (w >> SIFT_TIER_HANDLE_SHIFT) as u32;
                let base = acc.v0;
                let nwords = ((acc.v1 as u64) >> 6) as usize;
                for (wi, &word) in self.block_slice(bcls, h)[..nwords].iter().enumerate() {
                    let mut m = word;
                    while m != 0 {
                        let bit = ((wi as u64) << 6) + u64::from(m.trailing_zeros());
                        if n < out.len() {
                            out[n] = base.wrapping_add(bit);
                            n += 1;
                        }
                        m &= m - 1;
                    }
                }
                self.pool_free(bcls, h);
            }
            _ => {}
        }
        *acc = TieredAcc {
            n: 0,
            v0: 0,
            v1: 0,
            aux: has_nan,
        };
        n as u32
    }

    pub fn drain_collect(ts: Option<&mut Self>, acc: &mut TieredAcc, out: &mut [u64]) -> u32 {
        if acc.n == 0 || out.is_empty() {
            let has_nan = i64::from(((acc.n as u64) & SIFT_TIER_NAN_BIT) != 0);
            if acc.n != 0 {
                *acc = TieredAcc {
                    n: 0,
                    v0: 0,
                    v1: 0,
                    aux: has_nan,
                };
            }
            return 0;
        }
        let w = acc.n as u64;
        let tag = w & SIFT_TIER_TAG_MASK;
        let has_nan = i64::from((w & SIFT_TIER_NAN_BIT) != 0);
        if tag == SIFT_TIER_INLINE {
            return Self::drain_inline_acc(acc, out);
        }
        if tag == SIFT_TIER_SPILLABLE || tag == SIFT_TIER_EMPTY {
            *acc = TieredAcc {
                n: 0,
                v0: 0,
                v1: 0,
                aux: has_nan,
            };
            return 0;
        }
        ts.map_or(0, |t| t.drain_values(acc, out))
    }
}
