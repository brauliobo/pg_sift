//! Refreshes a summary kept in memory: the parts it was built from and its pairs.

use core::convert::Infallible;
use core::ffi::CStr;
use std::collections::BTreeSet;

use sift_f2_scope_store::refresh::{
    CheckpointDiff, JournalEdits, Mode, PartsDiff, RefreshHost, RefreshRequest, Refreshed, Rewrite, Stamps, Tier,
    refresh,
};

const OVERLAY_ROWS: u64 = 1000;
const PART_ROWS: u64 = 10_000;

type Pair = (i64, i64);

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Summary {
    parts: BTreeSet<u64>,
    pairs: BTreeSet<Pair>,
    stamp: u32,
}

/// A table of equal parts, the pairs of its members and the summary of both.
struct Store {
    summary: Summary,
    parts: BTreeSet<u64>,
    pairs: BTreeSet<Pair>,
    stamp: u32,
    /// Outputs of compactions by input: `(old, new)`.
    bridge: Vec<(u64, u64)>,
    added_rows: u64,
    compatible: bool,
    journal: bool,
    journal_cap: usize,
    checkpoint_range: Option<i64>,
    can_restamp: bool,
    can_hand_off: bool,
    can_write: bool,
    folded: bool,
    taken: Vec<u64>,
    log: Vec<&'static str>,
    why: Vec<&'static CStr>,
}

impl Store {
    fn new() -> Self {
        let summary = Summary { parts: (1..=10).collect(), pairs: (1..=5).map(|k| (k, k * 10)).collect(), stamp: 1 };
        Self {
            parts: summary.parts.clone(),
            pairs: summary.pairs.clone(),
            stamp: 1,
            summary,
            bridge: Vec::new(),
            added_rows: PART_ROWS,
            compatible: true,
            journal: true,
            journal_cap: 100,
            checkpoint_range: None,
            can_restamp: true,
            can_hand_off: false,
            can_write: true,
            folded: false,
            taken: Vec::new(),
            log: Vec::new(),
            why: Vec::new(),
        }
    }

    fn compact(&mut self, olds: &[u64], new: u64) {
        for &old in olds {
            assert!(self.parts.remove(&old));
            self.bridge.push((old, new));
        }
        self.parts.insert(new);
    }

    fn edit(&mut self, pair: Pair) {
        self.pairs.insert(pair);
        self.stamp += 1;
    }

    fn added(&self) -> Vec<u64> {
        let parts = self.parts.difference(&self.summary.parts);
        parts.copied().filter(|p| self.taken.is_empty() || self.taken.contains(p)).collect()
    }

    fn changed(&self) -> u32 {
        self.pairs.symmetric_difference(&self.summary.pairs).count() as u32
    }

    fn current(&self) -> bool {
        self.summary.parts == self.parts && self.summary.pairs == self.pairs && self.summary.stamp == self.stamp
    }

    fn run(&mut self, mode: Mode, separate: bool, cap: u64) -> Refreshed {
        let Ok(done) = refresh(self, &RefreshRequest { mode, separate, cap });
        done
    }
}

impl RefreshHost for Store {
    type Error = Infallible;

    fn compatible(&mut self) -> Result<bool, Infallible> {
        Ok(self.compatible)
    }

    fn diff_parts(&mut self) -> Result<(), Infallible> {
        Ok(())
    }

    fn parts(&self) -> PartsDiff {
        let gone: Vec<u64> = self.summary.parts.difference(&self.parts).copied().collect();
        let bridged = gone.iter().filter(|g| self.bridge.iter().any(|(old, _)| old == *g)).count();
        let added = self.added().len();
        let bridged_rows = bridged as u64 * PART_ROWS;
        let new_rows = added as u64 * self.added_rows;
        PartsDiff {
            retired: gone.len() as u32,
            bridged: bridged as u32,
            added: added as u32,
            added_rows: if bridged > 0 { bridged_rows } else { new_rows },
            bridged_rows,
            kept_rows: self.summary.parts.intersection(&self.parts).count() as u64 * PART_ROWS,
            ..PartsDiff::default()
        }
    }

    fn journal_edits(&mut self) -> Result<Option<JournalEdits>, Infallible> {
        let changed = self.changed();
        Ok(self.journal.then_some(JournalEdits {
            changed,
            fits: changed as usize <= self.journal_cap,
            lagged: self.stamp != self.summary.stamp,
        }))
    }

