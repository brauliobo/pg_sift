#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeSet, VecDeque};

use sift_bm25::SIFT_OFFMASK_WORDS;
use sift_bm25::merge_policy::{RunLimits, RunMetric};
use sift_bm25::mig_heavy::build_runs::{RunHost, SEALED_LEVEL, compact_runs, group_ends};
use sift_bm25::mig_heavy::facet_rls::{QueuedPage, RlsHost, decide_batch};
use sift_bm25::mig_heavy::keyed::{KeyedHost, keyed_round, precedes};
use sift_bm25::mig_heavy::semi_set::collect_semi_set;
use sift_bm25::mig_heavy::unique::{Probe, UniqueHost, doc_has_term, probe_locked};
use sift_host::SiftError;

fn rng(seed: u64) -> impl FnMut(u64) -> u64 {
    let mut s = seed * 2 + 1;
    move |n| {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s % n
    }
}

fn tid_of(i: usize) -> u64 {
    ((i as u64 / 7) << 16) | (i as u64 % 7 + 1)
}

/// Matches `(key, score)` by entry; a kept row is the index of its match.
struct Keyed {
    matches: Vec<(u64, f32)>,
    at: usize,
    live: BTreeSet<usize>,
    spill: Vec<u64>,
    ties: VecDeque<u64>,
    filtered: BTreeSet<u64>,
    ranked: VecDeque<u64>,
    scored_ties: Vec<u64>,
}

impl Keyed {
    fn new(matches: Vec<(u64, f32)>) -> Self {
        Self {
            matches,
            at: 0,
            live: BTreeSet::new(),
            spill: Vec::new(),
            ties: VecDeque::new(),
            filtered: BTreeSet::new(),
            ranked: VecDeque::new(),
            scored_ties: Vec::new(),
        }
    }

    fn index(tid: u64) -> usize {
        ((tid >> 16) * 7 + (tid & 0xffff) - 1) as usize
    }
}

impl KeyedHost for Keyed {
    type Row = usize;

    fn next_candidate(&mut self) -> Result<Option<u64>, SiftError> {
        if self.at == self.matches.len() {
            return Ok(None);
        }
        self.at += 1;
        Ok(Some(tid_of(self.at - 1)))
    }

    fn compare_candidate(&mut self, row: usize) -> Result<std::cmp::Ordering, SiftError> {
        self.compare(self.at - 1, row)
    }

    fn compare(&mut self, a: usize, b: usize) -> Result<std::cmp::Ordering, SiftError> {
        Ok(self.matches[a].0.cmp(&self.matches[b].0))
    }

    fn keep_candidate(&mut self, _held: usize) -> Result<usize, SiftError> {
        self.live.insert(self.at - 1);
        Ok(self.at - 1)
    }

    fn release(&mut self, row: usize) -> Result<(), SiftError> {
        assert!(self.live.remove(&row), "row released twice");
        Ok(())
    }

    fn add_tie(&mut self, tid: u64) -> Result<(), SiftError> {
        self.spill.push(tid);
        Ok(())
    }

    fn drop_ties(&mut self) -> Result<(), SiftError> {
        self.spill.clear();
        Ok(())
    }

    fn end_collect(&mut self) -> Result<(), SiftError> {
        Ok(())
    }

    fn finish_ties(&mut self) -> Result<(), SiftError> {
        self.spill.sort_unstable();
        self.ties = self.spill.iter().copied().collect();
        Ok(())
    }

    fn next_tie(&mut self) -> Result<Option<u64>, SiftError> {
        Ok(self.ties.pop_front())
    }

    fn filter_page(&mut self, blk: u32, mask: &[u64; SIFT_OFFMASK_WORDS]) -> Result<(), SiftError> {
        for off in 0..SIFT_OFFMASK_WORDS * 64 {
            if mask[off / 64] >> (off % 64) & 1 != 0 {
                assert!(
                    self.filtered
                        .insert((u64::from(blk) << 16) | (off as u64 + 1))
                );
            }
        }
        Ok(())
    }

    fn rank_begin(&mut self) -> Result<(), SiftError> {
        self.ranked = self.filtered.iter().rev().copied().collect();
        Ok(())
    }

    fn rank_next(&mut self) -> Result<Option<(u64, f32)>, SiftError> {
        Ok(self
            .ranked
            .pop_front()
            .map(|tid| (tid, self.matches[Self::index(tid)].1)))
    }

    fn keep_scored_tie(&mut self, tid: u64, _score: f32) -> Result<(), SiftError> {
        self.scored_ties.push(tid);
        Ok(())
    }

