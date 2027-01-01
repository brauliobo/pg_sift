use sift_f2_cube::abi_types_core::ScopeGenerationRunV3C as Run;

#[derive(Clone, Copy, Debug)]
pub struct Relocation {
    pub source: (u64, u32),
    pub target: (u64, u32),
    pub count: u32,
}

impl Relocation {
    pub fn valid(self) -> bool {
        self.count > 0
            && self.source.0 != 0
            && self.target.0 != 0
            && self.source.1.checked_add(self.count).is_some()
            && self.target.1.checked_add(self.count).is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackedRun {
    pub run: Run,
    pub original_gen: u64,
    original_first: u32,
}

impl From<Run> for TrackedRun {
    fn from(run: Run) -> Self {
        Self { original_gen: run.part_gen, original_first: run.physical_first, run }
    }
}

impl TrackedRun {
    fn segment(self, start: u32, end: u32, part_gen: u64, physical_first: u32) -> Self {
        let offset = start - self.run.physical_first;
        Self {
            run: Run {
                local_base: self.run.local_base + u64::from(offset),
                part_gen,
                physical_first,
                granule_count: end - start,
            },
            original_gen: self.original_gen,
            original_first: self.original_first + offset,
        }
    }

    pub fn restore(&mut self) {
        self.run.part_gen = self.original_gen;
        self.run.physical_first = self.original_first;
    }
}

fn overlaps(moves: &mut [Relocation], key: fn(&Relocation) -> (u64, u32)) -> bool {
    moves.sort_unstable_by_key(key);
    moves.windows(2).any(|pair| {
        let (generation, start) = key(&pair[0]);
        let (next_gen, next) = key(&pair[1]);
        generation == next_gen && next < start + pair[0].count
    })
}

pub fn relocate(runs: &mut Vec<TrackedRun>, moves: &mut [Relocation]) {
    if moves.is_empty()
        || moves.iter().any(|m| !m.valid())
        || overlaps(moves, |m| m.target)
        || overlaps(moves, |m| m.source)
    {
        return;
    }
    let mut next = Vec::with_capacity(runs.len());
    for &tracked in runs.iter() {
        let run = tracked.run;
        let mut cur = run.physical_first;
        let end = cur + run.granule_count;
        let at = moves.partition_point(|m| (m.source.0, m.source.1 + m.count) <= (run.part_gen, cur));
        for m in &moves[at..] {
            let (generation, start) = m.source;
            if generation != run.part_gen || start >= end || cur >= end {
                break;
            }
            let lo = cur.max(start);
            let hi = end.min(start + m.count);
            if lo > cur {
                next.push(tracked.segment(cur, lo, generation, cur));
            }
            next.push(tracked.segment(lo, hi, m.target.0, m.target.1 + (lo - start)));
            cur = hi;
        }
        if cur == run.physical_first {
            next.push(tracked);
        } else if cur < end {
            next.push(tracked.segment(cur, end, run.part_gen, cur));
        }
    }
    *runs = next;
}
