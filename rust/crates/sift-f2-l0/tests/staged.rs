use std::cell::Cell as Shared;
use std::rc::Rc;

use sift_alloc::Budget;
use sift_f2_l0::rows::{Cell, CellRow, Kind, Layout, Limits, RowHead, Rows, Value};
use sift_f2_l0::staged::{PartRange, StagedRows};

type Row = (u64, u32, u32);

/// The rows per part as plain lists, dropped ones left out.
#[derive(Default)]
struct Model(Vec<Vec<Row>>);

fn rows(has_elems: bool) -> Rows {
    let (kinds, parents) =
        if has_elems { (vec![Kind::Int, Kind::Int], vec![None, Some(0)]) } else { (vec![Kind::Int], vec![]) };
    let layout = Rc::new(Layout::new(kinds, parents, vec![]));
    Rows::new(layout, Limits::default(), Budget::new(1 << 30)).unwrap()
}

fn range(part_id: u64) -> PartRange {
    PartRange { part_id, key_lo: [part_id as u8; 40], key_hi: [part_id as u8 + 1; 40] }
}

struct Stage {
    staged: StagedRows,
    model: Model,
    held: Rc<Shared<u64>>,
    has_elems: bool,
}

impl Stage {
    fn new(has_elems: bool) -> Self {
        let held = Rc::new(Shared::new(7));
        let staged = StagedRows::new(Budget::new(1 << 30), Rc::clone(&held)).unwrap();
        Self { staged, model: Model::default(), held, has_elems }
    }

    fn push(&mut self, part_id: u64, (tid, subxid, xmin): Row) {
        let at = self.staged.open(range(part_id), || Ok(rows(self.has_elems))).unwrap();
        let elems = vec![vec![], vec![Cell::new(Value::Int(tid as i64)); (tid % 3) as usize]];
        let cells = [Cell::new(Value::Int((tid % 3) as i64)), Cell::NULL];
        let head = RowHead { tid, xmin, cmin: 0, subxid };
        self.staged.push(at, head, [0; 40], &CellRow { cells: &cells, elems: &elems }).unwrap();
        self.model.0.resize(self.model.0.len().max(at + 1), vec![]);
        self.model.0[at].push((tid, subxid, xmin));
    }

    fn drop_at(&mut self, tid: u64) {
        let part = self.model.0.iter_mut().find(|part| part.iter().any(|row| row.0 == tid));
        assert_eq!(self.staged.drop_at(tid).unwrap(), part.is_some());
        if let Some(part) = part {
            part.retain(|row| row.0 != tid);
        }
    }

    fn check(&mut self) {
        let live: usize = self.model.0.iter().map(Vec::len).sum();
        assert_eq!(self.staged.len(), live);
        assert_eq!(self.held.get(), 7 + self.staged.mem_bytes() as u64);
        let has = |lo: u64, hi: u64| self.model.0.iter().flatten().any(|row| (lo..=hi).contains(&row.0));
        for lo in 0..40 {
            for span in [0, 3, 17] {
                assert_eq!(self.staged.holds_in(lo, lo + span).unwrap(), has(lo, lo + span), "{lo} + {span}");
            }
        }
    }

    fn check_rows(&mut self) {
        self.staged.settle().unwrap();
        for (part, model) in self.staged.parts().iter().zip(&self.model.0) {
            let rows = &part.rows;
            let mut held: Vec<Row> =
                (0..rows.len()).map(|row| (rows.tids()[row], rows.subxids()[row], rows.xmins()[row])).collect();
            let mut model = model.clone();
            held.sort_unstable();
            model.sort_unstable();
            assert_eq!(held, model);
        }
    }
}

/// Numbers below `below`, the same ones in every run.
fn numbers(mut seed: u64) -> impl FnMut(u64) -> u64 {
    move |below| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % below
    }
}

