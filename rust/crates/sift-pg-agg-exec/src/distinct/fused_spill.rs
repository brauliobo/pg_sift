use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::distinct::group_keys::GroupKeys;
use crate::distinct::sorted::SortedRecords;
use crate::shared::exec::CSiftAggBudget;
use crate::shared::plan::spill::SIFT_SPILL_MAX_PARTS;
use crate::spill::set::SpillPartitions;
use core::mem::size_of;
use core::ptr::NonNull;
use sift_abi::hash::fmix64;
use sift_agg_exec::distinct_pack::dist_group_bytes;
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
const FS_MIN_BUDGET: u64 = 32 * 1024;
const SIFT_AMEM_SPILL: usize = 5;
const FS_REC_HDR: usize = 16;
#[inline]
fn fs_nparts(budget: u64) -> u32 {
    let mut n = if budget <= 64 * 1024 { 2u32 } else { 4u32 };
    for _ in 0..32 {
        if n >= SIFT_SPILL_MAX_PARTS || (u64::from(n) * 2 * 8192 + u64::from((n * 2).min(4)) * 8200) * 2 > budget {
            break;
        }
        n <<= 1;
    }
    n
}
#[inline]
const fn spill_part_of(hash: u64, nparts: u32) -> u32 {
    ((hash >> 32) as u32) & (nparts - 1)
}
#[inline]
fn read_u64_ne(b: &[u8]) -> u64 {
    u64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}