    fn rank_end(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
}

#[test]
fn keyed_round_matches_a_full_sort_model() {
    for seed in 0..400 {
        let mut r = rng(seed);
        let n = r(60) as usize;
        let keys = 1 + r(8);
        let matches: Vec<(u64, f32)> = (0..n).map(|_| (r(keys), r(4) as f32)).collect();
        let kheld = 1 + r(12) as usize;
        let mut h = Keyed::new(matches.clone());
        let round = keyed_round(&mut h, kheld).unwrap();

        let mut sorted: Vec<u64> = matches.iter().map(|m| m.0).collect();
        sorted.sort_unstable();
        let boundary = sorted.get(kheld.min(n).wrapping_sub(1)).copied();
        let kept: BTreeSet<u64> = (0..n)
            .filter(|&i| Some(matches[i].0) <= boundary)
            .map(tid_of)
            .collect();
        assert_eq!(round.rows.len(), kheld.min(n), "seed {seed}");
        assert_eq!(
            round.rows.len() as u64 + round.ties,
            kept.len() as u64,
            "seed {seed}"
        );
        assert_eq!(h.filtered, kept, "seed {seed}");
        assert_eq!(h.scored_ties.len() as u64, round.ties, "seed {seed}");
        assert_eq!(round.complete, kept.len() == n, "seed {seed}");
        assert_eq!(
            h.live,
            round.rows.iter().map(|k| k.row).collect(),
            "seed {seed}"
        );
        let order: Vec<(u64, f32, u64)> = round
            .rows
            .iter()
            .map(|k| (matches[k.row].0, -k.score, k.tid))
            .collect();
        assert!(
            order
                .windows(2)
                .all(|w| w[0].partial_cmp(&w[1]).unwrap().is_lt()),
            "seed {seed}: {order:?}"
        );
        for row in &round.rows {
            assert_eq!(row.score, matches[row.row].1);
        }
    }
}

#[test]
fn precedes_orders_by_keys_then_score_then_entry() {
    use std::cmp::Ordering::{Equal, Greater, Less};
    for (keys, sa, ta, sb, tb, want) in [
        (Less, 0.0, 9, 9.0, 1, true),
        (Greater, 9.0, 1, 0.0, 9, false),
        (Equal, 2.0, 9, 1.0, 1, true),
        (Equal, 1.0, 1, 1.0, 2, true),
        (Equal, 0.0, 2, -0.0, 1, false),
    ] {
        assert_eq!(precedes(keys, sa, ta, sb, tb), want);
    }
}

/// Scripted probes: each attempt takes one list for the unlocked pass and one for the locked pass.
struct Unique {
    passes: VecDeque<Vec<Probe>>,
    now: Vec<Probe>,
    log: Vec<&'static str>,
}

impl UniqueHost for Unique {
    fn begin_attempt(&mut self) -> Result<(), SiftError> {
        self.log.push("attempt");
        Ok(())
    }

    fn candidates(&mut self, under_lock: bool) -> Result<usize, SiftError> {
        self.log
            .push(if under_lock { "locked" } else { "unlocked" });
        self.now = self.passes.pop_front().unwrap();
        Ok(self.now.len())
    }

    fn probe(&mut self, candidate: usize) -> Result<Probe, SiftError> {
        Ok(self.now[candidate])
    }

    fn lock(&mut self) -> Result<(), SiftError> {
        self.log.push("lock");
        Ok(())
    }

    fn unlock(&mut self) -> Result<(), SiftError> {
        self.log.push("unlock");
        Ok(())
    }

    fn wait(&mut self) -> Result<(), SiftError> {
        self.log.push("wait");
        Ok(())
    }
}

#[test]
fn unique_probe_protocol() {
    use Probe::{Duplicate, Free, Wait};
    let cases: [(&[&[Probe]], bool, &str); 5] = [
        (&[&[Free], &[]], false, "attempt unlocked lock locked"),
        (&[&[Wait, Duplicate]], true, "attempt unlocked lock"),
        (&[&[], &[Duplicate]], true, "attempt unlocked lock locked"),
        (
            &[&[Wait], &[], &[]],
            false,
            "attempt unlocked wait attempt unlocked lock locked",
        ),
        (
            &[&[], &[Wait], &[], &[]],
            false,
            "attempt unlocked lock locked unlock wait attempt unlocked lock locked",
        ),
    ];
    for (passes, duplicated, log) in cases {
        let mut h = Unique {
            passes: passes.iter().map(|p| p.to_vec()).collect(),
            now: Vec::new(),
            log: Vec::new(),
        };
        assert_eq!(probe_locked(&mut h).unwrap(), duplicated, "{log}");
        assert_eq!(h.log.join(" "), log);
    }
}

#[test]
fn doc_has_term_walks_hash_ordered_terms() {
    let (hashes, lens, terms) = ([1u32, 3, 3, 7], [2u8, 2, 2, 1], b"aabbccd");
    for (hash, term, want) in [
        (1, "aa", true),
        (3, "cc", true),
        (3, "aa", false),
        (7, "d", true),
        (9, "d", false),
    ] {
        assert_eq!(
            doc_has_term(&hashes, &lens, terms, hash, term.as_bytes()),
            want,
            "{hash} {term}"
        );
    }
}

#[test]
fn semi_set_is_sorted_distinct_and_bounded() {
    for (rows, values, max_set) in [
        (0, 1, 8),
        (50, 5, 8),
        (50, 40, 8),
        (9000, 5000, 65536),
        (9000, 5000, 3000),
        (3, 3, 0),
    ] {
        let mut r = rng(rows + values);
        let input: Vec<i64> = (0..rows).map(|_| r(values) as i64 - 2).collect();
        let mut it = input.iter().copied();
        let got = collect_semi_set(max_set, || Ok(it.next())).unwrap();
        let want: BTreeSet<i64> = input.iter().copied().collect();
        assert_eq!(
            got,
            (want.len() <= max_set).then(|| want.into_iter().collect()),
            "{rows} {values} {max_set}"
        );
    }
}

/// Versions are the packed address itself; odd offsets are invisible and `hidden` blocks unreadable.
struct Rls {
    hidden: u32,
    stop_after: usize,
    emitted: Vec<QueuedPage>,
}

impl RlsHost for Rls {
    fn visible_version(&mut self, blk: u32, offset: u16) -> Result<u64, SiftError> {
        Ok(if offset % 2 == 1 {
            0
        } else {
            (u64::from(blk) << 16) | u64::from(offset)
        })
    }

