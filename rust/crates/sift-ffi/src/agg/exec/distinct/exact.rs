//! Live C-ABI exports for `src/agg/distinct/distinct.h`, replacing
//! `src/agg/distinct/distinct.c` (999 LOC).
//!
//! Pure Rust exact `COUNT(DISTINCT)` / `SUM(DISTINCT)` / `AVG(DISTINCT)` set (`RsDistinct`)
//! with bounded open-addressing hash table, zero-byte-stripped packed spill records,
//! recursive partition spill, and sort-merge fallback. Zero PG callbacks or `siglongjmp`
//! unwinds ever cross a Rust frame.

use crate::agg::exec::spill::set::{
    sift_rs_spill_create, sift_rs_spill_drop, sift_rs_spill_drop_part, sift_rs_spill_flush,
    sift_rs_spill_mem_bytes, sift_rs_spill_nparts_of, sift_rs_spill_part_bytes,
    sift_rs_spill_part_records, sift_rs_spill_put, sift_rs_spill_rewind, sift_rs_spill_total_bytes,
    sift_rs_spill_total_records,
};
use crate::agg2_planner_ffi::host_spill::SIFT_SPILL_MAX_PARTS;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::hash::SIFT_FIB64;
use sift_abi::hash::fmix64;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::c_host::sift_host_hash_bytes_ext;
use crate::r3_apc_ffi::bsort::{
    CSiftBlockSort, sift_rs_bsort_begin_raw, sift_rs_bsort_finish, sift_rs_bsort_put_raw,
};

use crate::agg::exec::distinct::exports::dist_packed_cmp;
use crate::agg::exec::par::distinct::CSiftDistCache;
use crate::agg::exec::{abi::agg::CSiftDistinctStats, common::set_err};

pub(crate) const DIST_NO_PART: u32 = u32::MAX;
const DIST_MIN_CAP: usize = 256;
pub(crate) const DIST_MIN_BUDGET: u64 = 32 * 1024;
pub(crate) const DIST_RESET_CAP: usize = 4096;
pub(crate) const DIST_PACK_MAX: usize = 254;
const DIST_SORT_EXTRA: u64 = 4 + 8 + 4;
const SIFT_DISTINCT_MAX_LEVEL: u32 = 6;
pub(crate) use crate::agg::exec::abi::par::SIFT_DIST_CACHE_SLOTS;
pub(crate) use crate::agg::exec::consts::SIFT_DIST_CACHE_BYTES;

pub(crate) type GroupHashFn = unsafe extern "C" fn(*const u8) -> u64;
pub(crate) type KeyEqualSafeFn = unsafe extern "C" fn(
    *mut c_void,
    *const u8,
    u32,
    *const u8,
    u32,
    *mut bool,
    *mut SiftErrBuf,
) -> SiftStatus;

/// C-ABI mirror of `SiftDistinctStats` (`src/agg/distinct/distinct.h`, size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDistinctFullStats {
    pub adds: u64,
    pub spilled_records: u64,
    pub spilled_bytes: u64,
    pub passes: u32,
    pub max_level: u32,
    pub peak_bytes: u64,
}

#[inline]
const fn spill_part_of(h: u64, nparts: u32) -> u32 {
    ((h >> 32) as u32) & (nparts - 1)
}

#[inline]
pub(crate) fn dist_group_bytes(key: &[u8]) -> usize {
    if key.len() < 4 {
        return 0;
    }
    4 + u32::from_ne_bytes([key[0], key[1], key[2], key[3]]) as usize
}

fn dist_pack(out: &mut Vec<u8>, input: &[u8]) {
    let n = input.len();
    let m = n.div_ceil(8);
    out.clear();
    out.resize(1 + m, 0);
    out[0] = n as u8;
    for (i, &b) in input.iter().enumerate() {
        if b != 0 {
            out[1 + i / 8] |= 1u8 << (i % 8);
            out.push(b);
        }
    }
}