    fn diff_checkpoint(&mut self) -> Result<CheckpointDiff, Infallible> {
        self.log.push("checkpoint");
        let changed = self.changed();
        Ok(match self.checkpoint_range {
            None => CheckpointDiff::Whole { changed },
            Some(0) => CheckpointDiff::Failed(None),
            Some(_) => CheckpointDiff::Range { changed },
        })
    }

    fn take_stamps(&mut self) -> Result<Stamps, Infallible> {
        let same = self.stamp == self.summary.stamp;
        Ok(if same { Stamps::Same } else { Stamps::Moved })
    }

    fn restamp(&mut self) -> Result<bool, Infallible> {
        if self.can_restamp {
            self.log.push("restamp");
            self.summary.stamp = self.stamp;
        }
        Ok(self.can_restamp)
    }

    fn hand_off(&mut self, restamped: bool) -> Result<bool, Infallible> {
        if self.can_hand_off {
            self.log.push("hand off");
            self.summary.parts = self.parts.clone();
            if restamped {
                self.summary.stamp = self.stamp;
            }
        }
        Ok(self.can_hand_off)
    }

    fn compose(&mut self) -> Result<bool, Infallible> {
        let gone: Vec<u64> = self.summary.parts.difference(&self.parts).copied().collect();
        let outputs: Vec<_> = self.bridge.iter().filter(|(old, _)| gone.contains(old)).collect();
        let composed = self.can_hand_off && outputs.len() == gone.len();
        if composed {
            self.log.push("compose");
            for (old, new) in outputs {
                self.summary.parts.remove(old);
                self.summary.parts.insert(*new);
            }
        }
        Ok(composed)
    }

    fn folded(&mut self) -> Result<bool, Infallible> {
        Ok(self.folded)
    }

    fn tier(&mut self, changed_pairs: u32) -> Result<Tier, Infallible> {
        Ok(self.parts().tier(changed_pairs, OVERLAY_ROWS))
    }

    fn note_skipped(&mut self) -> Result<(), Infallible> {
        self.log.push("skip");
        Ok(())
    }

    fn merge_pairs(&mut self) -> Result<Option<&'static CStr>, Infallible> {
        self.log.push("merge");
        Ok(None)
    }

    fn cap_parts(&mut self, cap: u64) -> Result<bool, Infallible> {
        let mut added = self.added();
        let capped = added.len() as u64 > cap;
        if capped {
            added.truncate(cap as usize);
            self.taken = added;
        }
        Ok(capped)
    }

    fn write(&mut self, how: Rewrite) -> Result<bool, Infallible> {
        if self.can_write {
            self.log.push("write");
            let added = self.added();
            self.summary.parts.retain(|p| self.parts.contains(p));
            self.summary.parts.extend(added);
            if !how.ranged {
                self.summary.pairs = self.pairs.clone();
                self.summary.stamp = self.stamp;
            }
            self.taken.clear();
        }
        Ok(self.can_write)
    }

    fn note_fallback(&mut self, why: &'static CStr) -> Result<(), Infallible> {
        self.why.push(why);
        Ok(())
    }
}

const DONE: Refreshed = Refreshed::Done { partial: false };
const PARTIAL: Refreshed = Refreshed::Done { partial: true };

#[test]
fn a_current_summary_is_not_written() {
    let mut store = Store::new();
    assert_eq!(store.run(Mode::Forced, true, 0), DONE);
    assert!(store.log.is_empty() && store.current());
}

#[test]
fn forced_and_due_refreshes_bring_the_summary_up_to_date() {
    for (mode, small) in [(Mode::Forced, true), (Mode::Forced, false), (Mode::Due, false)] {
        let mut store = Store::new();
        store.added_rows = if small { 1 } else { PART_ROWS };
        store.parts.insert(11);
        store.edit((1, 99));
        assert_eq!(store.run(mode, true, 0), DONE);
        assert_eq!(store.log, ["merge", "write"], "{mode:?}");
        assert!(store.current());
    }
}

#[test]
fn small_changes_are_left_to_the_overlay_until_a_compaction_folds_them() {
    let mut store = Store::new();
    store.added_rows = 1;
    store.parts.insert(11);
    let before = store.summary.clone();
    assert_eq!(store.run(Mode::Due, true, 0), DONE);
    assert_eq!((store.log.as_slice(), &store.summary), (["skip"].as_slice(), &before));
    store.folded = true;
    assert_eq!(store.run(Mode::Due, true, 0), DONE);
    assert!(store.current());
}

