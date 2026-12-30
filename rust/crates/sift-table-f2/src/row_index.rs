use crate::pending_probe::{PD_TID_MASK, PD_TID_SUCC, PD_TID_UPDATED, PendingProbe, Step};
use sift_abi::hash::fmix64;

fn bucket(tid: u64, count: usize) -> usize {
    fmix64(tid & PD_TID_MASK) as usize & (count - 1)
}

pub fn link(heads: &mut [i32], index: i32, tid: Option<u64>) -> i32 {
    tid.map_or(-1, |tid| {
        let slot = bucket(tid, heads.len());
        core::mem::replace(&mut heads[slot], index)
    })
}

#[derive(Debug)]
pub struct RowChains<'a, T> {
    pub heads: &'a [i32],
    pub prev: &'a [i32],
    pub records: &'a [T],
    pub tid: fn(&T) -> u64,
}

impl<T> RowChains<'_, T> {
    pub fn matching(&self, tid: u64) -> impl Iterator<Item = (usize, &T)> {
        let mut index = if self.heads.is_empty() {
            -1
        } else {
            self.heads[bucket(tid, self.heads.len())]
        };
        let key = tid & PD_TID_MASK;
        core::iter::from_fn(move || {
            while index >= 0 {
                let i = index as usize;
                index = self.prev[i];
                let record = &self.records[i];
                if (self.tid)(record) & PD_TID_MASK == key {
                    return Some((i, record));
                }
            }
            None
        })
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Delete {
    pub xmax: u32,
    pub cmax: u32,
    pub successor: Option<u64>,
}

impl Delete {
    pub fn new(tid: u64, xmax: u32, cmax: u32, next: Option<u64>) -> Self {
        let successor = next
            .filter(|t| tid & PD_TID_UPDATED != 0 && t & PD_TID_SUCC != 0)
            .map(|t| t & PD_TID_MASK);
        Self {
            xmax,
            cmax,
            successor,
        }
    }
}

pub fn probe_delete<E>(
    probe: &mut PendingProbe,
    tid: u64,
    mut load: impl FnMut(&mut PendingProbe, u32, usize) -> bool,
    mut accept: impl FnMut(u32, u32) -> Result<bool, E>,
) -> Result<Option<Delete>, E> {
    probe.start(tid);
    loop {
        match probe.step() {
            Step::Found { pair, count } => {
                let rec = pair[0];
                if accept(rec.xmax, rec.cmax)? {
                    let next = pair[..count].get(1).map(|r| r.tid);
                    return Ok(Some(Delete::new(rec.tid, rec.xmax, rec.cmax, next)));
                }
            }
            Step::Load { blk, held } => {
                if !load(probe, blk, usize::from(held)) {
                    return Ok(None);
                }
            }
            Step::Done => return Ok(None),
        }
    }
}
