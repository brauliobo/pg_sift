//! Pure-Rust grouped `SiftDu64G` engine (open-addressing -> 64 radix buckets)
//! (`src/agg/accumulator.h`).

use core::mem::size_of;

use crate::distinct_u64::{DU64_FIRST_CAP, SiftDuPair, SiftDuStats, du64_pair_hash};

const DU64G_FIRST_GIDS: usize = 64;
const DU64G_BUCKET_BITS: u32 = 6;
const DU64G_BUCKETS: usize = 1 << DU64G_BUCKET_BITS;
const DU64G_BUCKET_FIRST: usize = 256;

#[inline]
fn du_pack_h32(h: u64) -> u32 {
    let top = ((h >> (64 - DU64G_BUCKET_BITS)) as u32) << (32 - DU64G_BUCKET_BITS);
    let low = (h as u32) & ((1u32 << (32 - DU64G_BUCKET_BITS)) - 1);
    top | low
}

#[inline]
fn bucket_idx_h(h: u64) -> usize {
    (h >> (64 - DU64G_BUCKET_BITS)) as usize
}

#[inline]
fn bucket_idx_h32(h32: u32) -> usize {
    (h32 >> (32 - DU64G_BUCKET_BITS)) as usize
}

/// Compact open-addressed in-place dedup of `items` using `slots` as 1-based index table.
pub(crate) fn dedup_pairs_table(items: &mut [SiftDuPair], slots: &mut [u32]) -> (usize, u64) {
    slots.fill(0);
    let mask = slots.len() - 1;
    let mut out = 0usize;
    let mut probes = 0u64;
    for i in 0..items.len() {
        let e = items[i];
        let mut s = (e.h32 as usize) & mask;
        loop {
            probes += 1;
            let idx = slots[s];
            if idx == 0 {
                items[out] = e;
                slots[s] = (out + 1) as u32;
                out += 1;
                break;
            }
            let prev = items[(idx - 1) as usize];
            if prev.gid1 == e.gid1 && prev.val == e.val {
                break;
            }
            s = (s + 1) & mask;
        }
    }
    (out, probes)
}

#[derive(Debug, Default)]
struct DuBucket {
    p: Vec<SiftDuPair>,
    cap: usize,
}

/// Pure-Rust backing state for grouped `SiftDu64G`.
#[derive(Debug)]
pub struct Du64GCore {
    budget: u64,
    radix_cap: u64,
    tab: Vec<SiftDuPair>,
    count: u64,
    bk: Option<Vec<DuBucket>>,
    kept: u64,
    fresh: u64,
    bk_bytes: u64,
    scratch: Vec<u32>,
    gcount: Vec<u64>,
    max_gid: u32,
    recent_gid1: [u32; 4],
    recent_val: [u64; 4],
}

impl Du64GCore {
    pub fn new(budget_bytes: u64, radix_cap: u64) -> Self {
        Self {
            budget: budget_bytes,
            radix_cap,
            tab: vec![SiftDuPair::default(); DU64_FIRST_CAP],
            count: 0,
            bk: None,
            kept: 0,
            fresh: 0,
            bk_bytes: 0,
            scratch: Vec::new(),
            gcount: vec![0u64; DU64G_FIRST_GIDS],
            max_gid: 0,
            recent_gid1: [0u32; 4],
            recent_val: [0u64; 4],
        }
    }

    pub fn set_budget(&mut self, budget_bytes: u64) {
        self.budget = budget_bytes;
    }

    pub fn bytes(&self) -> u64 {
        let base = 128u64 // mirrors C `sizeof(SiftDu64G)`
            + (self.tab.len() as u64) * (size_of::<SiftDuPair>() as u64)
            + self.bk_bytes
            + (self.scratch.len() as u64) * (size_of::<u32>() as u64);
        let gbytes = if self.bk.is_some() {
            (u64::from(self.max_gid) + 1) * (size_of::<u64>() as u64)
        } else {
            (self.gcount.len() as u64) * (size_of::<u64>() as u64)
        };
        base + gbytes
    }

    #[inline]
    fn admit(&self, bytes: u64, stats: Option<&mut SiftDuStats>) -> bool {
        if bytes > self.budget {
            return false;
        }
        if let Some(st) = stats {
            st.peak = st.peak.max(bytes);
        }
        true
    }