#[inline]
fn read_u64_be(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}
#[derive(Clone, Debug)]
struct MergeRec {
    hash: u64,
    val: u64,
    mask: u64,
    gkey: Vec<u8>,
}
#[derive(Debug)]
struct PendingEmit {
    gkey: Vec<u8>,
    mask: u64,
}
/// What the spill did so far.
#[derive(Copy, Clone, Debug, Default)]
pub struct FusedSpillStats {
    pub records: u64,
    pub bytes: u64,
    pub passes: u64,
    pub peak_bytes: u64,
}
#[derive(Debug)]
pub struct RsFusedSpill {
    cx: McxtRef<'static>,
    spill: Option<SpillPartitions>,
    exec_budget: Option<NonNull<CSiftAggBudget>>,
    reserved: u64,
    keys: GroupKeys,
    scratch: Vec<u8>,
    stats: FusedSpillStats,
    finished: bool,
    emits: Vec<PendingEmit>,
    emit_pos: usize,
}
impl Drop for RsFusedSpill {
    fn drop(&mut self) {
        self.reserve(0);
    }
}
impl RsFusedSpill {
    /// Merges the masks of equal pairs of a group and a value within `budget` bytes.
    ///
    /// # Safety
    /// `exec_budget` is null, or it outlives the result and nothing borrows it during a call.
    pub unsafe fn new(
        cx: McxtRef<'static>,
        keys: GroupKeys,
        budget: u64,
        exec_budget: *mut CSiftAggBudget,
    ) -> Result<Self, SiftError> {
        let mut new = Self {
            cx,
            spill: Some(SpillPartitions::new(fs_nparts(budget.max(FS_MIN_BUDGET)))?),
            exec_budget: NonNull::new(exec_budget),
            reserved: 0,
            keys,
            scratch: Vec::new(),
            stats: FusedSpillStats::default(),
            finished: false,
            emits: Vec::new(),
            emit_pos: 0,
        };
        new.sync_budget(0);
        Ok(new)
    }
    #[inline]
    fn mem_bytes(&self) -> u64 {
        let spill_b = self.spill.as_ref().map_or(0, SpillPartitions::memory);
        (size_of::<Self>() as u64) + spill_b + (self.scratch.capacity() as u64)
    }
    fn sync_budget(&mut self, extra: u64) {
        let mem = self.mem_bytes() + extra;
        self.stats.peak_bytes = self.stats.peak_bytes.max(mem);
        self.reserve(mem);
    }
    fn reserve(&mut self, mem: u64) {
        let Some(mut budget) = self.exec_budget else { return };
        // SAFETY: `new` was promised that the budget is there and that nothing borrows it now.
        let b = unsafe { budget.as_mut() };
        if mem > self.reserved {
            let add = mem - self.reserved;
            b.comp_cur[SIFT_AMEM_SPILL] = b.comp_cur[SIFT_AMEM_SPILL].wrapping_add(add);
            b.reserved = b.reserved.wrapping_add(add);
            b.comp_peak[SIFT_AMEM_SPILL] = b.comp_peak[SIFT_AMEM_SPILL].max(b.comp_cur[SIFT_AMEM_SPILL]);
            b.peak_total = b.peak_total.max(b.reserved);
        } else {
            let sub = self.reserved - mem;
            b.comp_cur[SIFT_AMEM_SPILL] = b.comp_cur[SIFT_AMEM_SPILL].saturating_sub(sub);
            b.reserved = b.reserved.saturating_sub(sub);
        }
        self.reserved = mem;
    }
    #[inline]
    fn group_hash_of(&self, gkey: &[u8]) -> u64 {
        if gkey.is_empty() { 0 } else { self.keys.hash(gkey) }
    }
    #[inline]
    fn pair_hash(&self, gkey: &[u8], val: u64) -> u64 {
        let h = self.group_hash_of(gkey) ^ fmix64(val ^ 0x9e37_79b9_7f4a_7c15);
        fmix64(h)
    }
    fn gkey_equal(&self, a: &[u8], b: &[u8]) -> Result<bool, SiftError> {
        // SAFETY: the callers of `put` promise it for each key.
        unsafe { self.keys.equal(a, b) }
    }
    /// Adds the aggregates of `mask` to the pair of a group and a value.
    ///
    /// # Safety
    /// Unless the groups are bytes, the set of groups wrote `gkey`.
    pub unsafe fn put(&mut self, gkey: &[u8], val: u64, mask: u64) -> Result<(), SiftError> {
        if mask == 0 {
            return Ok(());
        }
        let h = self.pair_hash(gkey, val);
        let spill =
            self.spill.as_mut().ok_or_else(|| SiftError::invariant("distinct: a row after the last partition"))?;
        self.scratch.clear();
        self.scratch.reserve((FS_REC_HDR + gkey.len()).max(256));
        self.scratch.extend_from_slice(&val.to_ne_bytes());
        self.scratch.extend_from_slice(&mask.to_ne_bytes());
        self.scratch.extend_from_slice(gkey);
        spill.put(spill_part_of(h, spill.nparts()), h, &self.scratch)?;
        self.sync_budget(0);
        Ok(())
    }
    /// Merges a partition for `next_emit`. The first one also sets the number of partitions.
    pub fn finish_part(&mut self, part: u32, budget: u64, nparts_out: &mut u32) -> Result<(), SiftError> {
        self.emits.clear();
        self.emit_pos = 0;
        if part == 0 {
            if self.finished {
                *nparts_out = 0;
                return Ok(());
            }
            self.finished = true;
            if let Some(spill) = &mut self.spill {
                spill.flush()?;
                *nparts_out = spill.nparts();
                self.stats.records = spill.total_records();
                self.stats.bytes = spill.total_bytes();
            }
            self.sync_budget(0);
        }
        let Some(mut spill) = self.spill.take() else { return Ok(()) };
        let nparts = spill.nparts();
        if part >= nparts {
            drop(spill);
            self.sync_budget(0);
            return Ok(());
        }
        if spill.records(part) == 0 {
            self.spill = Some(spill);
            return Ok(());
        }
        let open_bufs = u64::from(nparts - part) * 8192;
        let room = if budget > open_bufs + FS_MIN_BUDGET { budget - open_bufs } else { FS_MIN_BUDGET };
        let lim = room.min(PG_MAX_ALLOC_SIZE as u64);
        spill.read(part)?;
        let mut cap = 256usize;
        let mut tab: Vec<Option<MergeRec>> = vec![None; cap];
        let mut nent = 0usize;
        let mut arena_bytes = 0u64;
        let mut overflow = false;
        while let Some((tag, rec)) = spill.next()? {
            let val = read_u64_ne(&rec[0..8]);
            let mask = read_u64_ne(&rec[8..16]);
            let gkey = &rec[FS_REC_HDR..];
            let mut slot = (tag as usize) & (cap - 1);
            let mut merged = false;
            while let Some(existing) = &mut tab[slot] {
                if existing.hash == tag && existing.val == val {
                    if self.gkey_equal(&existing.gkey, gkey)? {
                        existing.mask |= mask;
                        merged = true;
                        break;
                    }
                }
                slot = (slot + 1) & (cap - 1);
            }
            if merged {
                continue;
            }
            if (nent + 1) * 10 > cap * 7 {
                let ncap = cap * 2;
                let next_bytes = (ncap as u64) * 40 + arena_bytes;
                if next_bytes > lim {
                    overflow = true;
                    break;
                }
                let mut ntab: Vec<Option<MergeRec>> = vec![None; ncap];
                for item in tab.into_iter().flatten() {
                    let mut j = (item.hash as usize) & (ncap - 1);
                    while ntab[j].is_some() {
                        j = (j + 1) & (ncap - 1);
                    }
                    ntab[j] = Some(item);
                }
                tab = ntab;
                cap = ncap;
                slot = (tag as usize) & (cap - 1);
                while tab[slot].is_some() {
                    slot = (slot + 1) & (cap - 1);
                }
            }
            if (cap as u64) * 40 + arena_bytes + (gkey.len() as u64) > lim && nent > 0 {
                overflow = true;
                break;
            }
            arena_bytes += gkey.len() as u64;
            tab[slot] = Some(MergeRec { hash: tag, val, mask, gkey: gkey.to_vec() });
            nent += 1;
        }
        if !overflow {
            self.sync_budget(spill.memory() + (cap as u64) * 40 + arena_bytes);
            spill.drop_part(part);
            for item in tab.into_iter().flatten() {
                self.emits.push(PendingEmit { gkey: item.gkey, mask: item.mask });
            }
        } else {
            drop(tab);
            spill.read(part)?;
            let mut sort = SortedRecords::begin(self.cx, room.max(FS_MIN_BUDGET), None)?;
            let mut scratch: Vec<u8> = Vec::new();
            while let Some((_, rec)) = spill.next()? {
                let val = u64::from_ne_bytes([rec[0], rec[1], rec[2], rec[3], rec[4], rec[5], rec[6], rec[7]]);
                let gkey = &rec[FS_REC_HDR..];
                let gh = self.group_hash_of(gkey);
                scratch.clear();
                scratch.extend_from_slice(&gh.to_be_bytes());
                scratch.extend_from_slice(&val.to_be_bytes());
                scratch.extend_from_slice(&rec[8..16]);
                scratch.extend_from_slice(gkey);
                sort.put(&scratch)?;
            }
            spill.drop_part(part);
            sort.finish()?;
            let mut cur_key: Option<(u64, u64)> = None;
            let mut run_groups: Vec<(Vec<u8>, u64)> = Vec::new();
            while let Some(rec) = sort.next_record()? {
                let gh = read_u64_be(&rec[0..8]);
                let val = read_u64_be(&rec[8..16]);
                let mask = read_u64_ne(&rec[16..24]);
                let gkey = &rec[24..];
                if cur_key != Some((gh, val)) {
                    for (gk, mk) in run_groups.drain(..) {
                        self.emits.push(PendingEmit { gkey: gk, mask: mk });
                    }
                    cur_key = Some((gh, val));
                }
                let mut hit = false;
                for (eg, em) in &mut run_groups {
                    if self.gkey_equal(eg, gkey)? {
                        *em |= mask;
                        hit = true;
                        break;
                    }
                }
                if !hit {
                    run_groups.push((gkey.to_vec(), mask));
                }
            }
            for (gk, mk) in run_groups.drain(..) {
                self.emits.push(PendingEmit { gkey: gk, mask: mk });
            }
            self.stats.bytes += sort.spilled_bytes();
        }
        self.spill = Some(spill);
        self.stats.passes += 1;
        self.sync_budget(0);
        Ok(())
    }
    /// The next merged pair: its group behind the length, and its mask.
    pub fn next_emit(&mut self) -> Option<(&[u8], u64)> {
        let PendingEmit { gkey, mask } = self.emits.get(self.emit_pos)?;
        self.emit_pos += 1;
        Some((gkey.get(4..dist_group_bytes(gkey)).unwrap_or_default(), *mask))
    }
    pub const fn stats(&self) -> FusedSpillStats {
        self.stats
    }
}
