use std::cell::Cell;

use sift_abi::ffi::CSiftTomb;
use sift_host::SiftError;
use sift_maint::sort_runs::{HotLink, RUN_BLOCK, RunFile, RunStage, SortRecord, SortRuns};

thread_local! {
    static OPEN: Cell<usize> = const { Cell::new(0) };
    static MERGES: Cell<usize> = const { Cell::new(0) };
    static BLOCKS_LEFT: Cell<usize> = const { Cell::new(usize::MAX) };
}

struct MemFile {
    blocks: Vec<Vec<u8>>,
    finished: bool,
}

impl RunFile for MemFile {
    fn create(stage: RunStage) -> Result<Self, SiftError> {
        OPEN.set(OPEN.get() + 1);
        MERGES.set(MERGES.get() + usize::from(stage == RunStage::Merge));
        Ok(Self { blocks: Vec::new(), finished: false })
    }

    fn append(&mut self, block: &[u8]) -> Result<(), SiftError> {
        assert!(!self.finished && block.len() == RUN_BLOCK);
        let left = BLOCKS_LEFT.get().checked_sub(1).ok_or_else(|| SiftError::invariant("disk full"))?;
        BLOCKS_LEFT.set(left);
        self.blocks.push(block.to_vec());
        Ok(())
    }

    fn finish(&mut self) -> Result<(), SiftError> {
        self.finished = true;
        Ok(())
    }

    fn read(&self, block: u32, dst: &mut [u8]) -> Result<(), SiftError> {
        assert!(self.finished);
        dst.copy_from_slice(&self.blocks[block as usize]);
        Ok(())
    }
}

impl Drop for MemFile {
    fn drop(&mut self) {
        OPEN.set(OPEN.get() - 1);
    }
}

type Links = SortRuns<HotLink, MemFile>;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// Batches of random length and few distinct keys. `pred` counts up, so it shows the order of writing.
fn batches(rng: &mut Rng, count: u64) -> Vec<Vec<HotLink>> {
    let mut pred = 0;
    (0..count)
        .map(|_| {
            let mut batch: Vec<u64> = (0..rng.below(2500)).map(|_| rng.below(700)).collect();
            batch.sort_unstable();
            batch
                .into_iter()
                .map(|succ| {
                    pred += 1;
                    HotLink { succ, pred }
                })
                .collect()
        })
        .collect()
}

fn all(runs: &Links) -> Vec<HotLink> {
    let mut merged = runs.merged().unwrap();
    let mut out = Vec::new();
    while let Some(key) = merged.peek_key() {
        let record = merged.pop().unwrap().unwrap();
        assert_eq!(record.succ, key);
        out.push(record);
    }
    assert_eq!(merged.pop().unwrap(), None);
    out
}

#[test]
fn runs_return_every_record_in_the_order_of_a_stable_sort() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for round in 0..40 {
        let mut runs = Links::default();
        let mut want = Vec::new();
        for batch in batches(&mut rng, round % 12) {
            runs.add(&batch).unwrap();
            want.extend(batch);
        }
        want.sort_by_key(|record| record.succ);
        assert_eq!(all(&runs), want);
        assert!(OPEN.get() <= 12, "a run is merged when the next one is half as long");

        for _ in 0..20 {
            let lo = rng.below(720);
            let hi = lo + rng.below(60);
            let mut got = Vec::new();
            runs.range(lo, hi, &mut got).unwrap();
            got.sort_by_key(|record| (record.succ, record.pred));
            let expected: Vec<_> = want.iter().copied().filter(|r| (lo..=hi).contains(&r.succ)).collect();
            assert_eq!(got, expected, "keys {lo} to {hi}");
        }

        let mut blocks = Vec::new();
        for mut cursor in runs.cursors(0) {
            let mut block = Vec::new();
            loop {
                cursor.read_block(&mut block).unwrap();
                if block.is_empty() {
                    break;
                }
                blocks.extend_from_slice(&block);
            }
        }
        blocks.sort_by_key(|record| (record.succ, record.pred));
        assert_eq!(blocks, want);
        runs.clear();
        assert!(runs.is_empty() && OPEN.get() == 0);
    }
    assert!(MERGES.get() > 0);
}

#[test]
fn a_cursor_reaches_the_first_record_of_its_key() {
    let mut runs = Links::default();
    let records: Vec<_> = (0..5000).map(|i| HotLink { succ: i / 900 * 10, pred: i }).collect();
    runs.add(&records).unwrap();
    for key in 0..60 {
        let mut cursor = runs.cursors(key).remove(0);
        let first = records.iter().find(|record| record.succ >= key).copied();
        assert_eq!(cursor.next_until(key).unwrap(), first.filter(|record| record.succ == key), "key {key}");
        let left = 1 + records.iter().rposition(|record| record.succ == key).map_or(0, |last| last);
        let mut taken = usize::from(records.iter().any(|record| record.succ == key));
        while cursor.next_until(key).unwrap().is_some() {
            taken += 1;
        }
        assert_eq!(taken, records.iter().filter(|record| record.succ == key).count());
        assert_eq!(cursor.next_until(u64::MAX).unwrap(), if taken > 0 { records.get(left).copied() } else { first });
    }
}

#[test]
fn an_open_walk_keeps_reading_the_runs_that_a_merge_replaces() {
    let mut runs = Links::default();
    let first: Vec<_> = (0..2000).map(|i| HotLink { succ: i, pred: i }).collect();
    runs.add(&first).unwrap();
    let mut walk = runs.merged().unwrap();
    walk.pop().unwrap();
    runs.add(&first).unwrap();
    assert_eq!(OPEN.get(), 2);
    let mut seen = 1;
    while walk.pop().unwrap().is_some() {
        seen += 1;
    }
    assert_eq!(seen, first.len());
    drop(walk);
    assert_eq!(OPEN.get(), 1);
}

#[test]
fn a_full_disk_leaves_the_written_records_readable() {
    let batch: Vec<_> = (0..1024).map(|i| HotLink { succ: i, pred: i }).collect();
    for allowed in 0..12 {
        BLOCKS_LEFT.set(allowed);
        let mut runs = Links::default();
        let mut stored = 0;
        for _ in 0..4 {
            if runs.add(&batch).is_err() {
                break;
            }
            stored += batch.len();
        }
        let readable = all(&runs).len();
        assert!(readable == stored || readable == stored + batch.len(), "{readable} of {stored}");
        drop(runs);
        assert_eq!(OPEN.get(), 0);
    }
    BLOCKS_LEFT.set(usize::MAX);
}

#[test]
fn a_tombstone_keeps_every_field() {
    let entry = CSiftTomb { key: u64::MAX - 1, xid: 2, cid: 3, succ: 1 << 40, kind: 5, flags: 0x8001, seq: u32::MAX };
    let mut bytes = [0; CSiftTomb::BYTES];
    entry.store(&mut bytes);
    assert_eq!(CSiftTomb::load(&bytes), entry);
}
