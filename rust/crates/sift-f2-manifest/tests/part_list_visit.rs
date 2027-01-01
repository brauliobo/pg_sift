use std::collections::HashMap;
use std::ops::ControlFlow;

use sift_f2_manifest::partlist::{format_partlist_checkpoint_page, format_partlist_delta_page};
use sift_f2_manifest::partlist_stream::{ListPages, PartListPages, visit_partlist_with};
use sift_f2_manifest::wire::{SIFT_PARTLIST_CAP, SIFT_PARTLIST_DELTA_MAX_DEPTH, SiftPartDesc, SiftPartitionEntry};
use sift_f2_wire::page::{BLCKSZ, SiftPageType};
use sift_host::{BlockNo, SiftError};

const PART_ID: u64 = 7;

fn part(part_gen: u64, nrows: u64) -> SiftPartDesc {
    SiftPartDesc { part_gen, nrows, ngranules: 1, ..SiftPartDesc::default() }
}

struct List {
    pages: HashMap<u32, [u8; BLCKSZ]>,
    entry: SiftPartitionEntry,
    depth: u16,
}

impl ListPages for &List {
    fn read(
        &mut self,
        blk: BlockNo,
        _: SiftPageType,
        _: u32,
        _: u64,
        _: u32,
        page: &mut [u8; BLCKSZ],
    ) -> Result<(), SiftError> {
        *page = self.pages[&blk.as_u32()];
        Ok(())
    }

    fn named<T>(&self, found: Result<T, SiftError>) -> Result<T, SiftError> {
        found.map_err(|error| error.with_hint("the list of the test"))
    }
}

impl List {
    fn checkpoint(parts: &[SiftPartDesc]) -> Self {
        let (mut pages, chunks) = (HashMap::new(), parts.chunks(SIFT_PARTLIST_CAP));
        let npages = chunks.len() as u32;
        for (blk, chunk) in (1..).zip(chunks) {
            let mut img = [0u8; BLCKSZ];
            let next = if blk == npages { BlockNo::INVALID } else { BlockNo::new(blk + 1) };
            format_partlist_checkpoint_page(&mut img, PART_ID, 1, chunk, next, None).unwrap();
            pages.insert(blk, img);
        }
        let entry = SiftPartitionEntry {
            part_id: PART_ID,
            manifest_gen: 1,
            manifest_blk: 1,
            nparts: parts.len() as u32,
            ..SiftPartitionEntry::default()
        };
        Self { pages, entry, depth: 0 }
    }

    fn edit(&mut self, drops: &[u64], adds: &[SiftPartDesc], updates: &[SiftPartDesc]) {
        let (mut img, blk) = ([0u8; BLCKSZ], self.pages.len() as u32 + 1);
        let (prev, prev_gen) = (BlockNo::new(self.entry.manifest_blk), self.entry.manifest_gen);
        self.depth += 1;
        format_partlist_delta_page(
            &mut img,
            PART_ID,
            prev_gen + 1,
            prev,
            prev_gen,
            self.depth,
            drops,
            adds,
            updates,
            None,
        )
        .unwrap();
        self.pages.insert(blk, img);
        self.entry.manifest_blk = blk;
        self.entry.manifest_gen = prev_gen + 1;
        self.entry.nparts = self.entry.nparts + adds.len() as u32 - drops.len() as u32;
    }

    fn visit(&self, limit: usize) -> Result<(Vec<SiftPartDesc>, PartListPages), SiftError> {
        let mut parts = Vec::new();
        let read = visit_partlist_with(&self.entry, self.pages.len() as u32 + 1, None, &mut &*self, &mut |part| {
            parts.push(*part);
            Ok(if parts.len() == limit { ControlFlow::Break(()) } else { ControlFlow::Continue(()) })
        })?;
        Ok((parts, read))
    }

    fn failure(&self) -> String {
        self.visit(usize::MAX).unwrap_err().to_string()
    }
}

fn next(state: &mut u64, below: usize) -> usize {
    *state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    (*state >> 33) as usize % below
}

#[test]
fn edits_are_seen_in_list_order() {
    for seed in 1..=20u64 {
        let mut state = seed;
        let mut model: Vec<_> = (1..=60).map(|g| part(g, 100)).collect();
        let (mut list, mut last) = (List::checkpoint(&model), 60);
        for round in 0..SIFT_PARTLIST_DELTA_MAX_DEPTH as u64 {
            let dropped = model.remove(next(&mut state, model.len())).part_gen;
            let updates: Vec<_> = (0..3)
                .map(|n| {
                    let at = next(&mut state, model.len());
                    model[at].nrows = 1000 * (round + 1) + n;
                    model[at]
                })
                .collect();
            let adds: Vec<_> = (1..=next(&mut state, 3) as u64).map(|n| part(last + n, 1)).collect();
            last += adds.len() as u64;
            model.extend_from_slice(&adds);
            list.edit(&[dropped], &adds, &updates);
            assert_eq!(list.visit(usize::MAX).unwrap().0, model, "seed {seed}, edit {round}");
        }
    }
}

#[test]
fn an_early_stop_reads_only_the_pages_it_needs() {
    let parts: Vec<_> = (1..=10 * SIFT_PARTLIST_CAP as u64).map(|g| part(g, 1)).collect();
    let list = List::checkpoint(&parts);
    let (seen, read) = list.visit(SIFT_PARTLIST_CAP + 1).unwrap();
    assert_eq!((seen.as_slice(), read.pages_read), (&parts[..=SIFT_PARTLIST_CAP], 2));
    assert_eq!(list.visit(usize::MAX).unwrap().1.pages_read, 10);
}

#[test]
fn edits_of_unknown_parts_are_corruption() {
    let base = || List::checkpoint(&[part(1, 1), part(2, 1), part(3, 1)]);
    let mut list = base();
    list.edit(&[9], &[], &[]);
    assert!(list.failure().contains("drops unknown part 9"));
    let mut list = base();
    list.edit(&[], &[], &[part(9, 5)]);
    assert!(list.failure().contains("updates unknown part 9"));
    let mut list = base();
    list.edit(&[2], &[], &[]);
    list.edit(&[], &[], &[part(2, 5)]);
    assert!(list.failure().contains("updates unknown part 2"));
    let mut list = base();
    list.edit(&[2], &[], &[]);
    list.edit(&[2], &[], &[]);
    assert!(list.failure().contains("drops unknown part 2"));
}

#[test]
fn a_count_that_differs_from_the_directory_is_corruption() {
    for nparts in [2, 4] {
        let mut list = List::checkpoint(&[part(1, 1), part(2, 1), part(3, 1)]);
        list.edit(&[], &[], &[part(1, 5)]);
        list.entry.nparts = nparts;
        assert!(list.failure().contains("the directory says"));
    }
}

#[test]
fn a_head_that_does_not_match_the_directory_is_named_by_the_pages() {
    let mut list = List::checkpoint(&[part(1, 100)]);
    list.entry.part_id += 1;
    let error = list.visit(usize::MAX).unwrap_err();
    assert!(error.to_string().contains("mismatched header"), "{error}");
    assert_eq!(error.hint(), "the list of the test");
}