    fn gid_room(&mut self, gid: u32, stats: Option<&mut SiftDuStats>) -> bool {
        let g = gid as usize;
        if g < self.gcount.len() {
            return true;
        }
        let target = (self.gcount.len() * 2).max((g + 1).next_power_of_two());
        let extra = (target as u64) * (size_of::<u64>() as u64);
        if !self.admit(self.bytes() + extra, stats) {
            return false;
        }
        self.gcount.resize(target, 0);
        true
    }

    fn pairs_grow(&mut self, stats: Option<&mut SiftDuStats>) -> bool {
        let ocap = self.tab.len();
        let ncap = ocap * 2;
        if !self.admit(
            self.bytes() + (ncap as u64) * (size_of::<SiftDuPair>() as u64),
            stats,
        ) {
            return false;
        }
        let mut next = vec![SiftDuPair::default(); ncap];
        let mask = ncap - 1;
        for &e in &self.tab {
            if e.gid1 == 0 {
                continue;
            }
            let mut j = (du64_pair_hash(e.val, e.gid1 - 1) as usize) & mask;
            while next[j].gid1 != 0 {
                j = (j + 1) & mask;
            }
            next[j] = e;
        }
        self.tab = next;
        true
    }

    fn convert_to_buckets(&mut self, mut stats: Option<&mut SiftDuStats>) -> bool {
        let live = self.bytes();
        let dir_bytes = (DU64G_BUCKETS * 16) as u64;
        if !self.admit(live + dir_bytes, stats.as_deref_mut()) {
            return false;
        }
        let mut counts = [0usize; DU64G_BUCKETS];
        for e in &self.tab {
            if e.gid1 != 0 {
                counts[bucket_idx_h32(e.h32)] += 1;
            }
        }
        let mut caps = [0usize; DU64G_BUCKETS];
        let mut total_bytes = dir_bytes;
        for i in 0..DU64G_BUCKETS {
            if counts[i] > 0 {
                caps[i] = counts[i].max(DU64G_BUCKET_FIRST).next_power_of_two();
                total_bytes += (caps[i] as u64) * (size_of::<SiftDuPair>() as u64);
            }
        }
        if !self.admit(live + total_bytes, stats.as_deref_mut()) {
            return false;
        }
        let mut bks: Vec<DuBucket> = (0..DU64G_BUCKETS)
            .map(|i| DuBucket {
                p: Vec::with_capacity(caps[i]),
                cap: caps[i],
            })
            .collect();
        for &e in &self.tab {
            if e.gid1 == 0 {
                continue;
            }
            bks[bucket_idx_h32(e.h32)].p.push(e);
            self.max_gid = self.max_gid.max(e.gid1 - 1);
        }
        self.bk = Some(bks);
        self.bk_bytes = total_bytes;
        self.kept = self.count;
        if let Some(st) = stats {
            st.converted += 1;
            st.visits += 2 * self.count;
        }
        self.tab = Vec::new();
        self.gcount = Vec::new();
        true
    }

    fn bucket_dedup_idx(
        &mut self,
        bidx: usize,
        is_final: bool,
        window: u64,
        mut stats: Option<&mut SiftDuStats>,
    ) -> bool {
        let len = match &self.bk {
            Some(bks) => bks[bidx].p.len(),
            None => return true,
        };
        if let Some(st) = stats.as_deref_mut() {
            st.visits += len as u64;
        }
        if len <= 1 {
            return true;
        }
        let cap = ((len * 2).max(64)).next_power_of_two() as u64;
        let need_grow = cap > (self.scratch.len() as u64);
        if cap > window
            || (need_grow
                && !self.admit(
                    self.bytes() + cap * (size_of::<u32>() as u64),
                    stats.as_deref_mut(),
                ))
        {
            if !is_final {
                return false;
            }
            if let Some(bks) = self.bk.as_mut() {
                let p = &mut bks[bidx].p;
                let n = p.len() as u64;
                if let Some(st) = stats.as_deref_mut() {
                    st.sorted += 1;
                    let bits = (u32::BITS - (n as u32).leading_zeros()) as u64;
                    st.sort_bound += 4 * n * bits;
                }
                let mut cmps = 0u64;
                sift_host::sort::sort_unstable_by(&mut p[..], &mut |a, b| {
                    cmps += 1;
                    a.gid1.cmp(&b.gid1).then_with(|| a.val.cmp(&b.val))
                });
                if let Some(st) = stats {
                    st.comparisons += cmps;
                }
                p.dedup_by(|a, b| a.gid1 == b.gid1 && a.val == b.val);
            }
            return true;
        }
        if need_grow {
            self.scratch = vec![0u32; cap as usize];
            if is_final && let Some(st) = stats.as_deref_mut() {
                st.allocated = st.allocated.max(cap);
            }
        }
        if is_final && let Some(st) = stats.as_deref_mut() {
            st.used = st.used.max(cap);
        }
        let slots = &mut self.scratch[..cap as usize];
        let mut probes = 0u64;
        if let Some(bks) = self.bk.as_mut() {
            let p = &mut bks[bidx].p;
            let (out, nprobes) = dedup_pairs_table(p, slots);
            probes = nprobes;
            p.truncate(out);
        }
        if let Some(st) = stats {
            st.probes += probes;
        }
        true
    }

