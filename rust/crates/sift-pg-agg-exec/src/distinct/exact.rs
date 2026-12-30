use crate::abi::agg::CSiftDistinctStats;
use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::c::sift_host_hash_bytes_ext;
use crate::distinct::exports::dist_packed_cmp;
use crate::host::{sift_rs_bsort_begin_raw, sift_rs_bsort_finish, sift_rs_bsort_put_raw};
use crate::par::distinct::CSiftDistCache;
use crate::shared::plan::spill::SIFT_SPILL_MAX_PARTS;
use crate::spill::set::{
    sift_rs_spill_create, sift_rs_spill_drop, sift_rs_spill_drop_part, sift_rs_spill_mem_bytes,
    sift_rs_spill_nparts_of, sift_rs_spill_part_bytes, sift_rs_spill_part_records,
    sift_rs_spill_total_bytes, sift_rs_spill_total_records, spill_flush, spill_put, spill_rewind,
};
use core::mem::size_of;
use core::num::NonZeroU32;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::hash::{SIFT_FIB64, fmix64};
use sift_pg_base::host_result;
pub const DIST_NO_PART: u32 = u32::MAX;
const DIST_MIN_CAP: usize = 256;
pub const DIST_MIN_BUDGET: u64 = 32 * 1024;
pub const DIST_RESET_CAP: usize = 4096;
pub const DIST_PACK_MAX: usize = 254;
const DIST_SORT_EXTRA: u64 = 4 + 8 + 4;
const SIFT_DISTINCT_MAX_LEVEL: u32 = 6;
pub use crate::abi::par::SIFT_DIST_CACHE_SLOTS;
pub use crate::consts::SIFT_DIST_CACHE_BYTES;
use crate::group::abi::CAggSet;
use crate::group::dist::{group_dist_key_hash, group_key_equal};
/// C-ABI mirror of `SiftDistinctStats` (`src/agg/accumulator.h`, size 48).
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
pub fn dist_group_bytes(key: &[u8]) -> usize {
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
pub fn dist_unpack<'a>(input: &'a [u8], scratch: &'a mut [u8; DIST_PACK_MAX]) -> &'a [u8] {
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
#[derive(Copy, Clone, Debug)]
pub struct DistEntry {
    hash: u64,
    slot: u32,
    off: u32,
    len1: NonZeroU32,
}
const _: () = assert!(size_of::<Option<DistEntry>>() == 24);
#[derive(Debug)]
pub struct RsDistinct {
    pub cx: *mut HostMemCtx,
    pub level: u32,
    pub budget: u64,
    pub tab: Vec<Option<DistEntry>>,
    pub nent: u64,
    pub arena: Vec<u8>,
    pub count: Vec<u64>,
    pub spill: *mut crate::spill::set::RsSpillSet,
    pub cache: Vec<CSiftDistCache>,
    pub resident: u32,
    pub by_group: bool,
    pub has_emit: bool,
    pub key_set: *const CAggSet,
    pub value_slots: Vec<u64>,
    pub has_value_visit: bool,
    pub finished: bool,
    pub st: CSiftDistinctFullStats,
    pub pack_tmp: Vec<u8>,
    pub rec_tmp: Vec<u8>,
}
impl Drop for RsDistinct {
    fn drop(&mut self) {
        if !self.spill.is_null() {
            unsafe { sift_rs_spill_drop(self.spill.cast()) };
            self.spill = ptr::null_mut();
        }
    }
}
impl RsDistinct {
    pub fn new(cx: *mut HostMemCtx, level: u32, budget: u64, has_emit: bool) -> Self {
        let _ = size_of::<CSiftDistinctStats>();
        Self {
            cx,
            level,
            budget: budget.max(DIST_MIN_BUDGET),
            tab: Vec::new(),
            nent: 0,
            arena: Vec::new(),
            count: Vec::new(),
            spill: ptr::null_mut(),
            cache: Vec::new(),
            resident: DIST_NO_PART,
            by_group: false,
            has_emit,
            key_set: ptr::null(),
            value_slots: Vec::new(),
            has_value_visit: false,
            finished: false,
            st: CSiftDistinctFullStats::default(),
            pack_tmp: Vec::new(),
            rec_tmp: Vec::new(),
        }
    }
    #[inline]
    fn entry_key(&self, e: &DistEntry) -> &[u8] {
        let off = e.off as usize;
        let len = (e.len1.get() - 1) as usize;
        &self.arena[off..off + len]
    }
    pub fn bytes_used(&self) -> u64 {
        let spill_b = if self.spill.is_null() {
            0
        } else {
            let m = unsafe { sift_rs_spill_mem_bytes(self.spill) };
            let np = u64::from(unsafe { sift_rs_spill_nparts_of(self.spill) });
            m.max(np * 8192 + np.min(4) * 8200)
        };
        (self.tab.len() as u64) * 24
            + (self.arena.capacity() as u64)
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
        if !self.key_set.is_null() {
            prefix = dist_group_bytes(key);
            seed ^= unsafe { group_dist_key_hash(key.as_ptr()) };
        }
        let tail = &key[prefix..];
        let mut h = unsafe { sift_host_hash_bytes_ext(tail.as_ptr(), tail.len(), seed) };
        h ^= (u64::from(slot) + 1).wrapping_mul(SIFT_FIB64);
        h = h.wrapping_mul(0xd6e8_feb8_6659_fd93);
        h ^ (h >> 32)
    }
    fn group_part(&self, key: &[u8]) -> u32 {
        unsafe {
            let h = if !self.key_set.is_null() {
                let g = group_dist_key_hash(key.as_ptr());
                fmix64(g.wrapping_add(u64::from(self.level).wrapping_mul(SIFT_FIB64)))
            } else {
                let gb = dist_group_bytes(key);
                sift_host_hash_bytes_ext(key.as_ptr(), gb, u64::from(self.level))
            };
            let np = sift_rs_spill_nparts_of(self.spill);
            spill_part_of(h, np)
        }
    }
    #[inline]
    fn part_of(&self, h: u64, key: &[u8]) -> u32 {
        if self.by_group {
            self.group_part(key)
        } else {
            let np = unsafe { sift_rs_spill_nparts_of(self.spill) };
            spill_part_of(h, np)
        }
    }
    fn nparts_plan(&self) -> u32 {
        let init = if self.budget <= 64 * 1024 { 2u32 } else { 4u32 };
        let mut n = init;
        for _ in 0..32 {
            if n >= SIFT_SPILL_MAX_PARTS
                || u64::from(n) * 2 * 2 * 8192 > self.budget
                || u64::from(n) * 2 * 8192 + u64::from((n * 2).min(4)) * 8200 > self.budget * 3 / 4
            {
                break;
            }
            n <<= 1;
        }
        n
    }
    fn groups_spread(&self) -> bool {
        let nparts = unsafe { sift_rs_spill_nparts_of(self.spill) };
        let mut keys = [0u64; SIFT_SPILL_MAX_PARTS as usize];
        let mut fullest = 0u64;
        for e in self.tab.iter().flatten() {
            let p = self.group_part(self.entry_key(e)) as usize;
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
    ) -> Result<(), sift_host::SiftError> {
        if self.cache_seen(hash, slot, key) {
            return Ok(());
        }
        if (key.len() as u64) + 4 + DIST_SORT_EXTRA > PG_MAX_ALLOC_SIZE as u64 {
            return Err(sift_host::SiftError::limit(
                "a COUNT(DISTINCT) value is over 1 GB",
                "Count shorter values.",
            )
            .with_detail("A spilled value is written as one record."));
        }
        let n = 4 + key.len();
        self.rec_tmp.clear();
        if n > DIST_PACK_MAX {
            self.rec_tmp.reserve(n + 1);
            self.rec_tmp.push(u8::MAX);
        }
        self.rec_tmp.extend_from_slice(&slot.to_ne_bytes());
        self.rec_tmp.extend_from_slice(key);
        let record = if n > DIST_PACK_MAX {
            &self.rec_tmp
        } else {
            dist_pack(&mut self.pack_tmp, &self.rec_tmp);
            &self.pack_tmp
        };
        unsafe {
            spill_put(
                self.spill.cast(),
                part,
                0,
                record.as_ptr(),
                record.len() as u32,
                &mut false,
            )
        }
    }
    fn evict(&mut self) -> Result<(), sift_host::SiftError> {
        if self.spill.is_null() {
            let np = self.nparts_plan();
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
            let k = self.entry_key(e);
            if self.part_of(e.hash, k) == keep {
                kept += 1;
                kept_bytes += k.len() as u64;
            }
        }
        if kept > 0 && (kept == self.nent || kept_bytes + kept * 48 > self.budget / 2) {
            keep = DIST_NO_PART;
            self.resident = DIST_NO_PART;
        }
        let old_tab = core::mem::take(&mut self.tab);
        let old_arena = core::mem::take(&mut self.arena);
        self.nent = 0;
        let mut survivors: Vec<DistEntry> = Vec::new();
        for e in old_tab.into_iter().flatten() {
            let off = e.off as usize;
            let len = (e.len1.get() - 1) as usize;
            let k = &old_arena[off..off + len];
            let p = self.part_of(e.hash, k);
            if p == keep {
                survivors.push(e);
            } else {
                self.put_spill(p, e.hash, e.slot, k)?;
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
            self.arena = Vec::with_capacity(kept_bytes as usize);
            for mut e in survivors {
                let off = e.off as usize;
                let len = (e.len1.get() - 1) as usize;
                let new_off = self.arena.len() as u32;
                self.arena.extend_from_slice(&old_arena[off..off + len]);
                e.off = new_off;
                let mut i = (e.hash as usize) & (ncap - 1);
                while self.tab[i].is_some() {
                    i = (i + 1) & (ncap - 1);
                }
                self.tab[i] = Some(e);
                self.nent += 1;
            }
        }
        self.note_peak();
        Ok(())
    }
    fn same_key(&self, a: &[u8], b: &[u8]) -> Result<bool, sift_host::SiftError> {
        unsafe { group_key_equal(self.key_set, a, b) }
    }
    pub fn add_key(&mut self, slot: u32, key: &[u8]) -> Result<(), sift_host::SiftError> {
        let h = self.hash_key(slot, key);
        self.st.adds += 1;
        if !self.spill.is_null() {
            let part = self.part_of(h, key);
            if part != self.resident {
                return self.put_spill(part, h, slot, key);
            }
        }
        if !self.tab.is_empty() {
            let mask = self.tab.len() - 1;
            let mut i = (h as usize) & mask;
            while let Some(e) = &self.tab[i] {
                if e.hash == h && e.slot == slot {
                    if self.same_key(self.entry_key(e), key)? {
                        return Ok(());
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
            } + if self.arena.len() + key.len() > self.arena.capacity() {
                (self.arena.capacity().max(key.len()).max(256)) as u64
            } else {
                0
            };
            if self.level < SIFT_DISTINCT_MAX_LEVEL
                && self.nent > 0
                && self.bytes_used() + extra > self.budget
            {
                self.evict()?;
                let part = self.part_of(h, key);
                if part != self.resident {
                    return self.put_spill(part, h, slot, key);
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
        let off = self.arena.len() as u32;
        self.arena.extend_from_slice(key);
        self.tab[i] = Some(DistEntry {
            hash: h,
            slot,
            off,
            len1: NonZeroU32::new((key.len() as u32) + 1).unwrap_or(NonZeroU32::MIN),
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
        Ok(())
    }
    fn emit_in_memory<FG, FV>(
        &mut self,
        on_group: &mut FG,
        on_value: &mut FV,
    ) -> Result<(), sift_host::SiftError>
    where
        FG: FnMut(u32, &[u8], u64) -> Result<(), sift_host::SiftError>,
        FV: FnMut(u32, &[u8]) -> Result<(), sift_host::SiftError>,
    {
        if self.has_emit && self.nent > 0 {
            // (gh, slot, pfx_off, pfx_len, count) referencing self.arena directly.
            let mut gmap: Vec<(u64, u32, usize, usize, u64)> = Vec::new();
            let mut cap = 512usize;
            let mut idx_tab: Vec<usize> = vec![usize::MAX; cap];
            for e in self.tab.iter().flatten() {
                let k = self.entry_key(e);
                let plen = u32::from_ne_bytes([k[0], k[1], k[2], k[3]]) as usize;
                let poff = (e.off as usize) + 4;
                let pfx = &self.arena[poff..poff + plen];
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
                    let item = &gmap[gi];
                    if item.0 == gh
                        && item.1 == e.slot
                        && &self.arena[item.2..item.2 + item.3] == pfx
                    {
                        hit = Some(gi);
                        break;
                    }
                    s = (s + 1) & (cap - 1);
                }
                if let Some(gi) = hit {
                    gmap[gi].4 += 1;
                } else {
                    idx_tab[s] = gmap.len();
                    gmap.push((gh, e.slot, poff, plen, 1));
                }
            }
            for (_, slot, poff, plen, count) in gmap {
                on_group(slot, &self.arena[poff..poff + plen], count)?;
            }
        }
        if self.has_value_visit && !self.value_slots.is_empty() {
            for e in self.tab.iter().flatten() {
                if self.slot_is_valued(e.slot) {
                    on_value(e.slot, self.entry_key(e))?;
                }
            }
        }
        Ok(())
    }
    pub fn group_hash_of(&self, g: &[u8]) -> u64 {
        if !self.key_set.is_null() {
            unsafe { group_dist_key_hash(g.as_ptr()) }
        } else {
            unsafe { sift_host_hash_bytes_ext(g.as_ptr(), g.len(), 0) }
        }
    }
    fn flush_sorted_block<FG>(
        &mut self,
        slot0: u32,
        block_groups: &mut Vec<(Vec<u8>, u64, u64)>,
        on_group: &mut FG,
    ) -> Result<(), sift_host::SiftError>
    where
        FG: FnMut(u32, &[u8], u64) -> Result<(), sift_host::SiftError>,
    {
        for (g_bytes, cnt, _) in block_groups.drain(..) {
            if self.has_emit {
                on_group(slot0, &g_bytes[4..], cnt)?;
            } else {
                let su = slot0 as usize;
                if su >= self.count.len() {
                    self.count
                        .resize((self.count.len() * 2).max(su + 1).max(64), 0);
                }
                self.count[su] += cnt;
            }
        }
        Ok(())
    }
    fn finish_sorted_partition<FG, FV>(
        &mut self,
        p: u32,
        child_budget: u64,
        buf: &mut crate::distinct::exports::SpillReadBuf,
        on_group: &mut FG,
        on_value: &mut FV,
    ) -> Result<(), sift_host::SiftError>
    where
        FG: FnMut(u32, &[u8], u64) -> Result<(), sift_host::SiftError>,
        FV: FnMut(u32, &[u8]) -> Result<(), sift_host::SiftError>,
    {
        unsafe {
            let mut sort_raw = ptr::null_mut();
            host_result!(sift_rs_bsort_begin_raw(
                self.cx.cast(),
                child_budget.max(DIST_MIN_BUDGET),
                -1,
                false,
                true,
                Some(dist_packed_cmp),
                ptr::from_ref(self).cast_mut().cast(),
                &mut sort_raw
            ))?;
            let sort = crate::distinct::exports::BsortGuard(sort_raw);
            loop {
                let rec = match buf.next_rec(self.spill, p)? {
                    Some((_, r)) => r,
                    None => break,
                };
                sift_pg_base::host_result!(sift_rs_bsort_put_raw(
                    sort.0,
                    0,
                    rec.as_ptr(),
                    rec.len() as u32
                ))?;
            }
            sift_rs_spill_drop_part(self.spill.cast(), p);
            host_result!(sift_rs_bsort_finish(sort.0))?;
            let mut scratch = [0u8; DIST_PACK_MAX];
            let mut cur_head: Option<(u32, u64)> = None;
            let mut block_groups: Vec<(Vec<u8>, u64, u64)> = Vec::new();
            let mut run = 0u64;
            let mut prev_val: Vec<u8> = Vec::new();
            let mut val_tmp: Vec<u8> = Vec::new();
            let mut has_val = false;
            loop {
                let raw = match sort.next_raw()? {
                    Some(r) => r,
                    None => break,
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
                        self.flush_sorted_block(slot0, &mut block_groups, on_group)?;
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
                    if self.same_key(&bg.0, g_bytes)? {
                        g_idx = Some(gi);
                        break;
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
                        val_tmp.clear();
                        val_tmp.extend_from_slice(&block_groups[gi].0);
                        val_tmp.extend_from_slice(v_bytes);
                        on_value(slot, &val_tmp)?;
                    }
                }
            }
            if let Some((slot0, _)) = cur_head {
                self.flush_sorted_block(slot0, &mut block_groups, on_group)?;
            }
            self.st.spilled_bytes += sort.spilled_bytes();
            self.st.passes += 1;
            Ok(())
        }
    }
    pub fn finish_all<FG, FV>(
        &mut self,
        on_group: &mut FG,
        on_value: &mut FV,
    ) -> Result<(), sift_host::SiftError>
    where
        FG: FnMut(u32, &[u8], u64) -> Result<(), sift_host::SiftError>,
        FV: FnMut(u32, &[u8]) -> Result<(), sift_host::SiftError>,
    {
        unsafe {
            if self.finished {
                return Ok(());
            }
            self.finished = true;
            self.emit_in_memory(on_group, on_value)?;
            if self.spill.is_null() {
                return Ok(());
            }
            self.tab = Vec::new();
            self.nent = 0;
            self.arena = Vec::new();
            self.cache = Vec::new();
            spill_flush(self.spill.cast())?;
            let nparts = sift_rs_spill_nparts_of(self.spill);
            let total = sift_rs_spill_total_records(self.spill);
            self.st.spilled_records = total;
            self.st.spilled_bytes = sift_rs_spill_total_bytes(self.spill.cast());
            let mut buf = crate::distinct::exports::SpillReadBuf::new();
            let mut scratch = [0u8; DIST_PACK_MAX];
            for p in 0..nparts {
                let records = sift_rs_spill_part_records(self.spill.cast(), p);
                if records == 0 {
                    continue;
                }
                let pbytes = sift_rs_spill_part_bytes(self.spill.cast(), p);
                let open_bufs = u64::from(nparts - p) * 8192;
                let child_budget = if self.budget > open_bufs + DIST_MIN_BUDGET {
                    self.budget - open_bufs
                } else {
                    DIST_MIN_BUDGET
                };
                let part_need = records.saturating_mul(24).saturating_add(pbytes);
                spill_rewind(self.spill.cast(), p)?;
                if self.level >= SIFT_DISTINCT_MAX_LEVEL - 1
                    || part_need > child_budget
                    || (self.by_group && records >= total - total / 4 && pbytes > self.budget)
                {
                    self.finish_sorted_partition(p, child_budget, &mut buf, on_group, on_value)?;
                    continue;
                }
                let mut child =
                    RsDistinct::new(self.cx, self.level + 1, child_budget, self.has_emit);
                child.key_set = self.key_set;
                child.value_slots = self.value_slots.clone();
                child.has_value_visit = self.has_value_visit;
                loop {
                    let raw = match buf.next_rec(self.spill, p)? {
                        Some((_, r)) => r,
                        None => break,
                    };
                    let k = dist_unpack(raw, &mut scratch);
                    let slot = u32::from_ne_bytes([k[0], k[1], k[2], k[3]]);
                    child.add_key(slot, &k[4..])?;
                }
                sift_rs_spill_drop_part(self.spill.cast(), p);
                child.finish_all(on_group, on_value)?;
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
            }
            sift_rs_spill_drop(self.spill.cast());
            self.spill = ptr::null_mut();
            Ok(())
        }
    }
}
