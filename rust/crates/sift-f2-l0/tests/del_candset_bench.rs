use sift_f2_l0::del_route::part_may_hold_dels;
use sift_f2_l0::wire::fmix64;
use std::time::Instant;

#[derive(Copy, Clone, Debug)]
struct SynthDelRec {
    tid: u64,
}

struct SynthCandSet {
    ord: Vec<u32>,
    slots: Vec<u32>,
    mask: usize,
}

impl SynthCandSet {
    fn build(recs: &[SynthDelRec]) -> Self {
        let nu = recs.len();
        let size = (2 * nu.max(1)).next_power_of_two();
        let mask = size - 1;
        let mut ord: Vec<u32> = (0..nu as u32).collect();
        let mut ordered = 1usize;
        while ordered < nu && recs[ordered - 1].tid <= recs[ordered].tid {
            ordered += 1;
        }
        if ordered < nu {
            ord.sort_unstable_by(|&a, &b| {
                recs[a as usize]
                    .tid
                    .cmp(&recs[b as usize].tid)
                    .then_with(|| a.cmp(&b))
            });
        }
        let mut slots = vec![0u32; size];
        for (i, &idx) in ord.iter().enumerate() {
            let tid = recs[idx as usize].tid;
            let mut h = (fmix64(tid) as usize) & mask;
            while slots[h] != 0 && recs[ord[(slots[h] - 1) as usize] as usize].tid != tid {
                h = (h + 1) & mask;
            }
            if slots[h] == 0 {
                slots[h] = (i + 1) as u32;
            }
        }
        Self { ord, slots, mask }
    }

    fn first_for(&self, recs: &[SynthDelRec], tid: u64) -> u32 {
        let mut h = (fmix64(tid) as usize) & self.mask;
        while self.slots[h] != 0
            && recs[self.ord[(self.slots[h] - 1) as usize] as usize].tid != tid
        {
            h = (h + 1) & self.mask;
        }
        self.slots[h]
    }

    fn range(&self, recs: &[SynthDelRec], lo: u64, hi: u64) -> (usize, usize) {
        let from = self.ord.partition_point(|&idx| recs[idx as usize].tid < lo);
        let rest = &self.ord[from..];
        let to = from + rest.partition_point(|&idx| recs[idx as usize].tid <= hi);
        (from, to)
    }

    fn may_hold(&self, recs: &[SynthDelRec], done: &[bool], tid_min: u64, tid_max: u64) -> bool {
        if tid_max == 0 {
            return true;
        }
        let (from, to) = self.range(recs, tid_min, tid_max);
        for &idx in &self.ord[from..to] {
            if !done[idx as usize] {
                return true;
            }
        }
        false
    }

    fn range_targets(
        &self,
        recs: &[SynthDelRec],
        done: &[bool],
        tid_min: u64,
        tid_max: u64,
    ) -> Vec<u64> {
        let (from, to) = if tid_max != 0 {
            self.range(recs, tid_min, tid_max)
        } else {
            (0, self.ord.len())
        };
        let mut out = Vec::new();
        let mut k = from;
        while k < to {
            let tid = recs[self.ord[k] as usize].tid;
            let mut has_unres = false;
            while k < to && recs[self.ord[k] as usize].tid == tid {
                if !done[self.ord[k] as usize] {
                    has_unres = true;
                }
                k += 1;
            }
            if has_unres {
                out.push(tid);
            }
        }
        out
    }
}

#[test]
fn del_candset_hoisted_range_filter_equivalence_and_bench() {
    const NPARTS: usize = 1_000;
    const NDELS: usize = 5_000;

    // 1,000 parts with disjoint TID ranges; 5,000 pending deletes spread across 50 parts
    // in unsorted order (with duplicates and boundary TIDs).
    let parts: Vec<(u64, u64)> = (0..NPARTS)
        .map(|p| {
            let base = (p as u64) * 100_000 + 1;
            (base, base + 50_000)
        })
        .collect();

    let mut recs = Vec::with_capacity(NDELS);
    for i in 0..NDELS {
        let hit_part = ((i * 37) % 50) * 20; // 50 distinct parts out of 1,000
        let base = parts[hit_part].0;
        let off = match i % 100 {
            0 => 0,      // exact tid_min boundary
            1 => 50_000, // exact tid_max boundary
            _ => ((i as u64).wrapping_mul(2654435761) % 49_999) + 1,
        };
        recs.push(SynthDelRec { tid: base + off });
    }

    // Baseline: per-part Vec<u64> + linear scan + per-part CandSet::build + full ord scan.
    let mut done_before = vec![false; NDELS];
    let mut cand_parts_before = Vec::new();
    let mut probed_tids_before = 0usize;
    let t0 = Instant::now();
    for (p, &(tid_min, tid_max)) in parts.iter().enumerate() {
        let tids: Vec<u64> = recs.iter().map(|r| r.tid).collect();
        if !part_may_hold_dels(&tids, &done_before, tid_min, tid_max) {
            continue;
        }
        cand_parts_before.push(p);
        let cs = SynthCandSet::build(&recs);
        let targets = cs.range_targets(&recs, &done_before, 0, 0);
        probed_tids_before += targets.len();
        for (idx, r) in recs.iter().enumerate() {
            if !done_before[idx] && r.tid >= tid_min && r.tid <= tid_max {
                done_before[idx] = true;
            }
        }
    }
    let dt_before = t0.elapsed();

    // Optimized: single hoisted CandSet::build + O(log N) may_hold + range-restricted targets.
    let mut done_after = vec![false; NDELS];
    let mut cand_parts_after = Vec::new();
    let mut probed_tids_after = 0usize;
    let t1 = Instant::now();
    let cs = SynthCandSet::build(&recs);
    for (p, &(tid_min, tid_max)) in parts.iter().enumerate() {
        if !cs.may_hold(&recs, &done_after, tid_min, tid_max) {
            continue;
        }
        cand_parts_after.push(p);
        let targets = cs.range_targets(&recs, &done_after, tid_min, tid_max);
        probed_tids_after += targets.len();
        let (from, to) = cs.range(&recs, tid_min, tid_max);
        for &idx in &cs.ord[from..to] {
            done_after[idx as usize] = true;
        }
    }
    let dt_after = t1.elapsed();

    assert_eq!(cand_parts_before, cand_parts_after);
    assert_eq!(cand_parts_after.len(), 50);
    assert_eq!(done_before, done_after);
    assert!(done_after.iter().all(|&d| d));
    assert!(probed_tids_after < probed_tids_before / 10);

    // Edge cases: tid_max == 0 always returns true; all-done range returns false; hash lookup hits.
    assert!(cs.may_hold(&recs, &done_after, 0, 0));
    assert!(!cs.may_hold(&recs, &done_after, parts[0].0, parts[0].1));
    assert_ne!(cs.first_for(&recs, recs[0].tid), 0);
    assert_eq!(cs.first_for(&recs, u64::MAX), 0);

    eprintln!(
        "[bench del_candset P={NPARTS} N={NDELS}] before={:?} (probed={}) after={:?} (probed={}) speedup={:.1}x",
        dt_before,
        probed_tids_before,
        dt_after,
        probed_tids_after,
        dt_before.as_secs_f64() / dt_after.as_secs_f64().max(1e-9),
    );
}
