use sift_abi::ffi::CSiftTomb;
use sift_f1_col::fold_marks::{
    EntrySlices, FROZEN_XID, FoldHost, FoldKeys, LogMark, LogMarks, MarkSource, count_foldable, dedup_sorted,
    fold_pays, fold_price, newest_record_xid,
};
use sift_f1_store::tomb::{SiftTomb, SiftTombKind, dv_encode};
use sift_host::SiftError;

const HORIZON: u32 = 1000;

fn mark(key: u64, xid: u32, kind: SiftTombKind) -> LogMark {
    LogMark { key, xid, rows: 0, kind: kind as u16 }
}

/// Transactions below 500 committed, the rest aborted; frozen marks of even keys are dead.
#[derive(Default)]
struct Log {
    marks: Vec<LogMark>,
    at: usize,
    keys: Vec<u64>,
    file: Vec<u64>,
    read: usize,
}

impl Log {
    fn new(marks: Vec<LogMark>, space: usize) -> Self {
        Self { marks, keys: vec![0; space], ..Self::default() }
    }

    fn batches(mut self, cap: u32) -> (Vec<Vec<u64>>, u32) {
        let mut set = FoldKeys::collect(&mut self, HORIZON, cap).unwrap();
        let mut out = Vec::new();
        while let Some(n) = set.next_batch(&mut self).unwrap() {
            out.push(self.keys[..n as usize].to_vec());
        }
        (out, set.newest)
    }
}

