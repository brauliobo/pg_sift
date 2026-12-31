//! The best rows of all that one thread offers, in memory of a fixed size.
//!
//! A kept row stays in its slot and the heap orders the numbers of the slots. The texts of a row lie one after the
//! other in one buffer; when the text memory is used up, the texts of the kept rows move together.

use core::cmp::Ordering;
use sift_abi::agg::SIFT_STR_NULL;

/// A row as the order sees it: one that is offered or one that is kept.
pub trait Row {
    /// The number a row brings beside its words.
    fn id(&self) -> u64;
    fn word(&self, i: usize) -> u64;
    /// The text `i`, `None` for a null.
    fn text(&self, i: usize) -> Option<&[u8]>;
}

/// The order that decides which rows stay.
pub trait RowOrder {
    fn better<A: Row, B: Row>(&self, a: &A, b: &B) -> bool;
}

/// Memory for texts that is touched only as far as texts reach.
pub trait TextMemory {
    /// How many bytes there can be.
    fn limit(&self) -> usize;
    /// The bytes that were asked for so far.
    fn bytes(&self) -> &[u8];
    /// The bytes so far, at least `len` of them; `len` is at most the limit.
    fn reach(&mut self, len: usize) -> &mut [u8];
}

/// How many rows are kept, and the words and texts of each.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub k: usize,
    pub words: usize,
    pub texts: usize,
}

const ID: usize = 0;
const TEXT_AT: usize = 1;
const TEXT_ROOM: usize = 2;
const HEAD: usize = 3;

impl Shape {
    /// The length of the numbers that [`KeptRows::new`] takes.
    pub const fn numbers(&self) -> usize {
        self.k * self.record()
    }
    /// The length of the small numbers that [`KeptRows::new`] takes.
    pub const fn small(&self) -> usize {
        self.k * (2 + self.texts)
    }
    const fn record(&self) -> usize {
        HEAD + self.words
    }
}

#[derive(Debug)]
pub struct KeptRows<'m, T> {
    shape: Shape,
    len: usize,
    records: &'m mut [u64],
    /// Slots as a binary heap, the worst row first.
    heap: &'m mut [u32],
    scratch: &'m mut [u32],
    lens: &'m mut [u32],
    text: T,
    text_used: usize,
}

/// A row that [`KeptRows`] holds.
#[derive(Clone, Copy, Debug)]
pub struct Kept<'r> {
    record: &'r [u64],
    lens: &'r [u32],
    text: &'r [u8],
}

const fn bytes(len: u32) -> usize {
    if len == SIFT_STR_NULL { 0 } else { len as usize }
}

fn total(lens: &[u32]) -> usize {
    lens.iter().map(|&len| bytes(len)).sum()
}

impl<'r> Kept<'r> {
    pub fn words(&self) -> &'r [u64] {
        &self.record[HEAD..]
    }
}

impl Row for Kept<'_> {
    fn id(&self) -> u64 {
        self.record[ID]
    }
    fn word(&self, i: usize) -> u64 {
        self.record[HEAD + i]
    }
    fn text(&self, i: usize) -> Option<&[u8]> {
        let len = self.lens[i];
        (len != SIFT_STR_NULL).then(|| &self.text[total(&self.lens[..i])..][..len as usize])
    }
}

impl<'m, T: TextMemory> KeptRows<'m, T> {
    /// `numbers` and `small` are as long as `shape` says.
    pub fn new(shape: Shape, numbers: &'m mut [u64], small: &'m mut [u32], text: T) -> Self {
        assert!(numbers.len() == shape.numbers() && small.len() == shape.small(), "memory of another shape");
        let (heap, rest) = small.split_at_mut(shape.k);
        let (scratch, lens) = rest.split_at_mut(shape.k);
        Self { shape, len: 0, records: numbers, heap, scratch, lens, text, text_used: 0 }
    }

    /// The slots of the kept rows, in no order that a caller may use.
    pub fn slots(&self) -> &[u32] {
        &self.heap[..self.len]
    }