pub(crate) fn dist_unpack<'a>(input: &'a [u8], scratch: &'a mut [u8; DIST_PACK_MAX]) -> &'a [u8] {
    if input[0] == u8::MAX {
        return &input[1..];
    }
    let n = usize::from(input[0]);
    let mut o = 1 + n.div_ceil(8);
    scratch[..n].fill(0);
    for i in 0..n {
        if (input[1 + i / 8] & (1u8 << (i % 8))) != 0 {
            scratch[i] = input[o];
            o += 1;
        }
    }
    &scratch[..n]
}

#[derive(Clone, Debug)]
pub(crate) struct DistEntry {
    hash: u64,
    slot: u32,
    key: Vec<u8>,
}

/// Emitted group count `(slot, prefix, count)` staged for the C shell.
#[derive(Debug)]
pub(crate) struct GroupEmit {
    pub(crate) slot: u32,
    pub(crate) prefix: Vec<u8>,
    pub(crate) count: u64,
}

/// Emitted distinct value `(slot, key)` staged for `value_visit`.
#[derive(Debug)]
pub(crate) struct ValueEmit {
    pub(crate) slot: u32,
    pub(crate) key: Vec<u8>,
}

/// Pure Rust `SiftDistinct` engine.
#[derive(Debug)]
pub struct RsDistinct {
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) level: u32,
    pub(crate) budget: u64,
    pub(crate) tab: Vec<Option<DistEntry>>,
    pub(crate) nent: u64,
    pub(crate) arena_bytes: u64,
    pub(crate) count: Vec<u64>,
    pub(crate) spill: *mut c_void,
    pub(crate) cache: Vec<CSiftDistCache>,
    pub(crate) resident: u32,
    pub(crate) by_group: bool,
    pub(crate) has_emit: bool,
    pub(crate) group_hash: Option<GroupHashFn>,
    pub(crate) equal_fn: Option<KeyEqualSafeFn>,
    pub(crate) equal_arg: *mut c_void,
    pub(crate) value_slots: Vec<u64>,
    pub(crate) has_value_visit: bool,
    pub(crate) finished: bool,
    pub(crate) st: CSiftDistinctFullStats,
    pub(crate) pack_tmp: Vec<u8>,
    pub(crate) rec_tmp: Vec<u8>,
    pub(crate) group_emits: Vec<GroupEmit>,
    pub(crate) group_pos: usize,
    pub(crate) value_emits: Vec<ValueEmit>,
    pub(crate) value_pos: usize,
}

impl Drop for RsDistinct {
    fn drop(&mut self) {
        if !self.spill.is_null() {
            // SAFETY: closes owned `RsSpillSet`.
            unsafe { sift_rs_spill_drop(self.spill) };
            self.spill = ptr::null_mut();
        }
    }
}

impl RsDistinct {
    pub(crate) fn new(cx: *mut HostMemCtx, level: u32, budget: u64, has_emit: bool) -> Self {
        let _ = size_of::<CSiftDistinctStats>();
        Self {
            cx,
            level,
            budget: budget.max(DIST_MIN_BUDGET),
            tab: Vec::new(),
            nent: 0,
            arena_bytes: 0,
            count: Vec::new(),
            spill: ptr::null_mut(),
            cache: Vec::new(),
            resident: DIST_NO_PART,
            by_group: false,
            has_emit,
            group_hash: None,
            equal_fn: None,
            equal_arg: ptr::null_mut(),
            value_slots: Vec::new(),
            has_value_visit: false,
            finished: false,
            st: CSiftDistinctFullStats::default(),
            pack_tmp: Vec::new(),
            rec_tmp: Vec::new(),
            group_emits: Vec::new(),
            group_pos: 0,
            value_emits: Vec::new(),
            value_pos: 0,
        }
    }

