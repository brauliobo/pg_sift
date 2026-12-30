//! Pure-Rust visibility map bit-math, superblock counting, and bounded LRU
//! page-visibility cache (`src/core/span.h`).

use std::collections::HashMap;

/// Even bits (`0x5555...`): all-visible bit of each heap page in a 64-bit VM word.
pub const VM_VISIBLE_BITS: u64 = 0x5555_5555_5555_5555;
/// All-visible bit mask within one VM byte (4 heap pages per byte).
pub(crate) const VM_BYTE_VISIBLE: u8 = 0x55;
/// Maximum VM map pages spanned by a single `sift_vis_range_allvisible` check.
pub const VIS_RANGE_MAP_PAGES: u64 = 8;
/// Maximum entries held in a query-scoped page visibility cache (`MEM-CORE-04`).
pub(crate) const VIS_PAGE_CACHE_MAX: usize = 4096;
/// Number of 64-bit words per heap-page offset mask (covers up to 320 offsets,
/// matching `SIFT_OFFMASK_WORDS == 5` for 8 KiB PG pages, or up to 8 words).
pub(crate) const VIS_MAX_OFFMASK_WORDS: usize = 8;

/// Mirror of C `VmPass` in `src/core/visibility/run.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VmPass {
    pub acc: u64,
    pub k: u32,
    pub visible: u32,
    pub clean: u32,
}

impl Default for VmPass {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl VmPass {
    #[inline]
    pub const fn new() -> Self {
        Self {
            acc: VM_VISIBLE_BITS,
            k: 0,
            visible: 0,
            clean: 0,
        }
    }

    /// Accumulates a slice of full 64-bit VM map words (8 words = 1 superblock).
    pub fn run_words(&mut self, words: &[u64]) {
        let mut idx = 0usize;
        let len = words.len();
        if self.k > 0 {
            let need = (8 - self.k as usize).min(len);
            for &word in &words[..need] {
                let m = word & VM_VISIBLE_BITS;
                self.visible += m.count_ones();
                self.acc &= m;
                self.k += 1;
                if self.k == 8 {
                    if self.acc == VM_VISIBLE_BITS {
                        self.clean += 1;
                    }
                    self.acc = VM_VISIBLE_BITS;
                    self.k = 0;
                }
            }
            idx = need;
        }
        while idx + 8 <= len {
            let mut acc = VM_VISIBLE_BITS;
            let mut vis = 0u32;
            for j in 0..8 {
                let m = words[idx + j] & VM_VISIBLE_BITS;
                vis += m.count_ones();
                acc &= m;
            }
            self.visible += vis;
            if acc == VM_VISIBLE_BITS {
                self.clean += 1;
            }
            idx += 8;
        }
        for &word in &words[idx..] {
            let m = word & VM_VISIBLE_BITS;
            self.visible += m.count_ones();
            self.acc &= m;
            self.k += 1;
        }
    }

    /// Accumulates the final partial 64-bit VM word covering `valid_pages`
    /// heap pages (`1..=32`) and `valid_bytes` bytes (`1..=8`).
    pub fn finish_tail_word(&mut self, raw_bytes: &[u8], valid_pages: u32) {
        let mut tail_buf = [0u8; 8];
        let copy_len = raw_bytes.len().min(8);
        tail_buf[..copy_len].copy_from_slice(&raw_bytes[..copy_len]);
        let tail = u64::from_ne_bytes(tail_buf) & VM_VISIBLE_BITS;

        let mut real_buf = [0u8; 8];
        for pg in 0..valid_pages.min(32) {
            real_buf[(pg / 4) as usize] |= 1u8 << ((pg % 4) * 2);
        }
        let real = u64::from_ne_bytes(real_buf);

        self.visible += tail.count_ones();
        self.acc &= tail | (VM_VISIBLE_BITS & !real);
        self.k += 1;
        if self.k == 8 {
            if self.acc == VM_VISIBLE_BITS {
                self.clean += 1;
            }
            self.k = 0;
        }
    }

