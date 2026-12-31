use sift_alloc::Budget;
use sift_f2_l0::staged_deletes::{StagedDelete, StagedDeletes};

struct Both {
    _budget: Budget,
    dels: StagedDeletes,
    model: Vec<StagedDelete>,
}

impl Both {
    fn new() -> Self {
        let budget = Budget::new(1 << 30);
        Self { dels: StagedDeletes::new(&budget).unwrap(), model: Vec::new(), _budget: budget }
    }

    fn push(&mut self, tid: u64, subxid: u32) {
        let del = StagedDelete::new([(tid % 7) as u8; 40], tid, (10, 0, subxid)).replaced_by(tid + 1);
        self.dels.push(del).unwrap();
        self.model.push(del);
    }

    fn end_sub(&mut self, sub: u32, parent: Option<u32>) {
        self.dels.end_sub(sub, parent).unwrap();
        match parent {
            Some(parent) => {
                self.model.iter_mut().filter(|del| del.subxid == sub).for_each(|del| del.subxid = parent);
            }
            None => self.model.retain(|del| del.subxid != sub),
        }
    }

    fn check(&self) {
        assert_eq!(*self.dels, *self.model);
        for tid in 0..12_000 {
            assert_eq!(self.dels.find(tid), self.model.iter().find(|del| del.tid == tid), "address {tid}");
        }
    }
}

#[test]
fn deletes_are_found_while_the_index_grows() {
    let mut both = Both::new();
    both.check();
    for tid in 0..5000 {
        both.push(tid * 2, 1);
        assert_eq!(both.dels.find(tid * 2), both.model.last());
    }
    both.check();
    both.dels.clear();
    both.model.clear();
    both.check();
    both.push(3, 1);
    both.check();
}

#[test]
fn the_end_of_a_subtransaction_takes_only_its_deletes() {
    for out_of_order in [false, true] {
        let mut both = Both::new();
        for (tid, sub) in (0..300).map(|tid| (tid, 1 + tid as u32 / 100)) {
            both.push(tid, sub);
        }
        if out_of_order {
            both.push(1000, 1);
        }
        both.end_sub(3, None);
        both.check();
        both.end_sub(2, Some(1));
        both.check();
        both.end_sub(1, None);
        both.check();
        assert!(both.dels.is_empty());
    }
}

#[test]
fn a_changed_order_finds_the_same_deletes() {
    let mut both = Both::new();
    (0..200).rev().for_each(|tid| both.push(tid, 1));
    let by_key = both.dels.sorted_by_key().unwrap();
    both.check();
    both.dels.sort_by_key();
    both.model.sort_by_key(|del| (del.key, del.tid));
    assert_eq!(*by_key, *both.model);
    both.check();
    both.dels.reindex().unwrap();
    both.check();
    both.dels.mark_written(10..60);
    both.dels.drop_written().unwrap();
    both.model.drain(10..60);
    both.check();
    both.dels.sort_by_tid();
    both.model.sort_by_key(|del| del.tid);
    both.check();
    both.push(500, 1);
    both.check();
}
