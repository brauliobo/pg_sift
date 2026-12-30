use crate::abi_types_core::SiftEntRoutePartRecC;
use core::cmp::Reverse;
use std::collections::{BinaryHeap, binary_heap::PeekMut};

pub trait RouteSource {
    type Error;
    fn rewind(&mut self);
    fn read(&mut self) -> Result<Option<SiftEntRoutePartRecC>, Self::Error>;
}

type Head = Reverse<(i64, i64, u64, usize)>;

#[derive(Debug)]
pub struct RouteMerge<S> {
    sources: Vec<S>,
    heap: BinaryHeap<Head>,
}

impl<S: RouteSource> RouteMerge<S> {
    pub fn new(sources: Vec<S>) -> Result<Self, S::Error> {
        let mut merge = Self {
            heap: BinaryHeap::with_capacity(sources.len()),
            sources,
        };
        merge.rewind()?;
        Ok(merge)
    }

    pub fn rewind(&mut self) -> Result<(), S::Error> {
        self.heap.clear();
        for index in 0..self.sources.len() {
            self.sources[index].rewind();
            if let Some(rec) = self.sources[index].read()? {
                self.heap
                    .push(Reverse((rec.entity_id, rec.home, rec.part_gen, index)));
            }
        }
        Ok(())
    }

    pub fn read(&mut self) -> Result<Option<SiftEntRoutePartRecC>, S::Error> {
        let Some(&Reverse((entity_id, home, part_gen, _))) = self.heap.peek() else {
            return Ok(None);
        };
        while let Some(mut head) = self.heap.peek_mut() {
            let Reverse((id, h, g, index)) = *head;
            if (id, h, g) != (entity_id, home, part_gen) {
                break;
            }
            if let Some(rec) = self.sources[index].read()? {
                *head = Reverse((rec.entity_id, rec.home, rec.part_gen, index));
            } else {
                PeekMut::pop(head);
            }
        }
        Ok(Some(SiftEntRoutePartRecC {
            entity_id,
            home,
            part_gen,
        }))
    }
}

#[derive(Debug, Default)]
pub struct RouteStats {
    keys: U64Set,
    gens: U64Set,
    last: Option<(i64, i64)>,
    homes: u64,
    pub entities: u64,
    pub words: u64,
    pub entries: u64,
}

impl RouteStats {
    pub fn add(&mut self, rec: SiftEntRoutePartRecC) {
        self.entries += 1;
        self.gens.add(rec.part_gen);
        if self.last == Some((rec.entity_id, rec.home)) {
            return;
        }
        if self.last.map(|(id, _)| id) != Some(rec.entity_id) {
            self.entities += 1;
            self.homes = 0;
        }
        self.homes += 1;
        self.words += match self.homes {
            1 => 0,
            2 => 3,
            _ => 1,
        };
        self.last = Some((rec.entity_id, rec.home));
        self.keys.add(rec.home as u64);
    }

    pub fn key_count(&self) -> usize {
        self.keys.vals.len()
    }

    pub fn dictionaries(self) -> (Vec<i64>, Vec<u64>) {
        let mut keys: Vec<_> = self.keys.vals.into_iter().map(|v| v as i64).collect();
        let mut gens = self.gens.vals;
        keys.sort_unstable();
        gens.sort_unstable();
        (keys, gens)
    }
}

#[derive(Debug, Default)]
struct U64Set {
    vals: Vec<u64>,
    slots: Vec<u32>,
}
impl U64Set {
    #[inline]
    fn hash(mut v: u64) -> u32 {
        v ^= v >> 33;
        v = v.wrapping_mul(0xff51_afd7_ed55_8ccd);
        v ^= v >> 33;
        v as u32
    }
    fn grow_ht(&mut self, nslots: usize) {
        self.slots = vec![0u32; nslots];
        let mask = nslots - 1;
        for (i, &val) in self.vals.iter().enumerate() {
            let mut h = (Self::hash(val) as usize) & mask;
            while self.slots[h] != 0 {
                h = (h + 1) & mask;
            }
            self.slots[h] = (i + 1) as u32;
        }
    }
    fn add(&mut self, v: u64) {
        if self.slots.is_empty() {
            self.grow_ht(64);
        } else if self.vals.len() * 2 >= self.slots.len() {
            self.grow_ht(self.slots.len() * 2);
        }
        let mask = self.slots.len() - 1;
        let mut h = (Self::hash(v) as usize) & mask;
        while self.slots[h] != 0 {
            if self.vals[(self.slots[h] - 1) as usize] == v {
                return;
            }
            h = (h + 1) & mask;
        }
        self.vals.push(v);
        self.slots[h] = self.vals.len() as u32;
    }
}
