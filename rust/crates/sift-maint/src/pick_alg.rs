//! Pure-Rust maintenance scheduler candidate-picking data structures:
//! deferred-database bloom filter (`CDeferDbs`), claim admission table
//! (`CAdmission`), frontier min-heap (`HeapFrontier`), and open-addressed
//! database/claim lookup helpers (`#![forbid(unsafe_code)]`).

use crate::sched::heaps::frontier_sift_down_by;
use crate::types::{MAINT_DEFER_STARVE_US, MAX_WORKERS};
use sift_shm::{fmix32, fmix64, fold64};

pub const PICK_CLAIM_SLOTS: usize = 4 * MAX_WORKERS;
pub const PICK_DBSTATE_CAP: usize = 1024;
pub const PICK_DB_SLOTS: usize = 2 * PICK_DBSTATE_CAP;
pub const CLAIM_RELATION_BIT: u32 = 0x8000_0000;
pub const CLAIM_HEAVY_BIT: u32 = 0x4000_0000;
pub const CLAIM_INDEX_MASK: u32 = CLAIM_HEAVY_BIT - 1;
pub const PICK_FRONTIER_CAP: usize = 512;
pub const DEFER_DBS_MAX: usize = 64;

/// Exact 352-byte mirror of `SiftMaintDeferDbs` in `src/core/maint/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDeferDbs {
    pub db: [u32; DEFER_DBS_MAX],
    pub n: i32,
    pub overflow: bool,
    pub cold_exhausted: bool,
    pub _pad: [u8; 2],
    pub overflow_probes: u32,
    pub overflow_bloom: [u64; 8],
    pub skip: u32,
    pub _pad2: u32,
    pub ready_by: i64,
}

const _: () = assert!(core::mem::size_of::<CDeferDbs>() == 352);

impl CDeferDbs {
    pub fn has(&self, db: u32) -> bool {
        let count = (self.n.max(0) as usize).min(DEFER_DBS_MAX);
        if self.db[..count].contains(&db) {
            return true;
        }
        if self.cold_exhausted {
            return true;
        }
        if self.overflow {
            let h1 = (fmix32(db) & 511) as usize;
            let h2 = (fmix32(db ^ 0x9e37_79b9) & 511) as usize;
            return ((self.overflow_bloom[h1 >> 6] >> (h1 & 63)) & 1) != 0
                && ((self.overflow_bloom[h2 >> 6] >> (h2 & 63)) & 1) != 0;
        }
        false
    }
}

/// Exact 4112-byte mirror of `SiftMaintAdmission` in `src/core/maint/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAdmission {
    pub claims: [u32; PICK_CLAIM_SLOTS],
    pub mask: u32,
    pub derived_avail: i32,
    pub now: i64,
}

const _: () = assert!(core::mem::size_of::<CAdmission>() == 4112);

#[inline]
pub fn defer_starved(first_due: i64, now: i64) -> bool {
    now.saturating_sub(first_due) >= MAINT_DEFER_STARVE_US
}

#[inline]
pub fn db_index(dbs: &[u32; PICK_DB_SLOTS], db: u32) -> usize {
    let mask = PICK_DB_SLOTS - 1;
    let mut i = (fmix32(db) as usize) & mask;
    while dbs[i] != 0 && dbs[i] != db {
        i = (i + 1) & mask;
    }
    i
}

#[inline]
pub fn claim_hash_start(db: u32, rel: u32, part: u64, flags: u32, mask: usize) -> usize {
    let key = (u64::from(db) << 32) | u64::from(rel);
    (fmix64(fold64(key, part) ^ u64::from(flags)) as usize) & mask
}

#[derive(Debug)]
pub struct HeapFrontierCore<'a> {
    h: &'a [u16],
    len: usize,
    pub overflowed: bool,
    pos: [usize; PICK_FRONTIER_CAP],
}

impl<'a> HeapFrontierCore<'a> {
    pub fn new(h: &'a [u16]) -> Self {
        let mut f = Self {
            h,
            len: 0,
            overflowed: false,
            pos: [0; PICK_FRONTIER_CAP],
        };
        if !h.is_empty() {
            f.pos[0] = 0;
            f.len = 1;
        }
        f
    }

    pub fn push_by(&mut self, hpos: usize, better: impl Fn(u16, u16) -> bool) {
        if hpos >= self.h.len() {
            return;
        }
        if self.len >= PICK_FRONTIER_CAP {
            self.overflowed = true;
            return;
        }
        let mut k = self.len;
        self.len += 1;
        while k > 0 {
            let p = (k - 1) >> 1;
            if !better(self.h[hpos], self.h[self.pos[p]]) {
                break;
            }
            self.pos[k] = self.pos[p];
            k = p;
        }
        self.pos[k] = hpos;
    }

    pub fn pop_by(&mut self, better: impl Fn(u16, u16) -> bool) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        let top = self.pos[0];
        self.len -= 1;
        let last = self.pos[self.len];
        if self.len > 0 {
            let h = self.h;
            frontier_sift_down_by(&mut self.pos, self.len, last, |a, b| better(h[a], h[b]));
        }
        self.push_by((top << 1) + 1, &better);
        self.push_by((top << 1) + 2, &better);
        Some(self.h[top] as usize)
    }
}