    pub(crate) fn bytes_used(&self) -> u64 {
        let spill_b = if self.spill.is_null() {
            0
        } else {
            // SAFETY: `self.spill` is valid.
            let m = unsafe { sift_rs_spill_mem_bytes(self.spill) };
            // SAFETY: `self.spill` is valid.
            let np = u64::from(unsafe { sift_rs_spill_nparts_of(self.spill) });
            m.max(np * 8192 + np.min(4) * 8200)
        };
        (self.tab.len() as u64) * 24
            + self.arena_bytes
            + (self.count.len() as u64) * 8
            + spill_b
            + if self.cache.is_empty() {
                0
            } else {
                (SIFT_DIST_CACHE_SLOTS * size_of::<CSiftDistCache>()) as u64
            }
            + (self.rec_tmp.capacity() as u64)
    }

    #[inline]
    fn note_peak(&mut self) {
        let b = self.bytes_used();
        if b > self.st.peak_bytes {
            self.st.peak_bytes = b;
        }
    }

    #[inline]
    fn slot_is_valued(&self, slot: u32) -> bool {
        let w = (slot >> 6) as usize;
        w < self.value_slots.len() && ((self.value_slots[w] >> (slot & 63)) & 1) != 0
    }

    fn hash_key(&self, slot: u32, key: &[u8]) -> u64 {
        let mut seed = u64::from(self.level);
        let mut prefix = 0usize;
        if let Some(gh) = self.group_hash {
            prefix = dist_group_bytes(key);
            // SAFETY: `group_hash` is pure read-only hash function.
            seed ^= unsafe { gh(key.as_ptr()) };
        }
        let tail = &key[prefix..];
        // SAFETY: calls PG `hash_bytes_extended`.
        let mut h = unsafe { sift_host_hash_bytes_ext(tail.as_ptr(), tail.len(), seed) };
        h ^= (u64::from(slot) + 1).wrapping_mul(SIFT_FIB64);
        h = h.wrapping_mul(0xd6e8_feb8_6659_fd93);
        h ^ (h >> 32)
    }

    fn group_part(&self, key: &[u8]) -> u32 {
        let h = if let Some(gh) = self.group_hash {
            // SAFETY: pure read-only hash function.
            let g = unsafe { gh(key.as_ptr()) };
            fmix64(g.wrapping_add(u64::from(self.level).wrapping_mul(SIFT_FIB64)))
        } else {
            let gb = dist_group_bytes(key);
            // SAFETY: calls PG `hash_bytes_extended`.
            unsafe { sift_host_hash_bytes_ext(key.as_ptr(), gb, u64::from(self.level)) }
        };
        // SAFETY: `self.spill` is valid.
        let np = unsafe { sift_rs_spill_nparts_of(self.spill) };
        spill_part_of(h, np)
    }

    #[inline]
    fn part_of(&self, h: u64, key: &[u8]) -> u32 {
        if self.by_group {
            self.group_part(key)
        } else {
            // SAFETY: `self.spill` is valid.
            let np = unsafe { sift_rs_spill_nparts_of(self.spill) };
            spill_part_of(h, np)
        }
    }

    fn nparts_plan(&self) -> u32 {
        let mut n = if self.budget <= 64 * 1024 { 2u32 } else { 4u32 };
        while n < SIFT_SPILL_MAX_PARTS
            && u64::from(n) * 2 * 2 * 8192 <= self.budget
            && u64::from(n) * 2 * 8192 + u64::from((n * 2).min(4)) * 8200 <= self.budget * 3 / 4
        {
            n <<= 1;
        }
        n
    }

    fn groups_spread(&self) -> bool {
        // SAFETY: `self.spill` is valid.
        let nparts = unsafe { sift_rs_spill_nparts_of(self.spill) };
        let mut keys = [0u64; SIFT_SPILL_MAX_PARTS as usize];
        let mut fullest = 0u64;
        for e in self.tab.iter().flatten() {
            let p = self.group_part(&e.key) as usize;
            keys[p] += 1;
            fullest = fullest.max(keys[p]);
        }
        fullest.saturating_mul(u64::from(nparts)) < 2 * self.nent
    }

