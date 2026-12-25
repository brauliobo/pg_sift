use std::collections::HashMap;

use sift_table_f2::pending_probe::{
    PD_TID_MASK, PD_TID_RUN, PD_TID_SUCC, PD_TID_UPDATED, PageFault, PendDelRec, PendingProbe, Step,
};

fn rec(tid: u64, xmax: u32) -> PendDelRec {
    PendDelRec { tid, xmax, cmax: 0 }
}

fn run(old: u64, new: u64, xmax: u32, len: u32) -> [PendDelRec; 2] {
    [
        rec(old | PD_TID_UPDATED | PD_TID_RUN, xmax),
        rec(new | PD_TID_SUCC, len),
    ]
}

struct Chain {
    probe: PendingProbe,
    pages: HashMap<u32, Vec<PendDelRec>>,
}

impl Chain {
    fn new(pages: &[(Vec<PendDelRec>, u16)], reverse: bool) -> Self {
        let mut probe = PendingProbe::default();
        let mut held = HashMap::new();
        for (blk, (recs, nrecs)) in (10u32..).zip(pages) {
            assert_eq!(probe.push_page(blk, recs, *nrecs), Ok(()));
            held.insert(blk, recs.clone());
        }
        probe.seal(reverse);
        Self { probe, pages: held }
    }

    fn lookup(&mut self, tid: u64) -> (Vec<Vec<PendDelRec>>, usize) {
        let (mut found, mut reads) = (Vec::new(), 0);
        self.probe.start(tid);
        loop {
            match self.probe.step() {
                Step::Found { pair, count } => found.push(pair[..count].to_vec()),
                Step::Load { blk, held } => {
                    assert_eq!(usize::from(held), self.pages[&blk].len());
                    reads += 1;
                    self.probe.load(&self.pages[&blk]);
                }
                Step::Done => return (found, reads),
            }
        }
    }
}

#[test]
fn a_run_resolves_every_row_to_its_successor() {
    let mut chain = Chain::new(&[(run(100, 500, 7, 3).to_vec(), 6)], false);
    for offset in 0..3 {
        let want = vec![
            rec((100 + offset) | PD_TID_UPDATED, 7),
            rec((500 + offset) | PD_TID_SUCC, 0),
        ];
        assert_eq!(chain.lookup(100 + offset).0, vec![want]);
    }
    for tid in [99, 103, 500] {
        assert!(chain.lookup(tid).0.is_empty());
    }
}

#[test]
fn newer_deletes_come_first_in_both_chain_directions() {
    let older = (vec![rec(1, 11)], 1);
    let newer = (vec![rec(1, 22)], 1);
    let cases = [
        (vec![older.clone(), newer.clone()], false),
        (vec![newer, older], true),
    ];
    for (pages, reverse) in cases {
        let found = Chain::new(&pages, reverse).lookup(1).0;
        assert_eq!(found, vec![vec![rec(1, 22)], vec![rec(1, 11)]]);
    }
}

#[test]
fn matches_a_linear_scan_and_skips_pages_out_of_range() {
    for npages in [1u64, 2, 3, 7, 16, 33] {
        let pages: Vec<_> = (0..npages)
            .map(|p| {
                let recs: Vec<_> = (0..5)
                    .map(|i| rec((p * 100 + i * 2) % (PD_TID_MASK / 2), 3 + p as u32))
                    .collect();
                (recs, 5)
            })
            .collect();
        let mut chain = Chain::new(&pages, false);
        for tid in 0..npages * 100 {
            let want: Vec<_> = pages
                .iter()
                .rev()
                .flat_map(|(recs, _)| recs.iter().filter(|r| r.tid == tid).map(|r| vec![*r]))
                .collect();
            let (found, reads) = chain.lookup(tid);
            assert_eq!(found, want, "tid {tid} of {npages} pages");
            assert!(reads <= 1, "tid {tid} read {reads} pages");
        }
    }
}

#[test]
fn rejects_malformed_pages() {
    let cases = [
        (vec![rec(1 | PD_TID_UPDATED, 3)], 1, PageFault::Pair),
        (run(1, 9, 3, 0).to_vec(), 2, PageFault::Run),
        (run(1, 9, 3, 4).to_vec(), 2, PageFault::Run),
        (vec![rec(1, 3)], 2, PageFault::Count),
    ];
    for (recs, nrecs, fault) in cases {
        assert_eq!(
            PendingProbe::default().push_page(1, &recs, nrecs),
            Err(fault)
        );
    }
}
