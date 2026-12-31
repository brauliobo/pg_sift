//! The merge of the parts that a VACUUM rewrites, against the same order computed in memory.

use sift_table_am::vac_order::{SIFT_COMPACT_STRAY_BYTES, SIFT_VAC_BOUND_BYTES, VacPartMeta, order_vac_chunks};
use sift_table_am::vac_runs_engine::{
    StrayRangeNode, VacItemMeta, VacRunStream, VacSortKey, VacSpoolHost, vac_runs_finish_engine,
};

const ITEM: usize = 24;

#[derive(Default)]
struct Spool {
    items: Vec<[u8; ITEM]>,
    at: usize,
    open: bool,
}

/// `parts` are in the order of their transaction and generation, which are both the position plus one.
struct Memory {
    parts: Vec<VacPartMeta>,
    spools: Vec<Spool>,
    trees: Vec<Vec<StrayRangeNode>>,
}

fn number(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().unwrap())
}

fn item(part: u64, xid: u64, gen_id: u64) -> [u8; ITEM] {
    let mut item = [0; ITEM];
    item.chunks_exact_mut(8).zip([part, xid, gen_id]).for_each(|(to, value)| to.copy_from_slice(&value.to_le_bytes()));
    item
}

impl Memory {
    fn spool(&mut self, handle: usize) -> &mut Spool {
        let spool = &mut self.spools[handle - 1];
        assert!(spool.open);
        spool
    }

    fn meta(&self, item: &[u8]) -> VacItemMeta {
        let part = &self.parts[number(&item[..8]) as usize];
        let age = part.age as u64 + 1;
        let (xid, gen_id) = (number(&item[8..16]), number(&item[16..24]));
        let key = VacSortKey { xid, gen_id, part_xid: age, part_gen: age, lo: part.key_lo };
        VacItemMeta { nbytes: part.nbytes, key, key_hi: part.key_hi }
    }
}

impl VacSpoolHost for Memory {
    type Err = ();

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
    fn spool_read_item(&mut self, sp: usize, buf: &mut [u8]) -> Result<VacItemMeta, ()> {
        let spool = self.spool(sp);
        buf.copy_from_slice(&spool.items[spool.at]);
        spool.at += 1;
        Ok(self.meta(buf))
    }
    fn spool_write_item(&mut self, sp: usize, buf: &[u8], xid: u64, gen_id: u64) -> Result<(), ()> {
        self.spool(sp).items.push(item(number(&buf[..8]), xid, gen_id));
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
        let item = item(part as u64, age, age);
        let key = host.meta(&item).key;
        runs.append(&mut host, &item, key, age, age).unwrap();
    }
    let large = parts.iter().filter(|part| part.nbytes >= SIFT_COMPACT_STRAY_BYTES).count();
    let spool = vac_runs_finish_engine(&mut host, runs, large > 0 && large < parts.len(), ITEM).unwrap();
    assert_eq!(host.spools.iter().filter(|spool| spool.open).count(), 1);
    let items = &host.spools[spool - 1].items;
    items.iter().map(|item| (number(&item[..8]) as usize, number(&item[16..]) != number(&item[..8]) + 1)).unzip()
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
