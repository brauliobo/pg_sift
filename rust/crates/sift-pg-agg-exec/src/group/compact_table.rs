//! A group table whose slots are a few words: the key, the count and the sums of a group.
//!
//! A slot is named by the index of its first word. The slot behind the last one is the group of a null key.
use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::c::sift_host_limit_get;
use crate::group::table_mem::{TableBuf, TableMem};
use core::mem::size_of;
use sift_agg_group::keytab::{compact_str_find_off, compact_str_probe};
use sift_ht::hash::hash1;
/// Where the words of a slot are.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CompactLayout {
    /// Words of the key.
    pub kw: usize,
    /// Words of a slot, a power of two.
    pub sw: usize,
    /// The first word of the sums.
    pub sum0: usize,
    /// The word that holds the count, above `cshift` bits.
    pub cw: usize,
    pub cshift: u32,
    pub cinc: u64,
    /// The bits of the last key word that belong to the key.
    pub last_mask: u64,
    /// The count shares the last key word.
    pub cnt_hi: bool,
    /// The only key is a text that the slot itself points to.
    pub strm: bool,
}
sift_pg_base::from_zeros!(CompactLayout);
fn slot_words(need: usize) -> usize {
    need.max(2).next_power_of_two()
}
impl CompactLayout {
    /// `text_alone`: the only key is a text. `None`: a slot would be longer than `max_words`.
    pub fn new(kw: usize, sums: usize, text_alone: bool, key1_u32: bool, max_words: usize) -> Option<Self> {
        let strm = text_alone && kw == 1 && sums == 0;
        let need = kw + 1 + sums;
        let cnt_hi = strm || (key1_u32 && kw == 2 && slot_words(need - 1) < slot_words(need));
        let need = need - usize::from(cnt_hi);
        let cshift = if cnt_hi { 32 } else { 0 };
        (kw > 0 && need <= max_words).then_some(Self {
            kw,
            sw: slot_words(need),
            sum0: if cnt_hi { kw } else { kw + 1 },
            cw: if cnt_hi { 1 } else { kw },
            cshift,
            cinc: 1 << cshift,
            last_mask: if cnt_hi && !strm { u32::MAX.into() } else { u64::MAX },
            cnt_hi,
            strm,
        })
    }
    pub fn key_hash(&self, key: &[u64]) -> u64 {
        let last = key.len() - 1;
        let high = if self.kw == 2 && self.cnt_hi { key[last] & self.last_mask } else { key[last] };
        key[..last].iter().rev().fold(hash1(high), |h, word| hash1(word ^ h))
    }
    #[inline(always)]
    pub fn count(&self, slot: &[u64]) -> u64 {
        slot[self.cw] >> self.cshift
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct Text {
    hash: u64,
    off: u32,
    len: u32,
}
sift_pg_base::from_zeros!(Text);
#[repr(C)]
#[derive(Debug)]
pub struct CompactTable {
    pub layout: CompactLayout,
    slots: TableBuf<u64>,
    cap: usize,
    count: usize,
    /// Numbers of texts plus one, by hash.
    ids: TableBuf<u32>,
    texts: TableBuf<Text>,
    bytes: TableBuf<u8>,
}
sift_pg_base::from_zeros!(CompactTable);
fn fits<T>(n: usize) -> Option<usize> {
    (n.saturating_mul(size_of::<T>()) <= PG_MAX_ALLOC_SIZE as usize).then_some(n)
}
impl CompactTable {
    /// `cap`: a power of two. `None`: the memory is used up.
    pub fn new(mem: TableMem, layout: CompactLayout, cap: usize) -> Option<Self> {
        let slots = TableBuf::zeroed(mem, (cap + 1) * layout.sw)?;
        Some(Self {
            layout,
            slots,
            cap,
            count: 0,
            ids: TableBuf::new(mem),
            texts: TableBuf::new(mem),
            bytes: TableBuf::new(mem),
        })
    }
    pub fn free(&mut self) {
        self.slots.free();
        self.ids.free();
        self.texts.free();
        self.bytes.free();
        (self.cap, self.count) = (0, 0);
    }
    /// The groups, without the one of a null key.
    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }
    #[inline]
    pub const fn cap(&self) -> usize {
        self.cap
    }
    #[inline(always)]
    pub const fn null_group(&self) -> usize {
        self.cap * self.layout.sw
    }
    #[inline(always)]
    pub fn slot(&self, at: usize) -> &[u64] {
        &self.slots[at..][..self.layout.sw]
    }
    #[inline(always)]
    pub fn slot_mut(&mut self, at: usize) -> &mut [u64] {
        &mut self.slots[at..][..self.layout.sw]
    }
    /// The words of all slots, for a caller that changes many of them.
    #[inline(always)]
    pub fn words_mut(&mut self) -> &mut [u64] {
        &mut self.slots
    }
    #[inline]
    pub fn count_at(&self, at: usize) -> u64 {
        self.layout.count(self.slot(at))
    }
    #[inline(always)]
    pub fn add_rows(&mut self, at: usize, rows: u64) {
        let word = &mut self.slots[at + self.layout.cw];
        *word = word.wrapping_add(rows << self.layout.cshift);
    }
    /// The first slot from `at` on that a group has, the one of a null key included.
    pub fn next_group(&self, at: usize) -> Option<usize> {
        (at..self.slots.len()).step_by(self.layout.sw).find(|&at| self.count_at(at) != 0)
    }
    pub fn groups(&self) -> impl Iterator<Item = usize> {
        core::iter::successors(self.next_group(0), |&at| self.next_group(at + self.layout.sw))
    }
    /// Drops the groups and keeps the texts.
    pub fn clear(&mut self) {
        self.slots.fill(0);
        self.count = 0;
    }
    /// The slot of a key, which the first caller claims. The caller made room with [`reserve`](Self::reserve) and
    /// counts a row in the slot before the next search.
    #[inline(always)]
    pub fn find(&mut self, hash: u64, key: &[u64]) -> usize {
        let CompactLayout { kw, sw, cw, cshift, last_mask, .. } = self.layout;
        let (key, slots, last) = (&key[..kw], &mut *self.slots, kw - 1);
        let mut i = hash as usize & (self.cap - 1);
        loop {
            let at = i * sw;
            let slot = &mut slots[at..at + sw];
            if slot[cw] >> cshift == 0 {
                slot[..kw].copy_from_slice(key);
                self.count += 1;
                return at;
            }
            if slot[..last] == key[..last] && (slot[last] ^ key[last]) & last_mask == 0 {
                return at;
            }
            i = (i + 1) & (self.cap - 1);
        }
    }
    /// Like [`find`](Self::find) with a key of one word, and counts the row.
    #[inline(always)]
    pub fn count_word(&mut self, key: u64) -> usize {
        let CompactLayout { sw, cw, cshift, cinc, last_mask, .. } = self.layout;
        let mut i = hash1(key) as usize & (self.cap - 1);
        loop {
            let at = i * sw;
            let slot = &mut self.slots[at..at + sw];
            let count = slot[cw];
            if count >> cshift == 0 {
                slot[0] = key;
                slot[cw] = slot[cw].wrapping_add(cinc);
                self.count += 1;
                return at;
            }
            if (slot[0] ^ key) & last_mask == 0 {
                slot[cw] = count.wrapping_add(cinc);
                return at;
            }
            i = (i + 1) & (self.cap - 1);
        }
    }
    /// Room for `n` more groups. `false`: that takes more than `budget` bytes, or the memory is used up.
    pub fn reserve(&mut self, n: u64, budget: u64) -> bool {
        while (self.count as u64).saturating_add(n).saturating_mul(8) > (self.cap as u64).saturating_mul(5) {
            if !self.grow(budget) {
                return false;
            }
        }
        true
    }
    fn grow(&mut self, budget: u64) -> bool {
        let layout = self.layout;
        let peak = (self.cap * layout.sw * size_of::<u64>()).saturating_mul(3).saturating_add(self.text_bytes());
        if peak as u64 > budget {
            return false;
        }
        let Some(slots) = TableBuf::zeroed(self.slots_mem(), (2 * self.cap + 1) * layout.sw) else { return false };
        let mut old = core::mem::replace(&mut self.slots, slots);
        let mask = 2 * self.cap - 1;
        let null_group = self.null_group();
        for slot in old[..null_group].chunks_exact(layout.sw).filter(|slot| layout.count(slot) != 0) {
            let hash = if layout.strm { u64::from(slot[0] as u32) } else { layout.key_hash(&slot[..layout.kw]) };
            let mut i = hash as usize & mask;
            while layout.count(&self.slots[i * layout.sw..][..layout.sw]) != 0 {
                i = (i + 1) & mask;
            }
            self.slots[i * layout.sw..][..layout.sw].copy_from_slice(slot);
        }
        self.cap *= 2;
        let new_null_group = self.null_group();
        self.slots[new_null_group..].copy_from_slice(&old[null_group..]);
        old.free();
        true
    }
    const fn slots_mem(&self) -> TableMem {
        self.slots.mem()
    }
    fn text_bytes(&self) -> usize {
        self.ids.cap() * size_of::<u32>() + self.texts.cap() * size_of::<Text>() + self.bytes.cap()
    }
    pub fn bytes(&self) -> usize {
        self.cap * self.layout.sw * size_of::<u64>() + self.text_bytes()
    }

    fn ids_for(&self, n: usize) -> Option<usize> {
        let mut cap = self.ids.cap();
        while 2 * n > cap {
            cap = if cap == 0 { 1024 } else { 2 * cap };
        }
        fits::<u32>(cap)
    }
    fn texts_for(&self, n: usize) -> Option<usize> {
        let cap = self.texts.cap();
        fits::<Text>(if n <= cap { cap } else { n.max(2 * cap).max(1024) })
    }
    fn bytes_for(&self, need: usize) -> Option<usize> {
        let cap = self.bytes.cap();
        if cap != 0 && need <= cap {
            return Some(cap);
        }
        // SAFETY: the name is a C string.
        let limit = unsafe { sift_host_limit_get(c"max_wide_alloc_bytes".as_ptr(), PG_MAX_ALLOC_SIZE as i64) } as usize;
        (need <= limit).then(|| cap.saturating_mul(2).max(need).max(4096).min(limit))
    }
    /// The bytes of the table while it takes `n` more texts of `bytes` bytes in all, `None` when it cannot.
    pub fn peak_with_texts(&self, n: usize, bytes: usize) -> Option<usize> {
        let all = self.texts.len() + n;
        let (ids, texts) =
            if n == 0 { (self.ids.cap(), self.texts.cap()) } else { (self.ids_for(all)?, self.texts_for(all)?) };
        let room = self.bytes_for(self.bytes.len().saturating_add(bytes))?;
        let copy = |new: usize, old: usize, size: usize| if new == old { 0 } else { new * size };
        Some(
            self.bytes()
                + copy(ids, self.ids.cap(), size_of::<u32>())
                + copy(texts, self.texts.cap(), size_of::<Text>())
                + copy(room, self.bytes.cap(), 1),
        )
    }
    /// Room for `bytes` more bytes of text.
    pub fn reserve_bytes(&mut self, bytes: usize) -> bool {
        self.bytes_for(self.bytes.len().saturating_add(bytes)).is_some_and(|cap| self.bytes.grow_to(cap))
    }
    /// Room for `n` more texts of `bytes` bytes in all.
    pub fn reserve_texts(&mut self, n: usize, bytes: usize) -> bool {
        let all = self.texts.len() + n;
        self.ids_for(all).is_some_and(|cap| self.grow_ids(cap))
            && self.texts_for(all).is_some_and(|cap| self.texts.grow_to(cap))
            && self.reserve_bytes(bytes)
    }
    fn grow_ids(&mut self, cap: usize) -> bool {
        if cap == self.ids.cap() {
            return true;
        }
        let Some(mut ids) = TableBuf::<u32>::zeroed(self.slots_mem(), cap) else { return false };
        for (id, text) in self.texts.iter().enumerate() {
            let mut i = text.hash as usize & (cap - 1);
            while ids[i] != 0 {
                i = (i + 1) & (cap - 1);
            }
            ids[i] = id as u32 + 1;
        }
        core::mem::replace(&mut self.ids, ids).free();
        true
    }
    /// The number of a text, a new one when the table does not have it. `None`: the memory is used up.
    pub fn intern(&mut self, hash: u64, text: &[u8]) -> Option<u32> {
        if !self.reserve_ids(1) {
            return None;
        }
        let mask = self.ids.len() - 1;
        let mut i = hash as usize & mask;
        while self.ids[i] != 0 {
            let id = self.ids[i] - 1;
            if self.texts[id as usize].hash == hash && self.text(id) == text {
                return Some(id);
            }
            i = (i + 1) & mask;
        }
        if !self.reserve_texts(1, text.len()) {
            return None;
        }
        let id = self.texts.len() as u32;
        self.texts.extend(&[Text { hash, off: self.bytes.len() as u32, len: text.len() as u32 }]);
        self.bytes.extend(text);
        self.ids[i] = id + 1;
        Some(id)
    }
    fn reserve_ids(&mut self, n: usize) -> bool {
        self.ids_for(self.texts.len() + n).is_some_and(|cap| self.grow_ids(cap))
    }
    pub fn text(&self, id: u32) -> &[u8] {
        let Text { off, len, .. } = self.texts[id as usize];
        &self.bytes[off as usize..][..len as usize]
    }

    /// The text of a slot whose only key it is.
    pub fn own_text(&self, at: usize) -> &[u8] {
        let slot = self.slot(at);
        &self.bytes[(slot[0] >> 32) as usize..][..slot[1] as u32 as usize]
    }
    /// The slot of a text that is the only key, which the first caller claims as in [`find`](Self::find).
    pub fn find_text(&mut self, tag: u32, text: &[u8]) -> Option<usize> {
        let CompactLayout { cw, cshift, .. } = self.layout;
        let (at, is_new) = compact_str_probe(&self.slots, self.cap as u64 - 1, cw, cshift, &self.bytes, tag, text);
        if is_new {
            if !self.reserve_bytes(text.len()) {
                return None;
            }
            let off = self.bytes.len() as u64;
            self.bytes.extend(text);
            self.slots[at..at + 2].copy_from_slice(&[u64::from(tag) | off << 32, text.len() as u64]);
            self.count += 1;
        }
        Some(at)
    }
    /// The slot whose text begins at `off`.
    pub fn slot_of_text(&self, tag: u32, off: u32) -> usize {
        compact_str_find_off(&self.slots, self.cap as u64 - 1, self.layout.cw, self.layout.cshift, tag, off)
    }
}