    /// Completes any partial trailing superblock after all map pages are read.
    #[inline]
    pub fn finish(&mut self) {
        if self.k > 0 && self.acc == VM_VISIBLE_BITS {
            self.clean += 1;
        }
        self.k = 0;
    }
}

/// Checks whether every heap page in `[b0, b1)` within a single VM map page
/// has its all-visible bit set.
pub fn vm_slice_allvisible(map: &[u8], b0: u64, b1: u64) -> bool {
    let mut i = b0 / 4;
    let end = b1.div_ceil(4);
    loop {
        if i >= end {
            break;
        }
        let mut mask = VM_BYTE_VISIBLE;
        if i == b0 / 4 {
            mask &= VM_BYTE_VISIBLE << ((b0 % 4) * 2);
        }
        if i + 1 == end && !b1.is_multiple_of(4) {
            mask &= VM_BYTE_VISIBLE >> ((4 - (b1 % 4)) * 2);
        }
        if mask == VM_BYTE_VISIBLE && i + 8 <= b1 / 4 {
            let start = i as usize;
            let mut wbuf = [0u8; 8];
            wbuf.copy_from_slice(&map[start..start + 8]);
            let w = u64::from_ne_bytes(wbuf);
            if (w & VM_VISIBLE_BITS) != VM_VISIBLE_BITS {
                return false;
            }
            i += 8;
            continue;
        }
        if (map[i as usize] & mask) != mask {
            return false;
        }
        i += 1;
    }
    true
}

/// Clears bits past `heap_nblocks` in a page mask whose bit 0 corresponds to
/// heap page `first`.
#[inline]
pub fn mask_past_heap(heap_nblocks: u32, first: u64, mask: &mut [u64]) {
    let keep = (heap_nblocks as u64).saturating_sub(first);
    let first_w = (keep / 64) as usize;
    for (w, slot) in mask.iter_mut().enumerate().skip(first_w) {
        *slot &= if (w as u64) > keep / 64 {
            0
        } else {
            (1u64 << (keep % 64)) - 1
        };
    }
}

/// Extracts `pagemask.len()` 64-bit all-visible masks from `16 * pagemask.len()`
/// VM map bytes (even bits of each byte).
#[inline]
pub fn vm_bytes_to_pagemask(vmbytes: &[u8], pagemask: &mut [u64]) {
    for (w, out) in pagemask.iter_mut().enumerate() {
        let base = w * 16;
        let mut acc = 0u64;
        for byte_idx in 0..16usize {
            let b = vmbytes[base + byte_idx];
            // Extract even bits 0,2,4,6 into bits 0..4.
            let b0 = (b & 0x01) as u64;
            let b1 = ((b >> 2) & 0x01) as u64;
            let b2 = ((b >> 4) & 0x01) as u64;
            let b3 = ((b >> 6) & 0x01) as u64;
            let nibble = b0 | (b1 << 1) | (b2 << 2) | (b3 << 3);
            acc |= nibble << (byte_idx * 4);
        }
        *out = acc;
    }
}

/// Marks bit range `[lo, hi)` (0-based bit indices) in `bits`.
#[inline]
pub fn set_bit_range(bits: &mut [u64], lo: u32, hi: u32) {
    if lo >= hi {
        return;
    }
    let mut r = lo;
    while r != hi {
        let upto = hi.min((r | 63) + 1);
        let span = upto - r;
        let mask = if span == 64 {
            !0u64
        } else {
            (1u64 << span) - 1
        };
        bits[(r / 64) as usize] |= mask << (r % 64);
        r = upto;
    }
}

// ============================================================================
// Bounded Query-Scoped Page Visibility LRU + Pinned Cache
// ============================================================================

const NIL: u32 = u32::MAX;

#[derive(Copy, Clone, Debug)]
struct CacheNode {
    blk: u32,
    full: bool,
    pinned: bool,
    last_skip: u64,
    prev: u32,
    next: u32,
    vis: [u64; VIS_MAX_OFFMASK_WORDS],
}

/// O(1) 4096-entry LRU + stream-pinned visibility cache matching
/// `SiftVisPageCache` in `src/core/visibility/visibility.c`.
#[derive(Debug)]
pub struct VisPageCache {
    index: HashMap<u32, u32>,
    nodes: Vec<CacheNode>,
    free_slots: Vec<u32>,
    lru_head: u32,
    lru_tail: u32,
    pin_head: u32,
    pin_tail: u32,
    cap: usize,
}

impl Default for VisPageCache {
    fn default() -> Self {
        Self::new(VIS_PAGE_CACHE_MAX)
    }
}

impl VisPageCache {
    pub fn new(cap: usize) -> Self {
        Self {
            index: HashMap::with_capacity(256.min(cap)),
            nodes: Vec::with_capacity(256.min(cap)),
            free_slots: Vec::new(),
            lru_head: NIL,
            lru_tail: NIL,
            pin_head: NIL,
            pin_tail: NIL,
            cap,
        }
    }