    pub fn row(&self, slot: u32) -> Kept<'_> {
        let (slot, record) = (slot as usize, self.shape.record());
        let record = &self.records[slot * record..][..record];
        let lens = &self.lens[slot * self.shape.texts..][..self.shape.texts];
        Kept { record, lens, text: &self.text.bytes()[record[TEXT_AT] as usize..][..total(lens)] }
    }

    /// The row that the next better one replaces, once all places are taken.
    pub fn worst(&self) -> Option<Kept<'_>> {
        (self.len == self.shape.k && self.len > 0).then(|| self.row(self.heap[0]))
    }

    /// Keeps `row` when it is among the best so far. `false`: its texts have no room.
    #[must_use]
    pub fn offer<R: Row>(&mut self, row: &R, order: &impl RowOrder) -> bool {
        if self.len < self.shape.k {
            let slot = self.len;
            self.record_mut(slot)[..HEAD].fill(0);
            if !self.store(slot, row) {
                return false;
            }
            self.heap[slot] = slot as u32;
            self.len += 1;
            self.sift_up(slot, order);
            return true;
        }
        if !self.worst().is_some_and(|worst| order.better(row, &worst)) {
            return true;
        }
        if !self.store(self.heap[0] as usize, row) {
            return false;
        }
        self.sift_down(order);
        true
    }

    fn record_mut(&mut self, slot: usize) -> &mut [u64] {
        let record = self.shape.record();
        &mut self.records[slot * record..][..record]
    }

    fn store(&mut self, slot: usize, row: &impl Row) -> bool {
        let Shape { words, texts, .. } = self.shape;
        let need = (0..texts).filter_map(|i| row.text(i)).map(<[u8]>::len).sum::<usize>();
        if need > self.record_mut(slot)[TEXT_ROOM] as usize {
            let Some(at) = self.text_room(slot, need) else { return false };
            let record = self.record_mut(slot);
            (record[TEXT_AT], record[TEXT_ROOM]) = (at as u64, need as u64);
        }
        let record = self.record_mut(slot);
        record[ID] = row.id();
        for (i, word) in record[HEAD..][..words].iter_mut().enumerate() {
            *word = row.word(i);
        }
        let mut at = record[TEXT_AT] as usize;
        let bytes = self.text.reach(at + need);
        for (i, len) in self.lens[slot * texts..][..texts].iter_mut().enumerate() {
            let Some(text) = row.text(i) else {
                *len = SIFT_STR_NULL;
                continue;
            };
            bytes[at..][..text.len()].copy_from_slice(text);
            *len = text.len() as u32;
            at += text.len();
        }
        true
    }

    fn text_room(&mut self, slot: usize, need: usize) -> Option<usize> {
        if need > self.text.limit() - self.text_used && !self.move_texts_together(slot, need) {
            return None;
        }
        let at = self.text_used;
        self.text_used += need;
        Some(at)
    }

    /// Frees the text of `replaced` and all room between the others, when `need` bytes fit then.
    fn move_texts_together(&mut self, replaced: usize, need: usize) -> bool {
        let (record, texts) = (self.shape.record(), self.shape.texts);
        let len_of = |lens: &[u32], slot: u32| total(&lens[slot as usize * texts..][..texts]);
        let mut n = 0;
        let mut live = 0;
        for &slot in self.heap[..self.len].iter().filter(|&&slot| slot as usize != replaced) {
            self.scratch[n] = slot;
            n += 1;
            live += len_of(self.lens, slot);
        }
        if live + need > self.text.limit() {
            return false;
        }
        let order = &mut self.scratch[..n];
        order.sort_unstable_by_key(|&slot| self.records[slot as usize * record + TEXT_AT]);
        let bytes = self.text.reach(self.text_used);
        self.text_used = 0;
        for &slot in &*order {
            let len = len_of(self.lens, slot);
            let place = &mut self.records[slot as usize * record..][TEXT_AT..HEAD];
            let from = place[0] as usize;
            bytes.copy_within(from..from + len, self.text_used);
            place.copy_from_slice(&[self.text_used as u64, len as u64]);
            self.text_used += len;
        }
        true
    }

    fn better_at(&self, a: usize, b: usize, order: &impl RowOrder) -> bool {
        order.better(&self.row(self.heap[a]), &self.row(self.heap[b]))
    }

    fn sift_up(&mut self, mut at: usize, order: &impl RowOrder) {
        while at > 0 {
            let parent = (at - 1) / 2;
            if !self.better_at(parent, at, order) {
                return;
            }
            self.heap.swap(at, parent);
            at = parent;
        }
    }

    fn sift_down(&mut self, order: &impl RowOrder) {
        let mut at = 0;
        loop {
            let mut worst = at;
            for child in [2 * at + 1, 2 * at + 2] {
                if child < self.len && self.better_at(worst, child, order) {
                    worst = child;
                }
            }
            if worst == at {
                return;
            }
            self.heap.swap(at, worst);
            at = worst;
        }
    }
}

/// The best `k` rows of several threads, best first: the thread in the high and the slot in the low half of each
/// number of `order`, which has room for all their rows.
pub fn merge<'o, 'r, 'm: 'r, T: TextMemory + 'r>(
    threads: usize,
    kept: impl Fn(usize) -> &'r KeptRows<'m, T>,
    by: &impl RowOrder,
    order: &'o mut [u64],
) -> impl Iterator<Item = (usize, u32)> {
    let (mut n, mut k) = (0, 0);
    for t in 0..threads {
        let rows = kept(t);
        k = k.max(rows.shape.k);
        for &slot in rows.slots() {
            order[n] = (t as u64) << 32 | u64::from(slot);
            n += 1;
        }
    }
    let row = |at: u64| kept((at >> 32) as usize).row(at as u32);
    order[..n].sort_unstable_by(|&a, &b| {
        let (a, b) = (row(a), row(b));
        if by.better(&a, &b) {
            Ordering::Less
        } else if by.better(&b, &a) {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    });
    order[..n.min(k)].iter().map(|&at| ((at >> 32) as usize, at as u32))
}
