use core::convert::Infallible;

use sift_f2_scope_store::named_parts::{
    BridgeRecord, NamedParts, NamedPartsHost, PartSource, PlanPartition, resolve_named_parts,
};

/// A bridge of `(retired generation, its compaction inputs, outputs)` rows.
#[derive(Default)]
struct Host {
    bridge: Vec<(u64, Vec<u64>, Vec<u64>)>,
    skippable: bool,
    added: Vec<(u32, PartSource)>,
    unnamed: Vec<(u32, u32)>,
}

impl NamedPartsHost for Host {
    type Error = Infallible;

    fn pin_bridge(&mut self) -> Result<(), Infallible> {
        Ok(())
    }

    fn lookup(&mut self, part_gen: u64) -> Result<Option<BridgeRecord>, Infallible> {
        let at = self.bridge.iter().position(|r| r.0 == part_gen);
        Ok(at.map(|at| BridgeRecord {
            handle: at as u32,
            part_id: 7,
            old_gens: self.bridge[at].1.clone(),
            new_gens: self.bridge[at].2.iter().map(|&g| (g, 0)).collect(),
        }))
    }

    fn deletes(&mut self, _: PartSource, _: u64, _: u64) -> Result<bool, Infallible> {
        Ok(true)
    }

    fn mark_replacements(&mut self, _: &[(u64, u64)]) -> Result<(), Infallible> {
        Ok(())
    }

    fn is_replacement(&mut self, _: u64) -> Result<bool, Infallible> {
        Ok(false)
    }

    fn mark_unnamed(&mut self, handle: u32, old: u32, _: u64, _: Option<u32>) -> Result<(), Infallible> {
        self.unnamed.push((handle, old));
        Ok(())
    }

    fn dead_len(&self) -> u32 {
        0
    }

    fn index_dead(&mut self, _: u32) -> Result<Option<u32>, Infallible> {
        Ok(None)
    }

    fn skippable(&mut self, _: u32) -> Result<bool, Infallible> {
        Ok(self.skippable)
    }

    fn add(&mut self, entry: u32, source: PartSource, _: u64, _: Option<u32>) -> Result<(), Infallible> {
        self.added.push((entry, source));
        Ok(())
    }
}

fn resolve(host: &mut Host, live: &[u64], named: &[u64]) -> NamedParts {
    let partitions = [PlanPartition { part_id: 7, nparts: live.len() as u32, has_col_delta: false }];
    resolve_named_parts(host, &partitions, live, named).unwrap()
}

#[test]
fn live_parts_need_no_bridge() {
    let mut host = Host::default();
    let out = resolve(&mut host, &[1, 2], &[2, 0, 1]);
    assert_eq!(out, NamedParts::default());
    let source = |index| PartSource::Live { partition: 0, index };
    assert_eq!(host.added, [(0, source(1)), (2, source(0))]);
}

#[test]
fn retired_part_is_bridged_and_its_unnamed_inputs_marked() {
    let mut host = Host { bridge: vec![(1, vec![1, 2], vec![3])], ..Host::default() };
    let out = resolve(&mut host, &[3], &[1]);
    assert!(out.bridged && out.missing == 0);
    assert_eq!(host.added, [(0, PartSource::Retired(0))]);
    assert_eq!(host.unnamed, [(0, 1)]);
}

#[test]
fn unresolved_part_is_skipped_or_missing() {
    let chain = |n: u64| (1..=n).map(|g| (g, vec![g], vec![g + 1])).collect();
    for (hops, skippable, missing, skipped) in
        [(0, false, 1, false), (0, true, 0, true), (4, false, 0, false), (5, false, 1, false)]
    {
        let mut host = Host { bridge: chain(hops), skippable, ..Host::default() };
        let out = resolve(&mut host, &[hops.max(1) + 1], &[1]);
        assert_eq!((out.missing, out.skipped), (missing, skipped));
    }
}

#[test]
fn generation_index_keeps_colliding_parts_and_replaces_earlier_slots() {
    use sift_f2_scope_store::slot_dims::{gen_map_capacity, gen_map_find, gen_map_put};

    for count in [1, 8, 9, 31, 64, 257] {
        let capacity = gen_map_capacity(count);
        let mask = capacity - 1;
        let mut generations = vec![0; capacity as usize];
        let mut slots = vec![0; capacity as usize];
        let generation = |i: u32| 1 + ((u64::from(i) * u64::from(capacity)) << 32);
        for round in 0..2 {
            for i in 0..count {
                let steps = gen_map_put(&mut generations, &mut slots, mask, generation(i), round * count + i);
                assert_eq!(steps, i + 1);
            }
            for i in 0..count {
                assert_eq!(gen_map_find(&generations, &slots, mask, generation(i)), Some(round * count + i));
            }
            assert_eq!(gen_map_find(&generations, &slots, mask, generation(count)), None);
            assert_eq!(gen_map_find(&generations, &slots, mask, 0), None);
        }
    }
}
