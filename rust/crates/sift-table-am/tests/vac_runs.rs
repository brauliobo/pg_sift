//! The merge of the parts that a VACUUM rewrites, against the same order computed in memory.

use sift_table_am::vac_order::{SIFT_COMPACT_STRAY_BYTES, SIFT_VAC_BOUND_BYTES, VacPartMeta, order_vac_chunks};
use sift_table_am::vac_runs_engine::{
    StrayRangeNode, VacItemMeta, VacRunStream, VacSortKey, VacSpoolHost, vac_runs_finish_engine,
};

/// The position of a part, and the transaction and generation it is sorted by.
type Item = (usize, u64, u64);

#[derive(Default)]
struct Spool {
    items: Vec<Item>,
    at: usize,
    open: bool,
}

/// `parts` are in the order of their transaction and generation, which are both the position plus one.
struct Memory {
    parts: Vec<VacPartMeta>,
    spools: Vec<Spool>,
    trees: Vec<Vec<StrayRangeNode>>,
}

impl Memory {
    fn spool(&mut self, handle: usize) -> &mut Spool {
        let spool = &mut self.spools[handle - 1];
        assert!(spool.open);
        spool
    }

    fn meta(&self, (part, xid, gen_id): Item) -> VacItemMeta {
        let part = &self.parts[part];
        let age = part.age as u64 + 1;
        let key = VacSortKey { xid, gen_id, part_xid: age, part_gen: age, lo: part.key_lo };
        VacItemMeta { nbytes: part.nbytes, key, key_hi: part.key_hi }
    }
}

impl VacSpoolHost for Memory {
    type Err = ();
    type Item = Item;

    fn pool_open(&mut self) -> Result<usize, ()> {
        self.spools.push(Spool { open: true, ..Spool::default() });
        Ok(self.spools.len())
    }
    fn spool_close(&mut self, sp: usize) -> Result<(), ()> {
        self.spool(sp).open = false;
        Ok(())
    }
    fn spool_rewind(&mut self, sp: usize) -> Result<(), ()> {
        self.spool_seek_item(sp, 0)
    }
    fn spool_len_items(&mut self, sp: usize) -> Result<u64, ()> {
        Ok(self.spool(sp).items.len() as u64)
    }
    fn spool_seek_item(&mut self, sp: usize, idx: u64) -> Result<(), ()> {
        self.spool(sp).at = idx as usize;
        Ok(())
    }
    fn spool_read_item(&mut self, sp: usize) -> Result<(Item, VacItemMeta), ()> {
        let spool = self.spool(sp);
        let item = spool.items[spool.at];
        spool.at += 1;
        Ok((item, self.meta(item)))
    }
    fn spool_write_item(&mut self, sp: usize, item: &Item, xid: u64, gen_id: u64) -> Result<(), ()> {
        self.spool(sp).items.push((item.0, xid, gen_id));
        Ok(())
    }
    fn check_interrupts(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn log_merge_passes(&mut self, _: u32) -> Result<(), ()> {
        Ok(())
    }
    fn log_host_attached(&mut self, _: u64, _: u64) -> Result<(), ()> {
        Ok(())
    }
    fn log_total_attached(&mut self, _: u64, _: u64) -> Result<(), ()> {
        Ok(())
    }
    fn tree_open(&mut self, nnodes: u64) -> Result<usize, ()> {
        self.trees.push(vec![StrayRangeNode::default(); nnodes as usize]);
        Ok(self.trees.len() - 1)
    }
    fn tree_close(&mut self, handle: usize) -> Result<(), ()> {
        self.trees[handle].clear();
        Ok(())
    }
    fn tree_read(&mut self, handle: usize, idx: u64) -> Result<StrayRangeNode, ()> {
        Ok(self.trees[handle][idx as usize])
    }
    fn tree_write(&mut self, handle: usize, idx: u64, node: StrayRangeNode) -> Result<(), ()> {
        self.trees[handle][idx as usize] = node;
        Ok(())
    }
}

/// The positions of the parts after the merge, each with whether it follows a larger part it overlaps.
fn merged(parts: &[VacPartMeta], arrival: &[usize]) -> (Vec<usize>, Vec<bool>) {
    let mut host = Memory { parts: parts.to_vec(), spools: Vec::new(), trees: Vec::new() };
    let mut runs = VacRunStream::default();
    for &part in arrival {
        let age = part as u64 + 1;
        let item = (part, age, age);
        let key = host.meta(item).key;
        runs.append(&mut host, &item, key).unwrap();
    }
    let large = parts.iter().filter(|part| part.nbytes >= SIFT_COMPACT_STRAY_BYTES).count();
    let spool = vac_runs_finish_engine(&mut host, runs, large > 0 && large < parts.len()).unwrap();
    assert_eq!(host.spools.iter().filter(|spool| spool.open).count(), 1);
    let items = &host.spools[spool - 1].items;
    items.iter().map(|&(part, _, gen_id)| (part, gen_id != part as u64 + 1)).unzip()
}

fn part(age: usize, nbytes: u64, lo: u8, hi: u8) -> VacPartMeta {
    let bound = |key| [key; SIFT_VAC_BOUND_BYTES];
    VacPartMeta { age, nbytes, key_lo: bound(lo), key_hi: bound(hi) }
}

fn check(parts: &[VacPartMeta], arrival: &[usize]) {
    let expected = order_vac_chunks(parts);
    assert_eq!(merged(parts, arrival), (expected.order, expected.attached), "{parts:?}");
}

#[test]
fn a_small_part_follows_its_host_even_when_it_is_older() {
    let large = SIFT_COMPACT_STRAY_BYTES;
    check(&[part(0, large, 50, 60), part(1, 1, 10, 11), part(2, large, 10, 20)], &[0, 1, 2]);
    check(&[part(0, 1, 10, 11), part(1, large, 10, 20)], &[1, 0]);
}

#[test]
fn the_merge_gives_the_order_computed_in_memory() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = |below: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % below
    };
    for _ in 0..2_000 {
        let count = random(24) as usize + 1;
        let parts: Vec<_> = (0..count)
            .map(|age| {
                let (lo, width) = (random(60) as u8, random(8) as u8);
                part(age, if random(2) == 0 { 1 } else { SIFT_COMPACT_STRAY_BYTES }, lo, lo + width)
            })
            .collect();
        let mut arrival: Vec<_> = (0..count).collect();
        (1..count).rev().for_each(|last| arrival.swap(last, random(last as u64 + 1) as usize));
        check(&parts, &arrival);
    }
}