    fn cache_seen(&mut self, hash: u64, slot: u32, key: &[u8]) -> bool {
        if key.len() > SIFT_DIST_CACHE_BYTES || self.cache.is_empty() {
            return false;
        }
        let e = &mut self.cache[(hash as usize) & (SIFT_DIST_CACHE_SLOTS - 1)];
        if e.len1 == (key.len() as u32) + 1
            && e.hash == hash
            && e.tag == slot
            && (key.is_empty() || &e.bytes[..key.len()] == key)
        {
            return true;
        }
        e.hash = hash;
        e.tag = slot;
        e.len1 = (key.len() as u32) + 1;
        if !key.is_empty() {
            e.bytes[..key.len()].copy_from_slice(key);
        }
        false
    }

    fn put_spill(
        &mut self,
        part: u32,
        hash: u64,
        slot: u32,
        key: &[u8],
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        if self.cache_seen(hash, slot, key) {
            return SiftStatus::Ok;
        }
        if (key.len() as u64) + 4 + DIST_SORT_EXTRA > PG_MAX_ALLOC_SIZE as u64 {
            set_err(
                err,
                SiftStatus::ErrLimit,
                "a COUNT(DISTINCT) value is over 1 GB",
            );
            return SiftStatus::ErrLimit;
        }
        let n = 4 + key.len();
        self.rec_tmp.clear();
        let mut _ci = false;
        if n > DIST_PACK_MAX {
            self.rec_tmp.reserve(n + 1);
            self.rec_tmp.push(u8::MAX);
            self.rec_tmp.extend_from_slice(&slot.to_ne_bytes());
            self.rec_tmp.extend_from_slice(key);
            // SAFETY: writes record into `self.spill`.
            unsafe {
                sift_rs_spill_put(
                    self.spill,
                    part,
                    0,
                    self.rec_tmp.as_ptr(),
                    self.rec_tmp.len() as u32,
                    &mut _ci,
                    err,
                )
            }
        } else {
            self.rec_tmp.extend_from_slice(&slot.to_ne_bytes());
            self.rec_tmp.extend_from_slice(key);
            dist_pack(&mut self.pack_tmp, &self.rec_tmp);
            // SAFETY: writes packed record into `self.spill`.
            unsafe {
                sift_rs_spill_put(
                    self.spill,
                    part,
                    0,
                    self.pack_tmp.as_ptr(),
                    self.pack_tmp.len() as u32,
                    &mut _ci,
                    err,
                )
            }
        }
    }

    fn evict(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        if self.spill.is_null() {
            let np = self.nparts_plan();
            // SAFETY: creates Rust-owned `RsSpillSet`.
            self.spill = unsafe { sift_rs_spill_create(self.cx, np) };
            if self.cache.is_empty() {
                self.cache = vec![
                    CSiftDistCache {
                        hash: 0,
                        tag: 0,
                        len1: 0,
                        bytes: [0; SIFT_DIST_CACHE_BYTES],
                    };
                    SIFT_DIST_CACHE_SLOTS
                ];
            }
            self.by_group = self.has_emit && self.groups_spread();
            self.resident = 0;
        } else {
            self.resident = DIST_NO_PART;
        }
        let mut keep = self.resident;
        self.st.max_level = self.st.max_level.max(self.level + 1);

        let mut kept = 0u64;
        let mut kept_bytes = 0u64;
        for e in self.tab.iter().flatten() {
            if self.part_of(e.hash, &e.key) == keep {
                kept += 1;
                kept_bytes += e.key.len() as u64;
            }
        }
        if kept > 0 && (kept == self.nent || kept_bytes + kept * 48 > self.budget / 2) {
            keep = DIST_NO_PART;
            self.resident = DIST_NO_PART;
        }

        let old_tab = core::mem::take(&mut self.tab);
        self.nent = 0;
        self.arena_bytes = 0;
        let mut survivors: Vec<DistEntry> = Vec::new();
        for e in old_tab.into_iter().flatten() {
            let p = self.part_of(e.hash, &e.key);
            if p == keep {
                survivors.push(e);
            } else {
                let st = self.put_spill(p, e.hash, e.slot, &e.key, err);
                if !st.is_ok() {
                    return st;
                }
                if !self.has_emit {
                    self.count[e.slot as usize] -= 1;
                }
            }
        }
        if !survivors.is_empty() {
            let mut ncap = DIST_MIN_CAP;
            let n_surv = survivors.len() as u64;
            while (ncap as u64) * 7 < n_surv * 10 + 10 {
                ncap <<= 1;
            }
            self.tab = vec![None; ncap];
            for e in survivors {
                self.arena_bytes += e.key.len() as u64;
                let mut i = (e.hash as usize) & (ncap - 1);
                while self.tab[i].is_some() {
                    i = (i + 1) & (ncap - 1);
                }
                self.tab[i] = Some(e);
                self.nent += 1;
            }
        }
        self.note_peak();
        SiftStatus::Ok
    }