#[test]
fn staged_rows_are_those_of_a_plain_list_after_any_changes() {
    for seed in 0..60 {
        let mut next = numbers(seed);
        let mut stage = Stage::new(seed % 2 == 0);
        let mut sub = 1;
        for step in 0..200 {
            match next(12) {
                0..=6 => {
                    let subxid = if next(20) == 0 { 1 } else { sub };
                    stage.push(next(12), (next(40), subxid, 3 + step));
                }
                7..=8 => stage.drop_at(next(40)),
                9 => sub += 1,
                10 => {
                    let to = (next(2) == 0).then_some(sub - 1).filter(|&to| to > 0);
                    stage.staged.end_sub(sub, to).unwrap();
                    for part in &mut stage.model.0 {
                        part.retain(|row| row.1 != sub || to.is_some());
                        part.iter_mut().filter(|row| row.1 == sub).for_each(|row| row.1 = to.unwrap_or(0));
                    }
                    sub = to.unwrap_or(sub);
                }
                _ => {
                    let mut tids: Vec<u64> = (0..3).map(|_| next(40)).collect();
                    tids.sort_unstable();
                    stage.staged.settle().unwrap();
                    let hits = stage.staged.cancel(&tids).unwrap();
                    let is_hit = |tid| stage.model.0.iter().flatten().any(|row| row.0 == tid);
                    for (at, &tid) in tids.iter().enumerate() {
                        let found = tids.binary_search(&tid).unwrap();
                        assert!(found != at || hits.as_ref().is_some_and(|hits| hits[at]) == is_hit(tid));
                    }
                    stage.model.0.iter_mut().for_each(|part| part.retain(|row| !tids.contains(&row.0)));
                }
            }
            stage.check();
        }
        stage.check_rows();
    }
}

#[test]
fn the_version_at_an_address_is_that_of_its_last_row() {
    let mut stage = Stage::new(false);
    for row in [(5, 1, 10), (6, 1, 11), (5, 1, 12)] {
        stage.push(0, row);
    }
    stage.push(1, (5, 1, 13));
    assert_eq!(stage.staged.version_at(5).unwrap(), Some((12, 0)));
    stage.drop_at(5);
    assert_eq!(stage.staged.version_at(5).unwrap(), Some((13, 0)));
    assert_eq!(stage.staged.version_at(7).unwrap(), None);
}

#[test]
fn written_parts_give_their_bytes_back() {
    let mut stage = Stage::new(true);
    for tid in 0..100 {
        stage.push(tid % 2, (tid, 1, 3));
    }
    let freed = stage.staged.renew(0, rows(true)).unwrap();
    assert!(freed > 0);
    assert_eq!((stage.staged.len(), stage.staged.parts()[0].rows.len()), (50, 0));
    assert_eq!(stage.held.get(), 7 + stage.staged.mem_bytes() as u64);
    stage.staged.forget(1, 20, &[]).unwrap();
    assert_eq!(stage.staged.len(), 30);
    let taken = stage.staged.take();
    assert_eq!((taken.len(), taken[1].rows.len(), stage.staged.len(), stage.held.get()), (2, 30, 0, 7));
    drop(stage.staged);
    assert_eq!(stage.held.get(), 7);
}

#[test]
fn rows_that_were_written_are_forgotten_and_the_others_found() {
    let mut stage = Stage::new(true);
    for tid in 0..30 {
        stage.push(tid % 2, (tid, 1, 3));
    }
    assert!(stage.staged.holds_in(0, 0).unwrap());
    stage.staged.write_part(0, |part| part.rows.drop_first(5));
    stage.model.0[0].drain(..5);
    stage.check();
    stage.staged.forget(1, 10, &[3, 7, 29]).unwrap();
    stage.model.0[1].retain(|row| [3, 7].contains(&row.0) || row.0 > 20);
    stage.check();
    stage.staged.forget(1, 2, &[]).unwrap();
    stage.model.0[1].drain(..2);
    stage.check();
    stage.check_rows();
}

#[test]
fn a_part_that_is_put_back_has_its_rows_again() {
    let mut stage = Stage::new(true);
    for tid in 0..30 {
        stage.push(tid % 2, (tid, 1, 3));
    }
    let mut taken = stage.staged.take();
    let mut before = std::mem::take(&mut stage.model.0);
    taken[1].rows.drop_first(4);
    before[1].drain(..4);
    stage.push(1, (1, 1, 3));
    stage.staged.put_back(taken.remove(1));
    stage.model.0.push(before.remove(1));
    stage.check();
    stage.check_rows();
    assert!(stage.staged.holds_in(29, 29).unwrap() && !stage.staged.holds_in(28, 28).unwrap());
}