    fn unlink(&mut self, slot: u32) {
        let (pinned, prev, next) = {
            let n = &self.nodes[slot as usize];
            (n.pinned, n.prev, n.next)
        };
        let (head, tail) = if pinned {
            (&mut self.pin_head, &mut self.pin_tail)
        } else {
            (&mut self.lru_head, &mut self.lru_tail)
        };
        if prev != NIL {
            self.nodes[prev as usize].next = next;
        } else {
            *head = next;
        }
        if next != NIL {
            self.nodes[next as usize].prev = prev;
        } else {
            *tail = prev;
        }
        let n = &mut self.nodes[slot as usize];
        n.prev = NIL;
        n.next = NIL;
    }

    fn push_head(&mut self, slot: u32, pinned: bool) {
        let (head, tail) = if pinned {
            (&mut self.pin_head, &mut self.pin_tail)
        } else {
            (&mut self.lru_head, &mut self.lru_tail)
        };
        let old_head = *head;
        {
            let n = &mut self.nodes[slot as usize];
            n.pinned = pinned;
            n.prev = NIL;
            n.next = old_head;
        }
        if old_head != NIL {
            self.nodes[old_head as usize].prev = slot;
        } else {
            *tail = slot;
        }
        *head = slot;
    }

    /// Looks up `blk` for stream lookahead; if present and `full`, pins it
    /// until `seq` is consumed and returns `true` (meaning stream can skip).
    pub fn stream_try_skip(&mut self, blk: u32, seq: u64) -> bool {
        let Some(&slot) = self.index.get(&blk) else {
            return false;
        };
        if !self.nodes[slot as usize].full {
            return false;
        }
        if self.nodes[slot as usize].last_skip == 0 {
            self.unlink(slot);
            self.push_head(slot, true);
        }
        self.nodes[slot as usize].last_skip = seq;
        true
    }

    /// Unpins a single slot back to the LRU head.
    pub fn unpin_slot(&mut self, slot: u32) {
        if self.nodes[slot as usize].pinned {
            self.unlink(slot);
            self.nodes[slot as usize].last_skip = 0;
            self.push_head(slot, false);
        } else {
            self.nodes[slot as usize].last_skip = 0;
        }
    }

    /// Unpins every stream-pinned entry (called on `sift_vis_stream_end`).
    pub fn unpin_all(&mut self) {
        while self.pin_head != NIL {
            let slot = self.pin_head;
            self.unpin_slot(slot);
        }
    }

    /// Looks up or inserts `blk`, evicting the LRU tail if at capacity.
    /// Returns `Some((slot, was_found))`, or `None` if all entries are pinned.
    pub fn get_or_insert(&mut self, blk: u32) -> Option<(u32, bool)> {
        if let Some(&slot) = self.index.get(&blk) {
            if self.nodes[slot as usize].last_skip == 0 {
                self.unlink(slot);
                self.push_head(slot, false);
            }
            return Some((slot, true));
        }
        if self.index.len() >= self.cap {
            if self.lru_tail == NIL {
                return None;
            }
            let victim = self.lru_tail;
            let victim_blk = self.nodes[victim as usize].blk;
            self.unlink(victim);
            self.index.remove(&victim_blk);
            self.free_slots.push(victim);
        }
        let node = CacheNode {
            blk,
            full: false,
            pinned: false,
            last_skip: 0,
            prev: NIL,
            next: NIL,
            vis: [0u64; VIS_MAX_OFFMASK_WORDS],
        };
        let slot = if let Some(s) = self.free_slots.pop() {
            self.nodes[s as usize] = node;
            s
        } else {
            let s = self.nodes.len() as u32;
            self.nodes.push(node);
            s
        };
        self.index.insert(blk, slot);
        self.push_head(slot, false);
        Some((slot, false))
    }

    #[inline]
    pub fn is_full(&self, slot: u32) -> bool {
        self.nodes[slot as usize].full
    }

    #[inline]
    pub fn last_skip(&self, slot: u32) -> u64 {
        self.nodes[slot as usize].last_skip
    }

    #[inline]
    pub fn vis_words(&self, slot: u32) -> &[u64; VIS_MAX_OFFMASK_WORDS] {
        &self.nodes[slot as usize].vis
    }

    #[inline]
    pub fn set_full_mask(&mut self, slot: u32, words: &[u64]) {
        let n = &mut self.nodes[slot as usize];
        n.vis = [0u64; VIS_MAX_OFFMASK_WORDS];
        let copy_len = words.len().min(VIS_MAX_OFFMASK_WORDS);
        n.vis[..copy_len].copy_from_slice(&words[..copy_len]);
        n.full = true;
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.index.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }
}