    fn same_key(&self, a: &[u8], b: &[u8], err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
        crate::agg::exec::distinct::exports::key_equal_with(
            self.equal_fn,
            self.equal_arg,
            a,
            b,
            err,
        )
    }

    pub(crate) fn add_key(&mut self, slot: u32, key: &[u8], err: *mut SiftErrBuf) -> SiftStatus {
        let h = self.hash_key(slot, key);
        self.st.adds += 1;
        if !self.spill.is_null() {
            let part = self.part_of(h, key);
            if part != self.resident {
                return self.put_spill(part, h, slot, key, err);
            }
        }
        if !self.tab.is_empty() {
            let mask = self.tab.len() - 1;
            let mut i = (h as usize) & mask;
            while let Some(e) = &self.tab[i] {
                if e.hash == h && e.slot == slot {
                    match self.same_key(&e.key, key, err) {
                        Ok(true) => return SiftStatus::Ok,
                        Ok(false) => {}
                        Err(st) => return st,
                    }
                }
                i = (i + 1) & mask;
            }
        }
        loop {
            let grow = self.tab.is_empty() || (self.nent + 1) * 10 > (self.tab.len() as u64) * 7;
            let extra = if grow {
                ((self.tab.len() * 2).max(DIST_MIN_CAP) as u64) * 24
            } else {
                0
            } + (key.len() as u64);
            if self.level < SIFT_DISTINCT_MAX_LEVEL
                && self.nent > 0
                && self.bytes_used() + extra > self.budget
            {
                let st = self.evict(err);
                if !st.is_ok() {
                    return st;
                }
                let part = self.part_of(h, key);
                if part != self.resident {
                    return self.put_spill(part, h, slot, key, err);
                }
                continue;
            }
            if grow {
                let ncap = (self.tab.len() * 2).max(DIST_MIN_CAP);
                let old = core::mem::replace(&mut self.tab, vec![None; ncap]);
                for e in old.into_iter().flatten() {
                    let mut i = (e.hash as usize) & (ncap - 1);
                    while self.tab[i].is_some() {
                        i = (i + 1) & (ncap - 1);
                    }
                    self.tab[i] = Some(e);
                }
            }
            break;
        }
        let mask = self.tab.len() - 1;
        let mut i = (h as usize) & mask;
        while self.tab[i].is_some() {
            i = (i + 1) & mask;
        }
        self.arena_bytes += key.len() as u64;
        self.tab[i] = Some(DistEntry {
            hash: h,
            slot,
            key: key.to_vec(),
        });
        self.nent += 1;
        self.note_peak();
        if !self.has_emit {
            let su = slot as usize;
            if su >= self.count.len() {
                self.count
                    .resize((self.count.len() * 2).max(su + 1).max(64), 0);
            }
            self.count[su] += 1;
        }
        SiftStatus::Ok
    }

