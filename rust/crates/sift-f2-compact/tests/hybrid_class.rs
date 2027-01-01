//! The granules a hybrid compaction rewrites, against sweeps over the granules in key order that repeat until none
//! changes.

use sift_f2_compact::{HybClassItem, SIFT_KEY_BYTES_MAX, hyb_class_close, sort_class_items};
use std::time::{Duration, Instant};

const KB: usize = 2;
type Key = [u8; KB];

fn key(bytes: &[u8]) -> Key {
    bytes[..KB].try_into().unwrap()
}

fn padded(value: usize) -> [u8; SIFT_KEY_BYTES_MAX] {
    let mut out = [0; SIFT_KEY_BYTES_MAX];
    out[..KB].copy_from_slice(&(value as u16).to_be_bytes());
    out
}

/// The highest key that a rewritten granule reached, by epoch and for those of an unknown one.
#[derive(Default)]
struct Reached {
    unknown: Option<Key>,
    epochs: [Option<Key>; 4],
}

impl Reached {
    fn add(&mut self, item: &HybClassItem, hi: Key) {
        let slot = if item.epoch_ok { &mut self.epochs[item.epoch_id as usize] } else { &mut self.unknown };
        *slot = (*slot).max(Some(hi));
    }

    fn covers(&self, item: &HybClassItem, lo: Key) -> bool {
        item.epoch_ok && [self.unknown, self.epochs[item.epoch_id as usize]].into_iter().flatten().any(|hi| lo <= hi)
    }
}

/// Rewrites granules that overlap in key order; says whether any was added.
fn sweep_up(items: &mut [HybClassItem]) -> bool {
    let (mut reached, mut active, mut changed) = (Reached::default(), Vec::<usize>::new(), false);
    for at in 0..items.len() {
        active.retain(|&before| {
            let (act, cur) = (&items[before], &items[at]);
            let meets = act.hi[..KB] >= cur.lo[..KB]
                && if cur.rewrite {
                    !cur.epoch_ok || act.epoch_id == cur.epoch_id
                } else {
                    act.part_idx != cur.part_idx && act.epoch_id == cur.epoch_id
                };
            if meets && !act.rewrite {
                (items[before].rewrite, items[at].rewrite, changed) = (true, true, true);
            }
            if items[before].rewrite {
                reached.add(&items[before], key(&items[before].hi));
            }
            !items[before].rewrite && items[before].hi[..KB] >= items[at].lo[..KB]
        });
        if !items[at].rewrite && reached.covers(&items[at], key(&items[at].lo)) {
            (items[at].rewrite, changed) = (true, true);
        }
        if items[at].rewrite {
            reached.add(&items[at], key(&items[at].hi));
        } else {
            active.push(at);
        }
    }
    changed
}

/// The same from the last granule to the first, with the keys inverted.
fn sweep_down(items: &mut [HybClassItem]) -> bool {
    let (mut reached, mut changed) = (Reached::default(), false);
    for item in items.iter_mut().rev() {
        if !item.rewrite && reached.covers(item, key(&item.hi).map(|b| !b)) {
            (item.rewrite, changed) = (true, true);
        }
        if item.rewrite {
            reached.add(item, key(&item.lo).map(|b| !b));
        }
    }
    changed
}

fn fill_small(items: &mut [HybClassItem], at: usize, beside: usize) -> bool {
    let (item, next) = (&items[at], &items[beside]);
    let same_epoch = !item.epoch_ok || !next.epoch_ok || item.epoch_id == next.epoch_id;
    let fills = !item.rewrite && item.small && next.rewrite && same_epoch;
    items[at].rewrite |= fills;
    fills
}

/// `places` has the place of each granule of a part.
fn close_by_sweeps(items: &mut [HybClassItem], places: &[Vec<usize>]) {
    loop {
        let mut changed = sweep_up(items) | sweep_down(items);
        for part in places {
            for pair in part.windows(2) {
                changed |= fill_small(items, pair[1], pair[0]);
            }
            for pair in part.windows(2).rev() {
                changed |= fill_small(items, pair[0], pair[1]);
            }
        }
        if !changed {
            return;
        }
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % n
    }
}