#[test]
fn journal_moves_that_change_no_pair_restamp_the_header() {
    for (journal, can_restamp) in [(true, true), (true, false), (false, true), (false, false)] {
        let mut store = Store::new();
        (store.journal, store.can_restamp) = (journal, can_restamp);
        store.stamp += 1;
        assert_eq!(store.run(Mode::Due, true, 0), DONE);
        assert_eq!(store.log.last(), Some(if can_restamp { &"restamp" } else { &"write" }));
        assert!(store.current());
    }
}

#[test]
fn a_compaction_hands_its_summary_over_or_is_composed() {
    let mut store = Store::new();
    store.can_hand_off = true;
    store.compact(&[1, 2], 11);
    assert_eq!(store.run(Mode::Due, true, 0), DONE);
    assert_eq!(store.log, ["hand off"]);
    assert!(store.current());

    store.compact(&[3, 4], 12);
    store.edit((2, 98));
    store.log.clear();
    assert_eq!(store.run(Mode::Due, true, 0), DONE);
    assert_eq!(store.log, ["compose", "merge", "write"]);
    assert!(store.current());
}

#[test]
fn a_merged_refresh_rewrites_after_a_compaction_a_due_one_leaves() {
    for (mode, log) in [(Mode::Due, "skip"), (Mode::Merged, "write")] {
        let mut store = Store::new();
        store.compact(&[1], 11);
        assert_eq!(store.run(mode, true, 0), DONE);
        assert_eq!(store.log, [log]);
    }
}

#[test]
fn capped_steps_reach_the_state_of_one_refresh() {
    let mut store = Store::new();
    store.parts.extend(11..=15);
    let steps: Vec<_> = (0..3).map(|_| store.run(Mode::Forced, true, 2)).collect();
    assert_eq!(steps, [PARTIAL, PARTIAL, DONE]);
    assert!(store.current());
}

#[test]
fn a_range_of_the_checkpoint_leaves_the_rest_for_later() {
    let mut store = Store::new();
    (store.journal, store.checkpoint_range) = (false, Some(3));
    store.edit((1, 99));
    assert_eq!(store.run(Mode::Due, true, 0), PARTIAL);
    assert!(!store.current());
    store.checkpoint_range = None;
    assert_eq!(store.run(Mode::Due, true, 0), DONE);
    assert!(store.current());
}

#[test]
fn a_summary_that_cannot_be_refreshed_is_left_as_it_was() {
    let edits: [(&CStr, fn(&mut Store), bool, u64); 6] = [
        (c"schema_mismatch", |s| s.compatible = false, true, 0),
        (c"journal_unavailable", |s| s.journal_cap = 0, true, 0),
        (c"journal_unavailable", |s| (s.journal, s.checkpoint_range) = (false, Some(0)), true, 0),
        (c"no_kept_rows", |s| s.parts = [21].into(), false, 0),
        (c"rebuild_cost", |s| s.parts = (5..=20).collect(), true, 2),
        (c"write_fallback", |s| s.can_write = false, true, 0),
    ];
    for (why, change, separate, cap) in edits {
        let mut store = Store::new();
        store.edit((1, 99));
        change(&mut store);
        let before = store.summary.clone();
        assert_eq!(store.run(Mode::Forced, separate, cap), Refreshed::Rebuild, "{why:?}");
        assert_eq!((store.why.as_slice(), &store.summary), ([why].as_slice(), &before));
    }
}

#[test]
fn tiers_grow_with_the_changes() {
    let base = PartsDiff { kept_rows: 100_000, ..PartsDiff::default() };
    let added = |added_rows| PartsDiff { added: 1, added_rows, ..base };
    let retired = |retired, bridged| PartsDiff { retired, bridged, ..base };
    for (diff, pairs, tier) in [
        (base, 0, Tier::Fresh),
        (base, 1, Tier::Fresh),
        (base, 1023, Tier::Fresh),
        (base, 1024, Tier::Due),
        (base, 2048, Tier::Due),
        (base, 2049, Tier::Urgent),
        (added(2000), 0, Tier::Fresh),
        (added(2041), 0, Tier::Due),
        (added(40_000), 0, Tier::Urgent),
        (retired(1, 1), 1023, Tier::Fresh),
        (retired(2, 2), 0, Tier::Due),
        (retired(1, 0), 0, Tier::Urgent),
    ] {
        assert_eq!(diff.tier(pairs, 50_000), tier, "{diff:?} {pairs}");
    }
}