    fn emit_in_memory(&mut self) {
        if self.has_emit {
            let mut gmap: Vec<(u64, u32, Vec<u8>, u64)> = Vec::new();
            let mut cap = 512usize;
            let mut idx_tab: Vec<usize> = vec![usize::MAX; cap];
            for e in self.tab.iter().flatten() {
                let plen = u32::from_ne_bytes([e.key[0], e.key[1], e.key[2], e.key[3]]) as usize;
                let pfx = &e.key[4..4 + plen];
                // SAFETY: hashes prefix.
                let gh = unsafe { sift_host_hash_bytes_ext(pfx.as_ptr(), plen, u64::from(e.slot)) };
                if (gmap.len() + 1) * 10 > cap * 7 {
                    cap *= 2;
                    idx_tab = vec![usize::MAX; cap];
                    for (gi, item) in gmap.iter().enumerate() {
                        let mut s = (item.0 as usize) & (cap - 1);
                        while idx_tab[s] != usize::MAX {
                            s = (s + 1) & (cap - 1);
                        }
                        idx_tab[s] = gi;
                    }
                }
                let mut s = (gh as usize) & (cap - 1);
                let mut hit = None;
                while idx_tab[s] != usize::MAX {
                    let gi = idx_tab[s];
                    if gmap[gi].0 == gh && gmap[gi].1 == e.slot && gmap[gi].2.as_slice() == pfx {
                        hit = Some(gi);
                        break;
                    }
                    s = (s + 1) & (cap - 1);
                }
                if let Some(gi) = hit {
                    gmap[gi].3 += 1;
                } else {
                    idx_tab[s] = gmap.len();
                    gmap.push((gh, e.slot, pfx.to_vec(), 1));
                }
            }
            for (_, slot, prefix, count) in gmap {
                self.group_emits.push(GroupEmit {
                    slot,
                    prefix,
                    count,
                });
            }
        }
        if self.has_value_visit && !self.value_slots.is_empty() {
            for e in self.tab.iter().flatten() {
                if self.slot_is_valued(e.slot) {
                    self.value_emits.push(ValueEmit {
                        slot: e.slot,
                        key: e.key.clone(),
                    });
                }
            }
        }
    }

    pub(crate) fn group_hash_of(&self, g: &[u8]) -> u64 {
        if let Some(ghf) = self.group_hash {
            // SAFETY: pure read-only group hash.
            unsafe { ghf(g.as_ptr()) }
        } else {
            // SAFETY: calls PG `hash_bytes_extended`.
            unsafe { sift_host_hash_bytes_ext(g.as_ptr(), g.len(), 0) }
        }
    }

    fn flush_sorted_block(&mut self, slot0: u32, block_groups: &mut Vec<(Vec<u8>, u64, u64)>) {
        for (g_bytes, cnt, _) in block_groups.drain(..) {
            if self.has_emit {
                self.group_emits.push(GroupEmit {
                    slot: slot0,
                    prefix: g_bytes[4..].to_vec(),
                    count: cnt,
                });
            } else {
                let su = slot0 as usize;
                if su >= self.count.len() {
                    self.count
                        .resize((self.count.len() * 2).max(su + 1).max(64), 0);
                }
                self.count[su] += cnt;
            }
        }
    }

