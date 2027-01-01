use core::cell::Cell;
use sift_shm::RelFileLocator;
use sift_table_f2::lock::directory::{DirOutcome, Directory};
use sift_table_f2::lock::esc_state::{DirArg, DirOp};
use sift_table_f2::lock::fast_intent::{FAST_PER_PROC, FastBitmap, FastCounts, FastIntents, FastProc, active_words};
use sift_table_f2::lock::{PartEscEntry, SIFT_ESC_STRIPES};

const NPROCS: usize = 1100;

struct Shared {
    procs: Vec<FastProc>,
    active: Vec<FastBitmap>,
    counts: [FastCounts; 16],
}

impl Shared {
    fn new() -> Self {
        Self {
            procs: (0..NPROCS).map(|_| FastProc::default()).collect(),
            active: (0..active_words(NPROCS)).map(|_| FastBitmap::default()).collect(),
            counts: Default::default(),
        }
    }

    fn seen_by(&self, me: usize) -> FastIntents<'_> {
        let stripe_of = |loc: &RelFileLocator, key: u64| (loc.rel_number as usize + key as usize) % SIFT_ESC_STRIPES;
        FastIntents { procs: &self.procs, active: &self.active, counts: &self.counts, me, stripe_of }
    }
}

fn table(rel_number: u32) -> RelFileLocator {
    RelFileLocator { spc_oid: 1, db_oid: 2, rel_number }
}

fn holder(intents: &FastIntents<'_>, loc: &RelFileLocator, part_id: u64) -> Option<(u32, u32)> {
    let mode_seen = Cell::new(0);
    let blocks = |_, mode| {
        mode_seen.set(mode);
        true
    };
    intents.conflict(loc, part_id, blocks, || panic!("nobody writes")).map(|xid| (xid, mode_seen.get()))
}

#[test]
fn an_intent_is_seen_by_every_backend_until_it_is_released() {
    let shared = Shared::new();
    for me in [0, 15, 16, 1023, 1024, NPROCS - 1] {
        let (mine, other) = (shared.seen_by(me), shared.seen_by(3));
        let slot = mine.set((&table(7), 5), None, 2, 900, |_| true).unwrap();
        assert_eq!(holder(&other, &table(7), 5), Some((900, 2)));
        assert_eq!(holder(&other, &table(7), 6), None, "another partition");
        assert_eq!(holder(&other, &table(8), 5), None, "another table");
        assert_eq!(other.conflict(&table(7), 5, |xid, _| xid != 900, || ()), None);
        assert_eq!(mine.set((&table(7), 5), Some(slot), 3, 900, |_| true), Some(slot));
        assert_eq!(holder(&other, &table(7), 5), Some((900, 3)));
        mine.restore(slot, Some(2));
        assert_eq!(holder(&other, &table(7), 5), Some((900, 2)));
        mine.restore(slot, None);
        assert_eq!(holder(&other, &table(7), 5), None);
    }
}

#[test]
fn an_intent_is_taken_back_when_somebody_locks_the_whole() {
    let shared = Shared::new();
    let mine = shared.seen_by(40);
    assert_eq!(mine.set((&table(7), 5), None, 1, 900, |_| false), None);
    assert_eq!(holder(&mine, &table(7), 5), None);
    let slot = mine.set((&table(7), 5), None, 1, 900, |_| true);
    assert_eq!(mine.set((&table(7), 5), slot, 3, 900, |_| false), None);
    assert_eq!(holder(&mine, &table(7), 5), Some((900, 1)), "the mode before stays");
}

#[test]
fn a_backend_without_a_free_slot_or_place_has_no_intent() {
    let shared = Shared::new();
    let mine = shared.seen_by(9);
    for nth in 0..FAST_PER_PROC {
        assert_eq!(mine.set((&table(nth as u32), 0), None, 0, 900, |_| true), Some(nth));
    }
    assert_eq!(mine.set((&table(500), 0), None, 0, 900, |_| true), None);
    mine.restore(70, None);
    assert_eq!(mine.set((&table(500), 0), None, 0, 900, |_| true), Some(70));
    mine.release_all();
    assert!((0..501).all(|nth| holder(&mine, &table(nth), 0).is_none()));
    assert_eq!(shared.seen_by(NPROCS).set((&table(1), 0), None, 0, 900, |_| true), None);
}

fn arg(rel_number: u32, top: u32, mode: i32) -> DirArg {
    DirArg { loc: table(rel_number), part_id: 4, top, cur: top + 1, subxid: 2, mode }
}

#[test]
fn a_directory_keeps_one_entry_for_a_transaction_and_a_lock() {
    let (mut n, mut entries) = (0, [PartEscEntry::default(); 3]);
    let mut dir = Directory { n: &mut n, entries: &mut entries };
    assert_eq!(dir.apply(DirOp::Mode, &arg(7, 900, 1), 3), DirOutcome::Missing);
    assert_eq!(dir.apply(DirOp::Publish, &arg(7, 900, 1), 3), DirOutcome::Done);
    assert_eq!(dir.apply(DirOp::Publish, &arg(7, 900, 3), 3), DirOutcome::Done);
    assert_eq!((*dir.n, dir.entries[0].mode, dir.entries[0].sub_eff_xid), (1, 3, 901));
    assert_eq!(dir.apply(DirOp::Publish, &arg(7, 910, 1), 2), DirOutcome::Done);
    assert_eq!(dir.apply(DirOp::Publish, &arg(8, 900, 1), 2), DirOutcome::Full);
    assert_eq!(dir.apply(DirOp::Publish, &arg(8, 900, 1), 9), DirOutcome::Done);
    assert_eq!(dir.apply(DirOp::Publish, &arg(9, 900, 1), 9), DirOutcome::Full, "no more memory");
    assert_eq!(dir.apply(DirOp::Remove, &arg(7, 900, 0), 9), DirOutcome::Done);
    assert_eq!((*dir.n, dir.entries[0].locator, dir.entries[1].top_xid), (2, table(8), 910));
    dir.drop_if(|entry| entry.top_xid == 910);
    assert_eq!((*dir.n, dir.entries[0].locator), (1, table(8)));
}