    fn readable(&mut self, versions: &mut [u64]) -> Result<usize, SiftError> {
        let shown: Vec<u64> = versions
            .iter()
            .rev()
            .copied()
            .filter(|v| (v >> 16) as u32 != self.hidden)
            .collect();
        versions[..shown.len()].copy_from_slice(&shown);
        Ok(shown.len())
    }

    fn emit(&mut self, blk: u32, mask: &[u64; SIFT_OFFMASK_WORDS]) -> Result<bool, SiftError> {
        self.emitted.push(QueuedPage { blk, mask: *mask });
        Ok(self.emitted.len() < self.stop_after)
    }
}

#[test]
fn rls_batch_emits_readable_visible_matches_in_page_order() {
    let page = |blk, offs: &[usize]| {
        let mut mask = [0u64; SIFT_OFFMASK_WORDS];
        for &o in offs {
            mask[(o - 1) / 64] |= 1 << ((o - 1) % 64);
        }
        QueuedPage { blk, mask }
    };
    let pages = [
        page(1, &[1, 2, 66]),
        page(2, &[2]),
        page(3, &[1]),
        page(4, &[512]),
    ];
    let mut h = Rls {
        hidden: 2,
        stop_after: 9,
        emitted: Vec::new(),
    };
    let out = decide_batch(&mut h, &pages).unwrap();
    assert_eq!((out.passed, out.stopped), (3, false));
    assert_eq!(h.emitted, [page(1, &[2, 66]), page(4, &[512])]);

    let mut h = Rls {
        hidden: 2,
        stop_after: 1,
        emitted: Vec::new(),
    };
    let out = decide_batch(&mut h, &pages).unwrap();
    assert_eq!((out.passed, out.stopped, h.emitted.len()), (2, true, 1));
}

struct Runs {
    docs: Vec<u64>,
    parked: u32,
    fanin: usize,
}

impl RunHost for Runs {
    fn park(&mut self) -> Result<usize, SiftError> {
        self.parked += 1;
        Ok(self.fanin)
    }

    fn place(
        &mut self,
        first: usize,
        count: usize,
        slot: usize,
        level: i32,
    ) -> Result<RunMetric, SiftError> {
        let docs = self.docs[first..first + count].iter().sum();
        self.docs[slot] = docs;
        Ok(RunMetric {
            ndocs: docs,
            level,
            ..RunMetric::default()
        })
    }

    fn unpark(&mut self) -> Result<(), SiftError> {
        self.parked -= 1;
        Ok(())
    }
}

#[test]
fn compaction_keeps_docs_and_bounds_the_newest_level() {
    let open = RunLimits {
        docs: 40,
        df: u64::MAX,
        blob: u64::MAX,
        dict: u64::MAX,
    };
    for fanin in 2..6 {
        let mut h = Runs {
            docs: Vec::new(),
            parked: 0,
            fanin,
        };
        let mut runs: Vec<RunMetric> = Vec::new();
        for added in 1..200u64 {
            h.docs.truncate(runs.len());
            h.docs.push(1);
            runs.push(RunMetric {
                ndocs: 1,
                ..RunMetric::default()
            });
            compact_runs(&mut h, &mut runs, fanin, open).unwrap();
            assert_eq!(runs.iter().map(|r| r.ndocs).sum::<u64>(), added);
            assert_eq!(h.parked, 0);
            assert!(runs.iter().all(|r| r.ndocs <= open.docs));
            let top = runs.last().unwrap().level;
            assert!(
                top == SEALED_LEVEL
                    || runs.iter().rev().take_while(|r| r.level == top).count() < fanin
            );
        }
    }
}

#[test]
fn group_ends_cover_every_run_once() {
    let run = |ndocs| RunMetric {
        ndocs,
        ..RunMetric::default()
    };
    let lim = RunLimits {
        docs: 10,
        df: u64::MAX,
        blob: u64::MAX,
        dict: u64::MAX,
    };
    assert_eq!(group_ends(&[], lim), Vec::<usize>::new());
    assert_eq!(
        group_ends(&[run(4), run(6), run(1), run(20), run(2)], lim),
        [2, 3, 4, 5]
    );
}