impl MarkSource for Log {
    fn marks(&mut self, out: &mut [LogMark]) -> Result<usize, SiftError> {
        let n = out.len().min(self.marks.len() - self.at);
        out[..n].copy_from_slice(&self.marks[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

impl FoldHost for Log {
    fn item_dead(&mut self, key: u64) -> Result<bool, SiftError> {
        Ok(key.is_multiple_of(2))
    }

    fn committed(&mut self, xid: u32) -> Result<bool, SiftError> {
        Ok(xid < 500)
    }

    fn keys(&mut self) -> &mut [u64] {
        &mut self.keys
    }

    fn grow_keys(&mut self, space: u32) -> Result<(), SiftError> {
        self.keys.resize(space as usize, 0);
        Ok(())
    }

    fn spill(&mut self, n: u32) -> Result<(), SiftError> {
        self.file.extend_from_slice(&self.keys[..n as usize]);
        Ok(())
    }

    fn rewind_spill(&mut self) -> Result<(), SiftError> {
        self.read = 0;
        Ok(())
    }

    fn unspill(&mut self, n: u32) -> Result<(), SiftError> {
        let n = n as usize;
        self.keys[..n].copy_from_slice(&self.file[self.read..self.read + n]);
        self.read += n;
        Ok(())
    }
}

#[test]
fn folds_only_marks_no_snapshot_can_miss() {
    use SiftTombKind::{Delete, Lock, Update};
    let cases = [
        (mark(1, 100, Delete), true),
        (mark(2, 100, Update), true),
        (mark(3, 100, Lock), false),
        (mark(4, 600, Delete), false),
        (mark(5, HORIZON, Delete), false),
        (mark(6, FROZEN_XID, Delete), true),
        (mark(7, FROZEN_XID, Delete), false),
        (mark(8, 0, Delete), false),
    ];
    for (m, folds) in cases {
        let (batches, _) = Log::new(vec![m], 4).batches(4);
        assert_eq!(batches, if folds { vec![vec![m.key]] } else { vec![] }, "{m:?}");
    }
}

#[test]
fn reports_the_newest_normal_transaction_folded() {
    use SiftTombKind::Delete;
    let marks = vec![mark(2, 300, Delete), mark(4, FROZEN_XID, Delete), mark(5, 200, Delete)];
    assert_eq!(Log::new(marks, 4).batches(4).1, 300);
}

#[test]
fn keys_beyond_the_cap_come_back_in_batches_through_the_file() {
    let marks: Vec<_> = (0..1000u64).map(|k| mark(k / 2, 100, SiftTombKind::Delete)).collect();
    for (space, cap) in [(2, 2000), (4, 64), (64, 64), (1, 7)] {
        let (batches, _) = Log::new(marks.clone(), space).batches(cap);
        assert!(batches.iter().all(|b| b.len() <= cap as usize && b.windows(2).all(|w| w[0] < w[1])));
        let mut all: Vec<u64> = batches.concat();
        all.dedup();
        assert_eq!(all, (0..500).collect::<Vec<_>>(), "space {space} cap {cap}");
    }
}

#[test]
fn dedup_keeps_one_of_each_adjacent_run() {
    let mut keys = [1, 1, 2, 3, 3, 3, 4];
    let n = dedup_sorted(&mut keys);
    assert_eq!(keys[..n], [1, 2, 3, 4]);
}

#[test]
fn counts_marks_and_record_rows_before_the_horizon() {
    let mut record = mark(0, 100, SiftTombKind::Dvec);
    record.rows = 40;
    let marks = vec![
        record,
        mark(1, 900, SiftTombKind::Delete),
        mark(2, FROZEN_XID, SiftTombKind::Update),
        mark(3, HORIZON + 1, SiftTombKind::Delete),
        mark(4, 100, SiftTombKind::Lock),
    ];
    assert_eq!(count_foldable(&mut Log::new(marks, 1), HORIZON).unwrap(), (2, 40));
}

#[test]
fn newest_record_is_the_newest_committed_one_before_the_horizon() {
    let marks = [100, 400, 450, 700, HORIZON + 5].map(|xid| mark(0, xid, SiftTombKind::Dvec));
    let mut log = Log::new(marks.to_vec(), 1);
    assert_eq!(newest_record_xid(&mut log, HORIZON, |x| Ok(x < 420)).unwrap(), 400);
}

#[test]
fn a_fold_pays_at_half_its_price() {
    let price = fold_price(10, 5, 1000);
    assert!(fold_pays((price / 2.0).ceil() as u64, 10, 5, 1000));
    assert!(!fold_pays((price / 2.0) as u64 - 1, 10, 5, 1000));
    assert_eq!(fold_price(0, 0, 1000), fold_price(1, 0, 1000));
}

struct Slices(std::vec::IntoIter<Vec<CSiftTomb>>, Vec<CSiftTomb>);

impl EntrySlices for Slices {
    fn next_slice(&mut self) -> Result<&[CSiftTomb], SiftError> {
        self.1 = self.0.next().unwrap_or_default();
        Ok(&self.1)
    }
}

#[test]
fn a_deletion_record_keeps_its_row_count_when_its_entries_are_read_in_two_slices() {
    let c = |t: SiftTomb| CSiftTomb {
        key: t.key,
        xid: t.xid,
        cid: t.cid,
        succ: t.succ,
        kind: t.kind,
        flags: t.flags,
        seq: t.seq,
    };
    let row = CSiftTomb { key: 9, xid: 50, kind: SiftTombKind::Delete as u16, ..CSiftTomb::default() };
    let record = dv_encode(3, 1, 70, 0, &[2, 5, 11]).unwrap();
    let entries: Vec<CSiftTomb> = [row].into_iter().chain(record.into_iter().map(c)).chain([row]).collect();
    for split in 1..entries.len() {
        let (first, second) = entries.split_at(split);
        let mut marks = LogMarks::new(Slices(vec![first.to_vec(), second.to_vec()].into_iter(), Vec::new()));
        let mut seen = Vec::new();
        let mut batch = [LogMark::default(); 2];
        loop {
            let n = marks.marks(&mut batch).unwrap();
            if n == 0 {
                break;
            }
            seen.extend_from_slice(&batch[..n]);
        }
        let rows: Vec<u32> = seen.iter().map(|mark| mark.rows).collect();
        assert_eq!(seen.len(), entries.len());
        assert_eq!((rows[1], rows.iter().sum::<u32>()), (3, 3), "split at {split}");
    }
}