    fn finish_sorted_partition(
        &mut self,
        p: u32,
        child_budget: u64,
        buf: &mut crate::agg::exec::distinct::exports::SpillReadBuf,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        let mut sort_raw: *mut CSiftBlockSort = ptr::null_mut();
        // SAFETY: initializes bounded external sort over `self.cx`.
        let st = unsafe {
            sift_rs_bsort_begin_raw(
                self.cx.cast(),
                child_budget.max(DIST_MIN_BUDGET),
                -1,
                false,
                true,
                Some(dist_packed_cmp),
                ptr::from_ref(self).cast_mut().cast(),
                &mut sort_raw,
                err,
            )
        };
        if !st.is_ok() {
            return st;
        }
        let sort = crate::agg::exec::distinct::exports::BsortGuard(sort_raw);
        loop {
            // SAFETY: reads next spilled record from `p`.
            let rec = match unsafe { buf.next_rec(self.spill, p, err) } {
                Ok(Some((_, r))) => r,
                Ok(None) => break,
                Err(st) => return st,
            };
            // SAFETY: feeds packed record to bounded external sort.
            let st =
                unsafe { sift_rs_bsort_put_raw(sort.0, 0, rec.as_ptr(), rec.len() as u32, err) };
            if !st.is_ok() {
                return st;
            }
        }
        // SAFETY: drops partition `p`.
        unsafe { sift_rs_spill_drop_part(self.spill, p) };
        // SAFETY: finalizes external sort runs for reading.
        let st = unsafe { sift_rs_bsort_finish(sort.0, err) };
        if !st.is_ok() {
            return st;
        }
        let mut scratch = [0u8; DIST_PACK_MAX];
        let mut cur_head: Option<(u32, u64)> = None;
        let mut block_groups: Vec<(Vec<u8>, u64, u64)> = Vec::new();
        let mut run = 0u64;
        let mut prev_val: Vec<u8> = Vec::new();
        let mut has_val = false;
        loop {
            // SAFETY: streams next sorted record from `sort`.
            let raw = match unsafe { sort.next_raw(err) } {
                Ok(Some(r)) => r,
                Ok(None) => break,
                Err(st) => return st,
            };
            let k = dist_unpack(raw, &mut scratch);
            let slot = u32::from_ne_bytes([k[0], k[1], k[2], k[3]]);
            let body = &k[4..];
            let glen = if self.has_emit {
                dist_group_bytes(body)
            } else {
                0
            };
            let g_bytes = &body[..glen];
            let v_bytes = &body[glen..];
            let gh = self.group_hash_of(g_bytes);
            if cur_head != Some((slot, gh)) {
                if let Some((slot0, _)) = cur_head {
                    self.flush_sorted_block(slot0, &mut block_groups);
                }
                cur_head = Some((slot, gh));
                has_val = false;
            }
            if !has_val || prev_val.as_slice() != v_bytes {
                run += 1;
                prev_val.clear();
                prev_val.extend_from_slice(v_bytes);
                has_val = true;
            }
            let mut g_idx = None;
            for (gi, bg) in block_groups.iter().enumerate() {
                match self.same_key(&bg.0, g_bytes, err) {
                    Ok(true) => {
                        g_idx = Some(gi);
                        break;
                    }
                    Ok(false) => {}
                    Err(st) => return st,
                }
            }
            let gi = match g_idx {
                Some(idx) => idx,
                None => {
                    block_groups.push((g_bytes.to_vec(), 0, 0));
                    block_groups.len() - 1
                }
            };
            if block_groups[gi].2 != run {
                block_groups[gi].2 = run;
                block_groups[gi].1 += 1;
                if self.has_value_visit && self.slot_is_valued(slot) {
                    let mut full = Vec::with_capacity(block_groups[gi].0.len() + v_bytes.len());
                    full.extend_from_slice(&block_groups[gi].0);
                    full.extend_from_slice(v_bytes);
                    self.value_emits.push(ValueEmit { slot, key: full });
                }
            }
        }
        if let Some((slot0, _)) = cur_head {
            self.flush_sorted_block(slot0, &mut block_groups);
        }
        // SAFETY: reads sort spill bytes from active `sort`.
        self.st.spilled_bytes += unsafe { sort.spilled_bytes() };
        self.st.passes += 1;
        SiftStatus::Ok
    }