    pub(crate) fn reduce_buckets<E>(
        &mut self,
        is_final: bool,
        window: u64,
        mut stats: Option<&mut SiftDuStats>,
        mut on_bucket: impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        if is_final && let Some(st) = stats.as_deref_mut() {
            st.finished += 1;
            st.retained = self.scratch.len() as u64;
        }
        let mut kept = 0u64;
        for i in 0..DU64G_BUCKETS {
            on_bucket()?;
            let bn = self.bk.as_ref().map_or(0, |bks| bks[i].p.len() as u64);
            if is_final && let Some(st) = stats.as_deref_mut() {
                st.buckets += u64::from(bn > 0);
                st.largest = st.largest.max(bn);
            }
            if !self.bucket_dedup_idx(i, is_final, window, stats.as_deref_mut()) {
                return Ok(false);
            }
            kept += self.bk.as_ref().map_or(0, |bks| bks[i].p.len() as u64);
        }
        self.kept = kept;
        self.fresh = 0;
        if is_final && let Some(st) = stats {
            st.emitted += kept;
            st.visits += kept;
        }
        Ok(true)
    }

    fn bucket_put(
        &mut self,
        mut e: SiftDuPair,
        h: u64,
        mut stats: Option<&mut SiftDuStats>,
    ) -> bool {
        let thresh = (self.radix_cap.saturating_mul(2)).max(self.kept);
        if self.fresh >= thresh
            && !self
                .reduce_buckets(false, u64::MAX, stats.as_deref_mut(), || Ok::<(), ()>(()))
                .unwrap_or(false)
        {
            return false;
        }
        let gid = e.gid1 - 1;
        let counters = if gid > self.max_gid {
            u64::from(gid - self.max_gid) * (size_of::<u64>() as u64)
        } else {
            0
        };
        let bidx = bucket_idx_h(h);
        let (blen, bcap) = match &self.bk {
            Some(bks) => (bks[bidx].p.len(), bks[bidx].cap),
            None => return false,
        };
        if blen == bcap {
            let ncap = (bcap * 2).max(DU64G_BUCKET_FIRST);
            if ncap <= u32::MAX as usize
                && self.admit(
                    self.bytes() + counters + (ncap as u64) * (size_of::<SiftDuPair>() as u64),
                    stats.as_deref_mut(),
                )
            {
                if let Some(bks) = self.bk.as_mut() {
                    bks[bidx].p.reserve(ncap - bcap);
                    self.bk_bytes += ((ncap - bcap) as u64) * (size_of::<SiftDuPair>() as u64);
                    bks[bidx].cap = ncap;
                }
            } else if bcap == 0
                || !self.bucket_dedup_idx(bidx, false, u64::MAX, stats.as_deref_mut())
                || self
                    .bk
                    .as_ref()
                    .is_none_or(|bks| bks[bidx].p.len() > bks[bidx].cap - bks[bidx].cap / 4)
            {
                return false;
            }
        }
        if counters > 0 && !self.admit(self.bytes() + counters, stats) {
            return false;
        }
        self.max_gid = self.max_gid.max(gid);
        e.h32 = du_pack_h32(h);
        if let Some(bks) = self.bk.as_mut() {
            bks[bidx].p.push(e);
        }
        self.fresh += 1;
        true
    }

