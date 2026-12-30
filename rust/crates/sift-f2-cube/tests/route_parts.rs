use sift_f2_cube::abi_types_core::SiftEntRoutePartRecC as Record;
use sift_f2_cube::route_parts::{RouteMerge, RouteSource, RouteStats};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Run {
    rows: Vec<(i64, i64, u64)>,
    pos: usize,
}

impl RouteSource for Run {
    type Error = core::convert::Infallible;

    fn rewind(&mut self) {
        self.pos = 0;
    }

    fn read(&mut self) -> Result<Option<Record>, Self::Error> {
        Ok(self.rows.get(self.pos).map(|&(entity_id, home, part_gen)| {
            self.pos += 1;
            Record {
                entity_id,
                home,
                part_gen,
            }
        }))
    }
}

#[test]
fn both_passes_match_sorted_union_and_distinct_homes() {
    for count in [0, 1, 2, 7, 33] {
        let mut union = BTreeSet::new();
        let mut runs = Vec::new();
        for i in 0..count {
            let mut run = Run::default();
            for j in 0..i * 19 {
                let row = (j % 23 - 12, (i * j) % 137 - 80, u64::MAX - (j % 71) as u64);
                run.rows.extend([row, row]);
                union.insert(row);
            }
            run.rows.sort_unstable();
            runs.push(run);
        }
        let mut homes = BTreeMap::<_, BTreeSet<_>>::new();
        let mut keys = BTreeSet::new();
        let mut gens = BTreeSet::new();
        for &(id, home, part) in &union {
            homes.entry(id).or_default().insert(home);
            keys.insert(home);
            gens.insert(part);
        }
        let words: usize = homes
            .values()
            .filter(|h| h.len() > 1)
            .map(|h| 1 + h.len())
            .sum();
        let mut merge = RouteMerge::new(runs).unwrap();
        for _ in 0..2 {
            let mut stats = RouteStats::default();
            let mut rows = Vec::new();
            while let Some(rec) = merge.read().unwrap() {
                stats.add(rec);
                rows.push((rec.entity_id, rec.home, rec.part_gen));
            }
            assert!(rows.iter().eq(&union));
            assert_eq!(stats.entries as usize, union.len());
            assert_eq!(stats.entities as usize, homes.len());
            assert_eq!(stats.words as usize, words);
            let (k, g) = stats.dictionaries();
            assert!(k.iter().eq(&keys));
            assert!(g.iter().eq(&gens));
            merge.rewind().unwrap();
        }
    }
}