    pub(crate) fn finish_all(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        if self.finished {
            return SiftStatus::Ok;
        }
        self.finished = true;
        self.emit_in_memory();
        if self.spill.is_null() {
            return SiftStatus::Ok;
        }
        self.tab = Vec::new();
        self.nent = 0;
        self.arena_bytes = 0;
        self.cache = Vec::new();
        // SAFETY: flushes spill staging buffers.
        let st = unsafe { sift_rs_spill_flush(self.spill, err) };
        if !st.is_ok() {
            return st;
        }
        // SAFETY: reads totals from `self.spill`.
        let nparts = unsafe { sift_rs_spill_nparts_of(self.spill) };
        // SAFETY: reads total spilled records.
        let total = unsafe { sift_rs_spill_total_records(self.spill) };
        self.st.spilled_records = total;
        // SAFETY: reads total spilled bytes.
        self.st.spilled_bytes = unsafe { sift_rs_spill_total_bytes(self.spill) };

        let mut buf = crate::agg::exec::distinct::exports::SpillReadBuf::new();
        let mut scratch = [0u8; DIST_PACK_MAX];

        for p in 0..nparts {
            // SAFETY: reads partition record and byte counts.
            let records = unsafe { sift_rs_spill_part_records(self.spill, p) };
            if records == 0 {
                continue;
            }
            // SAFETY: reads partition bytes.
            let pbytes = unsafe { sift_rs_spill_part_bytes(self.spill, p) };
            let open_bufs = u64::from(nparts - p) * 8192;
            let child_budget = if self.budget > open_bufs + DIST_MIN_BUDGET {
                self.budget - open_bufs
            } else {
                DIST_MIN_BUDGET
            };
            let part_need = records.saturating_mul(24).saturating_add(pbytes);
            // SAFETY: rewinds partition `p`.
            let st = unsafe { sift_rs_spill_rewind(self.spill, p, err) };
            if !st.is_ok() {
                return st;
            }
            if self.level >= SIFT_DISTINCT_MAX_LEVEL - 1
                || part_need > child_budget
                || (self.by_group && records >= total - total / 4 && pbytes > self.budget)
            {
                let st = self.finish_sorted_partition(p, child_budget, &mut buf, err);
                if !st.is_ok() {
                    return st;
                }
                continue;
            }
            let mut child = RsDistinct::new(self.cx, self.level + 1, child_budget, self.has_emit);
            child.group_hash = self.group_hash;
            child.equal_fn = self.equal_fn;
            child.equal_arg = self.equal_arg;
            child.value_slots = self.value_slots.clone();
            child.has_value_visit = self.has_value_visit;
            loop {
                // SAFETY: reads next record from `p`.
                let raw = match unsafe { buf.next_rec(self.spill, p, err) } {
                    Ok(Some((_, r))) => r,
                    Ok(None) => break,
                    Err(st) => return st,
                };
                let k = dist_unpack(raw, &mut scratch);
                let slot = u32::from_ne_bytes([k[0], k[1], k[2], k[3]]);
                let st = child.add_key(slot, &k[4..], err);
                if !st.is_ok() {
                    return st;
                }
            }
            // SAFETY: drops partition `p`.
            unsafe { sift_rs_spill_drop_part(self.spill, p) };
            let st = child.finish_all(err);
            if !st.is_ok() {
                return st;
            }
            // Merge child counts, stats, and staged emits.
            for (s, &c_val) in child.count.iter().enumerate() {
                if c_val == 0 {
                    continue;
                }
                if s >= self.count.len() {
                    self.count
                        .resize((self.count.len() * 2).max(s + 1).max(64), 0);
                }
                self.count[s] += c_val;
            }
            self.st.passes += child.st.passes + 1;
            self.st.max_level = self.st.max_level.max(child.st.max_level);
            self.st.spilled_records += child.st.spilled_records;
            self.st.spilled_bytes += child.st.spilled_bytes;
            self.st.peak_bytes = self.st.peak_bytes.max(child.st.peak_bytes);
            self.group_emits.append(&mut child.group_emits);
            self.value_emits.append(&mut child.value_emits);
        }

        // SAFETY: drops `self.spill`.
        unsafe { sift_rs_spill_drop(self.spill) };
        self.spill = ptr::null_mut();
        SiftStatus::Ok
    }
}
