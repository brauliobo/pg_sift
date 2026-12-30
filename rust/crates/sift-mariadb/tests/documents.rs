use std::collections::BTreeMap;

use sift_udf::documents::{Change, DocId, Documents, Event, Key, contains, gallop, union};

/// A sequence of numbers that looks random and is the same in each run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % sides
    }
}

fn some_events(dice: &mut Dice, first: DocId, count: u64) -> Vec<Event> {
    let events = (0..count).map(|i| {
        let change = if dice.roll(4) == 0 { Change::Delete } else { Change::Insert };
        Event { doc: first + i as i64, key: dice.roll(60) as Key - 20, change }
    });
    events.collect()
}

fn replayed(events: &[Event]) -> Documents {
    Documents::replay(events.iter().copied().map(Ok)).unwrap_or_else(|why| panic!("{why}"))
}

fn state(documents: &Documents) -> (Vec<DocId>, Vec<Key>, Vec<DocId>, Vec<Option<DocId>>) {
    let live = (-25..45).map(|key| documents.live_document(key)).collect();
    (documents.ids().to_vec(), documents.keys().to_vec(), documents.dead().to_vec(), live)
}

#[test]
fn a_drain_gives_what_a_replay_gives() {
    let mut dice = Dice(7);
    for _ in 0..200 {
        let mut all = Vec::new();
        let mut drained = Documents::default();
        for _ in 0..6 {
            let size = dice.roll(40);
            let events = some_events(&mut dice, all.len() as i64 + 1, size);
            let mut prepared = drained.prepare(&events);
            drained.install(&events, &mut prepared);
            all.extend(events);
            assert_eq!(state(&drained), state(&replayed(&all)));
        }
        let mut model = BTreeMap::new();
        for event in &all {
            match event.change {
                Change::Insert => model.insert(event.key, event.doc),
                Change::Delete => model.remove(&event.key),
            };
        }
        let live = drained.ids().iter().copied().filter(|&doc| !contains(drained.dead(), doc));
        let mut expected: Vec<_> = model.into_values().collect();
        expected.sort_unstable();
        assert_eq!(live.collect::<Vec<_>>(), expected);
    }
}

#[test]
fn a_compact_log_gives_the_documents_that_are_left() {
    let mut dice = Dice(11);
    for _ in 0..200 {
        let documents = replayed(&some_events(&mut dice, 1, 150));
        let dropped: Vec<_> = documents.dead().iter().copied().filter(|_| dice.roll(3) > 0).collect();
        let mut remaining = documents.without(&dropped);
        let log: Vec<_> = remaining.events(&documents).collect();
        let mut kept = documents.clone();
        kept.keep(&mut remaining);
        assert_eq!(state(&replayed(&log)), state(&kept));
        assert!(dropped.iter().all(|&doc| kept.key(doc).is_err()));
    }
}

#[test]
fn searches_agree_with_a_scan() {
    let mut dice = Dice(3);
    for _ in 0..500 {
        let mut list = |n| {
            let mut list: Vec<_> = {
                let n = dice.roll(n);
                (0..n).map(|_| dice.roll(80) as i64).collect()
            };
            list.sort_unstable();
            list.dedup();
            list
        };
        let (a, b) = (list(40), list(40));
        let mut both = [a.clone(), b.clone()].concat();
        both.sort_unstable();
        both.dedup();
        assert_eq!(union(&a, &b), both);
        for doc in 0..80 {
            for from in 0..=a.len() {
                let scan = (from..a.len()).find(|&i| a[i] >= doc).unwrap_or(a.len());
                assert_eq!(gallop(&a, from, doc), scan, "{a:?} from {from} for {doc}");
            }
        }
    }
}