    #[inline]
    pub fn put_one(
        &mut self,
        gid: u32,
        value: u64,
        h: u64,
        mut stats: Option<&mut SiftDuStats>,
    ) -> bool {
        let gid1 = gid + 1;
        let rslot = (gid as usize) & 3;
        if self.recent_gid1[rslot] == gid1 && self.recent_val[rslot] == value {
            if let Some(st) = stats {
                st.accepted += 1;
            }
            return true;
        }
        let accepted = if self.bk.is_some() {
            self.bucket_put(
                SiftDuPair {
                    val: value,
                    gid1,
                    h32: 0,
                },
                h,
                stats.as_deref_mut(),
            )
        } else {
            self.pair_put(gid, value, h, stats.as_deref_mut())
        };
        if accepted {
            self.recent_gid1[rslot] = gid1;
            self.recent_val[rslot] = value;
            if let Some(st) = stats {
                st.accepted += 1;
            }
        }
        accepted
    }

    fn pair_put(
        &mut self,
        gid: u32,
        value: u64,
        h: u64,
        mut stats: Option<&mut SiftDuStats>,
    ) -> bool {
        let tab = self.tab.as_slice();
        let len = tab.len();
        if len == 0 || !len.is_power_of_two() {
            return false;
        }
        let mask = len - 1;
        let gid1 = gid + 1;
        let mut i = (h as usize) & mask;
        loop {
            let e = tab[i];
            if e.gid1 == 0 {
                break;
            }
            if e.gid1 == gid1 && e.val == value {
                return true;
            }
            i = (i + 1) & mask;
        }
        if !self.gid_room(gid, stats.as_deref_mut()) {
            return false;
        }
        if (self.count + 1) * 10 > (self.tab.len() as u64) * 7 {
            if (self.tab.len() as u64) >= self.radix_cap {
                return self.convert_to_buckets(stats.as_deref_mut())
                    && self.bucket_put(
                        SiftDuPair {
                            val: value,
                            gid1: gid + 1,
                            h32: 0,
                        },
                        h,
                        stats,
                    );
            }
            if !self.pairs_grow(stats) {
                return false;
            }
            let mask2 = self.tab.len() - 1;
            i = (h as usize) & mask2;
            while self.tab[i].gid1 != 0 {
                i = (i + 1) & mask2;
            }
        }
        self.tab[i] = SiftDuPair {
            val: value,
            gid1: gid + 1,
            h32: du_pack_h32(h),
        };
        self.count += 1;
        self.gcount[gid as usize] += 1;
        true
    }

    pub fn prepare_groups<E>(
        &mut self,
        final_scratch_limit: u64,
        stats: Option<&mut SiftDuStats>,
        on_bucket: impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        if self.bk.is_none() {
            return Ok(());
        }
        let _ = self.reduce_buckets(true, final_scratch_limit, stats, on_bucket)?;
        let mut counts = vec![0u64; (self.max_gid as usize) + 1];
        if let Some(bks) = &self.bk {
            for b in bks {
                for e in &b.p {
                    counts[(e.gid1 - 1) as usize] += 1;
                }
            }
        }
        self.gcount = counts;
        Ok(())
    }

    pub fn groups_next(&self, cursor: &mut u64) -> Option<(u32, u64)> {
        let mut g = *cursor as usize;
        while g < self.gcount.len() {
            let c = self.gcount[g];
            g += 1;
            if c != 0 {
                *cursor = g as u64;
                return Some(((g - 1) as u32, c));
            }
        }
        *cursor = self.gcount.len() as u64;
        None
    }

    pub fn prepare_pairs<E>(
        &mut self,
        final_scratch_limit: u64,
        stats: Option<&mut SiftDuStats>,
        on_bucket: impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        if self.bk.is_some() {
            let _ = self.reduce_buckets(true, final_scratch_limit, stats, on_bucket)?;
        }
        Ok(())
    }

    pub fn pairs_next(&self, cursor: &mut u64) -> Option<(u32, u64)> {
        if let Some(bks) = &self.bk {
            let mut bi = (*cursor >> 32) as usize;
            let mut ki = (*cursor & 0xFFFF_FFFF) as usize;
            while bi < bks.len() {
                if ki < bks[bi].p.len() {
                    let e = bks[bi].p[ki];
                    ki += 1;
                    *cursor = ((bi as u64) << 32) | (ki as u64);
                    return Some((e.gid1 - 1, e.val));
                }
                bi += 1;
                ki = 0;
            }
            *cursor = (bks.len() as u64) << 32;
            return None;
        }
        let mut idx = *cursor as usize;
        while idx < self.tab.len() {
            let e = self.tab[idx];
            idx += 1;
            if e.gid1 != 0 {
                *cursor = idx as u64;
                return Some((e.gid1 - 1, e.val));
            }
        }
        *cursor = self.tab.len() as u64;
        None
    }
}
