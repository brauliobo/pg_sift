//! The best rows of several threads against a sort of all rows.

use sift_agg_exec::par::kept_rows::{KeptRows, Row, RowOrder, Shape, TextMemory, merge};

#[derive(Clone, Debug, PartialEq)]
struct Offered {
    id: u64,
    words: [u64; 2],
    texts: [Option<Vec<u8>>; 2],
}

impl Row for Offered {
    fn id(&self) -> u64 {
        self.id
    }
    fn word(&self, i: usize) -> u64 {
        self.words[i]
    }
    fn text(&self, i: usize) -> Option<&[u8]> {
        self.texts[i].as_deref()
    }
}

/// Larger first word, then smaller texts with nulls first, then smaller id.
struct Order;

impl RowOrder for Order {
    fn better<A: Row, B: Row>(&self, a: &A, b: &B) -> bool {
        let of_a = (b.word(0), a.text(0), a.text(1), a.id());
        of_a < (a.word(0), b.text(0), b.text(1), b.id())
    }
}

struct Text {
    limit: usize,
    bytes: Vec<u8>,
}

impl TextMemory for &mut Text {
    fn limit(&self) -> usize {
        self.limit
    }
    fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    fn reach(&mut self, len: usize) -> &mut [u8] {
        assert!(len <= self.limit);
        let len = len.max(self.bytes.len());
        self.bytes.resize(len, 0);
        &mut self.bytes
    }
}

struct Memory(Shape, Vec<u64>, Vec<u32>, Text);

impl Memory {
    fn new(k: usize, text: usize) -> Self {
        let shape = Shape { k, words: 2, texts: 2 };
        Self(shape, vec![0; shape.numbers()], vec![0; shape.small()], Text { limit: text, bytes: Vec::new() })
    }
    fn rows(&mut self) -> KeptRows<'_, &mut Text> {
        KeptRows::new(self.0, &mut self.1, &mut self.2, &mut self.3)
    }
}

fn offered(n: u64, words: u64, max_text: u64) -> Vec<Offered> {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move |below: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % below
    };
    (0..n)
        .map(|id| {
            let mut text = || {
                let len = next(max_text + 2);
                (len <= max_text).then(|| (0..len).map(|_| b'a' + next(3) as u8).collect())
            };
            let texts = [text(), text()];
            Offered { id, words: [next(words), id * 3], texts }
        })
        .collect()
}

fn copy(row: &impl Row) -> Offered {
    let texts = [0, 1].map(|i| row.text(i).map(<[u8]>::to_vec));
    Offered { id: row.id(), words: [row.word(0), row.word(1)], texts }
}

#[test]
fn threads_keep_the_rows_that_a_sort_puts_first() {
    for (k, threads, n, words) in [(1, 1, 50, 5), (7, 3, 2000, 4), (64, 4, 3000, 1000), (100, 2, 30, 3), (5, 4, 2, 2)] {
        let mut rows = offered(n, words, 9);
        // the text memory holds little more than the texts of `k` rows, so they have to move
        let mut memory: Vec<_> = (0..threads).map(|_| Memory::new(k, 18 * k + 18)).collect();
        let mut kept: Vec<_> = memory.iter_mut().map(Memory::rows).collect();
        for (i, row) in rows.iter().enumerate() {
            assert!(kept[i % threads].offer(row, &Order));
        }
        let mut out = vec![0; threads * k];
        let best: Vec<_> =
            merge(threads, |t| &kept[t], &Order, &mut out).map(|(t, slot)| copy(&kept[t].row(slot))).collect();
        rows.sort_by(|a, b| if Order.better(a, b) { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater });
        rows.truncate(k);
        assert_eq!(best, rows, "k {k}, threads {threads}");
    }
}

#[test]
fn the_worst_row_is_known_once_all_places_are_taken() {
    let mut memory = Memory::new(3, 64);
    let mut kept = memory.rows();
    for (id, word) in [(1, 10), (2, 30), (3, 20), (4, 25), (5, 5)] {
        assert_eq!(kept.worst().is_some(), id > 3);
        assert!(kept.offer(&Offered { id, words: [word, 0], texts: [None, Some(vec![])] }, &Order));
    }
    assert_eq!(kept.worst().unwrap().word(0), 20);
}

#[test]
fn a_text_without_room_is_refused_and_the_kept_rows_stay() {
    let mut memory = Memory::new(2, 10);
    let mut kept = memory.rows();
    let row = |id, word, len| Offered { id, words: [word, 0], texts: [Some(vec![b'x'; len]), None] };
    let (first, second) = (row(1, 1, 4), row(2, 2, 6));
    assert!(kept.offer(&first, &Order) && kept.offer(&second, &Order));
    assert!(!kept.offer(&row(3, 3, 5), &Order));
    assert_eq!(copy(&kept.worst().unwrap()), first);
    assert!(kept.offer(&row(4, 4, 3), &Order));
    assert_eq!(copy(&kept.worst().unwrap()), second);
}