/// A few parts of granules over narrow keys, which overlap, touch and nest.
fn random_items(rnd: &mut Random) -> (Vec<HybClassItem>, Vec<Vec<usize>>) {
    let nparts = 1 + rnd.below(4);
    let (span, width, epochs) = (4 + rnd.below(200), 1 + rnd.below(12), 1 + rnd.below(4));
    let (dirty, unknown, small) = (rnd.below(12), if rnd.below(3) == 0 { rnd.below(6) } else { 0 }, rnd.below(60));
    let mut items = Vec::new();
    for part in 0..nparts {
        let mut at = rnd.below(span);
        for granule in 0..rnd.below(40) {
            let lo = at + rnd.below(3);
            let hi = lo + rnd.below(width);
            let epoch_ok = rnd.below(100) >= unknown;
            items.push(HybClassItem {
                part_idx: part as u16,
                granule: granule as u32,
                epoch_ok,
                epoch_id: if epoch_ok { rnd.below(epochs) as i64 } else { 0 },
                rewrite: !epoch_ok || rnd.below(100) < dirty,
                small: rnd.below(100) < small,
                lo: padded(lo),
                hi: padded(hi),
                ..Default::default()
            });
            at = if rnd.below(4) == 0 { lo } else { hi };
        }
    }
    sort_class_items(&mut items, KB);
    let mut places = vec![Vec::new(); nparts];
    for (part, places) in places.iter_mut().enumerate() {
        *places = (0..items.len()).filter(|&at| usize::from(items[at].part_idx) == part).collect();
        places.sort_by_key(|&at| items[at].granule);
    }
    (items, places)
}

fn rewrites(items: &[HybClassItem]) -> Vec<bool> {
    items.iter().map(|item| item.rewrite).collect()
}

#[test]
fn the_closure_rewrites_what_the_sweeps_do() {
    for seed in 1..=20_000 {
        let (mut items, places) = random_items(&mut Random(seed));
        let mut swept = items.clone();
        close_by_sweeps(&mut swept, &places);
        hyb_class_close(&mut items, KB);
        assert_eq!(rewrites(&items), rewrites(&swept), "seed {seed}");
    }
}

/// How many of the granules are rewritten. The limit is far below what comparing every pair of them takes.
fn close_many(mut items: Vec<HybClassItem>) -> usize {
    let start = Instant::now();
    hyb_class_close(&mut items, KB);
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    items.iter().filter(|item| item.rewrite).count()
}

fn granule(part: u16, granule: usize, lo: usize, hi: usize) -> HybClassItem {
    let (lo, hi) = (padded(lo), padded(hi));
    HybClassItem { part_idx: part, granule: granule as u32, lo, hi, ..Default::default() }
}

#[test]
fn many_granules_that_overlap_close_fast() {
    const N: usize = 40_000;
    let chain = [granule(1, 0, 0, 0)].into_iter().chain((0..N).map(|g| granule(0, g, g, g + 1)));
    assert_eq!(close_many(chain.collect()), N + 1);
    let nested = (0..=N).map(|g| granule(0, g, g % 7, usize::from(u16::MAX) - g % 5));
    assert_eq!(close_many(nested.collect()), 0);
}

#[test]
fn hybrid_format_distinguishes_failed_reads_from_old_formats() {
    use sift_f2_compact::hybrid::supports_format_24;
    assert!(!supports_format_24(Ok(None)).unwrap());
    assert!(!supports_format_24(Ok(Some((3, 0, false)))).unwrap());
    assert!(supports_format_24(Ok(Some((4, 0, false)))).unwrap());
    assert!(supports_format_24(Err(sift_host::SiftError::corrupt_index("broken metadata"))).is_err());
}