fn bound_u32(v: u32) -> [u8; SIFT_VAC_BOUND_BYTES] {
    let mut b = [0u8; SIFT_VAC_BOUND_BYTES];
    b[..4].copy_from_slice(&v.to_be_bytes());
    b
}

fn oracle_order_chunks(parts: &[VacPartMeta]) -> (Vec<usize>, Vec<bool>) {
    let n = parts.len();
    let mut first = vec![usize::MAX; n];
    let mut next = vec![usize::MAX; n];
    let mut child = vec![false; n];
    for s in (0..n).rev() {
        if parts[s].nbytes >= SIFT_COMPACT_STRAY_BYTES {
            continue;
        }
        for i in 0..n {
            if parts[i].nbytes >= SIFT_COMPACT_STRAY_BYTES
                && parts[s].key_lo <= parts[i].key_hi
                && parts[i].key_lo <= parts[s].key_hi
            {
                next[s] = first[i];
                first[i] = s;
                child[s] = true;
                break;
            }
        }
    }
    let mut order = Vec::with_capacity(n);
    let mut attached = Vec::with_capacity(n);
    for i in 0..n {
        if child[i] {
            continue;
        }
        order.push(i);
        attached.push(false);
        let mut s = first[i];
        while s != usize::MAX {
            order.push(s);
            attached.push(true);
            s = next[s];
        }
    }
    (order, attached)
}

#[test]
fn order_vac_chunks_matches_quadratic_oracle_and_scales_on_disjoint_parts() {
    let mut seed = 0x51F7_B20A_u32;
    let mut rng = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed
    };
    let parts: Vec<VacPartMeta> = (0..200)
        .map(|age| {
            let lo = rng() % 500;
            let hi = lo + (rng() % 40);
            let nbytes = if rng().is_multiple_of(3) { SIFT_COMPACT_STRAY_BYTES } else { SIFT_COMPACT_STRAY_BYTES / 4 };
            VacPartMeta { age, nbytes, key_lo: bound_u32(lo), key_hi: bound_u32(hi) }
        })
        .collect();
    let got = order_vac_chunks(&parts);
    let want = oracle_order_chunks(&parts);
    assert_eq!((got.order, got.attached), want);

    let (hosts, strays) = (2_000usize, 2_000usize);
    let mut disjoint = Vec::with_capacity(hosts + strays);
    for i in 0..hosts {
        let base = (i as u32) * 4;
        disjoint.push(VacPartMeta {
            age: i,
            nbytes: SIFT_COMPACT_STRAY_BYTES,
            key_lo: bound_u32(base),
            key_hi: bound_u32(base + 1),
        });
    }
    for i in 0..strays {
        let base = (i as u32) * 4 + 2;
        disjoint.push(VacPartMeta {
            age: hosts + i,
            nbytes: SIFT_COMPACT_STRAY_BYTES / 4,
            key_lo: bound_u32(base),
            key_hi: bound_u32(base + 1),
        });
    }
    let out = order_vac_chunks(&disjoint);
    assert_eq!(out.order, (0..hosts + strays).collect::<Vec<_>>());
    assert!(out.attached.iter().all(|&a| !a));
}
