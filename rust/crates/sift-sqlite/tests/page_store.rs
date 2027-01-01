use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use sift_host::SiftError;
use sift_page::{Fork, PageAt, PageBytes, PageSource, PinnedPage};
use sift_sqlite::store::{ChunkRows, PageStore};

type Rows = Rc<RefCell<BTreeMap<i64, Vec<u8>>>>;

struct Memory(Rows);

impl ChunkRows for Memory {
    fn read(&mut self, row: i64, dst: &mut [u8]) -> Result<Option<usize>, SiftError> {
        let rows = self.0.borrow();
        let Some(stored) = rows.get(&row) else { return Ok(None) };
        dst[..stored.len()].copy_from_slice(stored);
        Ok(Some(stored.len()))
    }

    fn table(&self) -> &str {
        "t"
    }
}

const PAGE: usize = size_of::<PageBytes>();

fn page(block: usize, version: u8) -> Vec<u8> {
    (0..PAGE).map(|i| (block * 31 + i / 256) as u8 ^ version).collect()
}

/// A table of `blocks` pages in rows of `row_bytes`, the last one cut short by `cut` bytes.
fn table(blocks: usize, row_bytes: usize, cut: usize) -> Rows {
    let bytes = (0..blocks).flat_map(|block| page(block, 0)).collect::<Vec<_>>();
    let bytes = &bytes[..bytes.len() - cut];
    Rc::new(RefCell::new((0..).zip(bytes.chunks(row_bytes).map(<[u8]>::to_vec)).collect()))
}

fn read<R: ChunkRows>(store: &PageStore<R>, block: usize) -> Result<Vec<u8>, SiftError> {
    Ok(store.pin(PageAt::main(block as u32))?.read()?.to_vec())
}

#[test]
fn pages_come_back_from_rows_of_every_size() {
    for row_bytes in [4096, 8192, 16_384, 65_536] {
        for budget in [0, 40_000, 1 << 20] {
            let rows = table(21, row_bytes, 5000);
            let store = PageStore::new(Memory(rows), row_bytes, budget);
            store.set_blocks(21);
            assert_eq!(store.blocks(Fork::Main).unwrap(), 21);
            for block in (0..21).chain((0..21).rev()).chain([3, 3, 17, 3]) {
                let mut want = page(block, 0);
                if block == 20 {
                    want[PAGE - 5000..].fill(0);
                }
                assert!(read(&store, block).unwrap() == want, "block {block}, rows of {row_bytes}, budget {budget}");
            }
            assert!(store.stats().bytes <= budget.max(row_bytes.max(PAGE)));
            let missing = read(&store, 64).unwrap_err().to_string();
            assert!(missing.contains("of \"t\" is missing"), "{missing}");
            assert!(read(&store, 1).unwrap() == page(1, 0));
        }
    }
}

#[test]
fn a_page_that_is_held_never_changes() {
    let rows = table(40, 8192, 0);
    let store = PageStore::new(Memory(Rc::clone(&rows)), 8192, 3 * PAGE);
    let held = (0..5).map(|block| store.pin(PageAt::main(block)).unwrap()).collect::<Vec<_>>();
    (5..40).for_each(|block| assert!(read(&store, block).unwrap() == page(block, 0)));
    rows.borrow_mut().insert(2, page(2, 9));
    store.clear();
    assert!(read(&store, 2).unwrap() == page(2, 9));
    for (block, held) in held.iter().enumerate() {
        assert!(held.read().unwrap()[..] == page(block, 0));
    }
}

#[test]
fn a_page_in_use_is_kept_and_an_old_one_goes() {
    let store = PageStore::new(Memory(table(40, 8192, 0)), 8192, 4 * PAGE);
    for block in 1..40 {
        read(&store, 0).unwrap();
        read(&store, block).unwrap();
    }
    let stats = store.stats();
    assert_eq!((stats.hits + stats.misses, stats.bytes), (78, 4 * PAGE));
    assert_eq!(stats.evictions, stats.misses - 4);
    // Page 0 goes at most when the hand finds that all pages were used since its last round.
    assert!(stats.hits >= 35, "{stats:?}");
}

#[test]
fn changed_sectors_form_minimal_runs() {
    let before = [0; 4096];
    for mask in 0u16..256 {
        let mut after = before;
        for i in 0..8 {
            after[i * 512 + 511] = ((mask >> i) & 1) as u8;
        }
        let mut copy = before;
        let mut runs = 0;
        let mut bytes = 0;
        for range in sift_sqlite::store::changes(&before, &after) {
            runs += 1;
            bytes += range.len();
            copy[range.clone()].copy_from_slice(&after[range]);
        }
        assert_eq!(copy, after);
        assert_eq!(runs, (mask & !(mask << 1)).count_ones());
        assert_eq!(bytes, mask.count_ones() as usize * 512);
    }
}
