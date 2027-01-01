use crate::c::{sift_host_free, sift_host_interrupt_pending};
use crate::hooks::{sift_host_alloc_huge, sift_host_realloc_huge};
use crate::plan::bridge::shells::{gj_bits_close as sift_agg2_gj_bits_close, gj_bits_set as sift_agg2_gj_bits_set};
use crate::plan::spill::host::{SIFT_SPILL_MAX_PARTS, SIFT_SPILL_MIN_PARTS, next_pow2_u64, spill_part_of};
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_ht::hash::hash_bytes;
use sift_pg_agg_exec::spill::set::SpillPartitions;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::check_interrupts;
pub use sift_plan_ir::join_grace_abi_types::{
    CSiftGraceStats, GJ_ACT_EMIT, GJ_ACT_EVAL_MATCH, GJ_ACT_NONE, GjRecHdr, GjStep, SGJ_ANTI, SGJ_FULL, SGJ_INNER,
    SGJ_LEFT, SGJ_RIGHT, SGJ_SEMI, SIFT_GJOIN_MAX_LEVEL,
};
pub const GJ_NO_PART: u32 = u32::MAX;
const GJ_MIN_BUDGET: u64 = 32 * 1024;
const GJ_MAX_CHUNK: u64 = 64 * 1024;
const GJ_MIN_CHUNK: u64 = 1024;
const GJ_ROW_OVERHEAD: u64 = 40;
use crate::plan::consts::MAX_ALLOC_SIZE_WORD as MAX_ALLOC_SIZE;
/// C-ABI mirror of `SiftJoinPair` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftJoinPair {
    pub probe: *const u8,
    pub plen: u32,
    pub build: *const u8,
    pub blen: u32,
}
impl Default for CSiftJoinPair {
    fn default() -> Self {
        Self { probe: ptr::null(), plen: 0, build: ptr::null(), blen: 0 }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct GjRow {
    pub hash: u64,
    pub data: *const u8,
    pub next: u32,
    pub klen: u32,
    pub plen: u32,
    pub matched: u32,
}
#[repr(C)]
#[derive(Debug)]
pub struct GjChunkHdr {
    pub next: *mut GjChunkHdr,
    pub size: u32,
    pub used: u32,
}
#[derive(Debug)]
pub struct GjTab {
    pub rows: *mut GjRow,
    pub nrows: u32,
    pub rcap: u32,
    pub head: *mut u32,
    pub hcap: u32,
    pub chunks: *mut GjChunkHdr,
    pub arena_bytes: u64,
    pub chunk_size: u32,
}
impl Default for GjTab {
    fn default() -> Self {
        Self {
            rows: ptr::null_mut(),
            nrows: 0,
            rcap: 0,
            head: ptr::null_mut(),
            hcap: 0,
            chunks: ptr::null_mut(),
            arena_bytes: 0,
            chunk_size: 0,
        }
    }
}
#[derive(Debug)]
pub struct GjFrame {
    pub level: u32,
    pub bset: SpillPartitions,
    pub pset: SpillPartitions,
    pub next_part: u32,
    pub part: u32,
    pub step: GjStep,
    pub t: GjTab,
    pub bits: *mut sift_abi::PgNode,
    pub ord: u64,
    pub bord: u32,
    pub beof: bool,
}
impl GjFrame {
    pub fn new(level: u32, bset: SpillPartitions, pset: SpillPartitions) -> Self {
        Self {
            level,
            bset,
            pset,
            next_part: 0,
            part: 0,
            step: GjStep::Parts,
            t: GjTab::default(),
            bits: ptr::null_mut(),
            ord: 0,
            bord: 0,
            beof: false,
        }
    }
}
#[derive(Debug)]
pub struct GjCursor {
    pub rows: *mut GjRow,
    pub key: *const u8,
    pub klen: u32,
    pub hash: u64,
    pub next: u32,
    pub unmatched: bool,
    pub bits: *mut sift_abi::PgNode,
    pub ord: u64,
    pub pair: CSiftJoinPair,
    pub pending_row: *mut GjRow,
    pub pending_cand: CSiftJoinPair,
}
impl Default for GjCursor {
    fn default() -> Self {
        Self {
            rows: ptr::null_mut(),
            key: ptr::null(),
            klen: 0,
            hash: 0,
            next: 0,
            unmatched: false,
            bits: ptr::null_mut(),
            ord: 0,
            pair: CSiftJoinPair::default(),
            pending_row: ptr::null_mut(),
            pending_cand: CSiftJoinPair::default(),
        }
    }
}
#[derive(Debug)]
pub struct GraceJoinHandle {
    pub inner: Box<GraceJoin>,
}
pub struct GraceJoin {
    pub cx: *mut HostMemCtx,
    pub jtype: u32,
    pub budget: u64,
    pub expect: u64,
    pub level: u32,
    pub cursor: GjCursor,
    pub tab: GjTab,
    pub bset: Option<SpillPartitions>,
    pub pset: Option<SpillPartitions>,
    pub null_bset: Option<SpillPartitions>,
    pub null_tail_started: bool,
    pub res_bord: u32,
    pub res_tail_done: bool,
    pub resident: u32,
    pub probing: bool,
    pub joining: bool,
    pub has_filter: bool,
    pub frames: Vec<GjFrame>,
    pub rec: Vec<u8>,
    pub st: CSiftGraceStats,
}
impl core::fmt::Debug for GraceJoin {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("GraceJoin")
            .field("jtype", &self.jtype)
            .field("budget", &self.budget)
            .field("probing", &self.probing)
            .finish()
    }
}
#[inline]
pub const fn gj_preserves_probe(t: u32) -> bool {
    t == SGJ_LEFT || t == SGJ_FULL || t == SGJ_ANTI
}
#[inline]
pub const fn gj_preserves_build(t: u32) -> bool {
    t == SGJ_RIGHT || t == SGJ_FULL
}
#[inline]
pub fn gj_hash(level: u32, key: &[u8]) -> u64 {
    let bytes = key;
    let seed = (u64::from(level) + 1000).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut h = (hash_bytes(bytes) ^ seed).wrapping_mul(0xD6E8_FEB8_6659_FD93);
    h ^= h >> 32;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^ (h >> 31)
}
#[inline]
pub fn check_interrupt() -> Result<(), SiftError> {
    if sift_host_interrupt_pending() { check_interrupts() } else { Ok(()) }
}
#[inline]
pub fn alloc_huge_checked<'pg>(
    cx: Option<PgRef<'pg, HostMemCtx>>,
    bytes: usize,
    zero: bool,
) -> Result<PgRef<'pg, MaybeUninit<u8>>, SiftError> {
    huge_allocation(|err| unsafe { PgRef::from_raw(sift_host_alloc_huge(cx.as_ptr(), bytes, 8, zero, err).cast()) })
}
fn huge_allocation<'pg>(
    allocate: impl FnOnce(&mut SiftErrBuf) -> Option<PgRef<'pg, MaybeUninit<u8>>>,
) -> Result<PgRef<'pg, MaybeUninit<u8>>, SiftError> {
    sift_pg_base::guard::host_out(None, |out, err| {
        *out = allocate(err);
        if out.is_some() {
            SiftStatus::Ok
        } else if err.status != 0 {
            SiftStatus::from_u32(err.status)
        } else {
            SiftStatus::ErrOom
        }
    })?
    .ok_or_else(|| SiftError::oom("hash join allocation", ""))
}
fn gj_check_row(klen: u32, plen: u32) -> Result<(), SiftError> {
    let hdr_max = size_of::<GjChunkHdr>().max(size_of::<GjRecHdr>()) as u64;
    if u64::from(klen) + u64::from(plen) + hdr_max > MAX_ALLOC_SIZE {
        return Err(SiftError::limit("a row of a hash join exceeds 1 GB", ""));
    }
    Ok(())
}
impl GjTab {
    pub fn init(&mut self, budget: u64) {
        *self = Self::default();
        self.chunk_size = (budget / 8).clamp(GJ_MIN_CHUNK, GJ_MAX_CHUNK) as u32;
    }
    pub unsafe fn free_all(&mut self) {
        unsafe {
            let mut c = self.chunks;
            while let Some(chunk) = c.as_ref() {
                let next = chunk.next;
                sift_host_free(c);
                c = next;
            }
            if !self.rows.is_null() {
                sift_host_free(self.rows);
            }
            if !self.head.is_null() {
                sift_host_free(self.head);
            }
            *self = Self::default();
        }
    }
    pub fn row_cost(&self, klen: u32, plen: u32) -> u64 {
        let mut c = u64::from(klen) + u64::from(plen) + GJ_ROW_OVERHEAD;
        if self.nrows + 1 > self.rcap {
            let ncap = u64::from(self.rcap.saturating_mul(2).max(64));
            c += ncap * (size_of::<GjRow>() as u64) + next_pow2_u64(ncap) * 4;
        }
        c
    }
    pub unsafe fn rehash(&mut self, cx: Option<PgRef<'_, HostMemCtx>>, hcap: u32) -> Result<(), SiftError> {
        unsafe {
            if !self.head.is_null() {
                sift_host_free(self.head);
                self.head = ptr::null_mut();
                self.hcap = 0;
            }
            let h = alloc_huge_checked(cx, (hcap as usize) * 4, true)?.as_ptr().cast::<u32>();
            let mask = hcap - 1;
            let buckets = crate::guard::opt_slice_mut(h, hcap as usize);
            for i in 0..self.nrows {
                if (i & 1023) == 0
                    && let Err(e) = check_interrupt()
                {
                    sift_host_free(h);
                    return Err(e);
                }
                let r = &mut crate::guard::opt_slice_mut(self.rows, self.nrows as usize)[i as usize];
                let b = (r.hash as u32) & mask;
                r.next = core::mem::replace(&mut buckets[b as usize], i + 1);
            }
            self.head = h;
            self.hcap = hcap;
            Ok(())
        }
    }
    pub unsafe fn insert(
        &mut self,
        cx: Option<PgRef<'_, HostMemCtx>>,
        hash: u64,
        key: &[u8],
        payload: &[u8],
    ) -> Result<(), SiftError> {
        let (klen, plen) = (key.len() as u32, payload.len() as u32);
        unsafe {
            let len = key.len() + payload.len();
            if self.nrows == self.rcap {
                let ncap = self.rcap.saturating_mul(2).max(64);
                let bytes = (ncap as usize) * size_of::<GjRow>();
                let nr = if self.rows.is_null() {
                    alloc_huge_checked(cx, bytes, false)?
                } else {
                    huge_allocation(|err| PgRef::from_raw(sift_host_realloc_huge(self.rows.cast(), bytes, err).cast()))?
                }
                .as_ptr()
                .cast::<GjRow>();
                self.rows = nr;
                self.rcap = ncap;
            }
            if self.hcap < self.rcap {
                self.rehash(cx, self.rcap)?;
            }
            let mut c = self.chunks;
            let need_chunk = c.as_ref().is_none_or(|chunk| ((chunk.size - chunk.used) as usize) < len);
            if need_chunk {
                let sz = (self.chunk_size as usize).max(size_of::<GjChunkHdr>() + len);
                let nc = alloc_huge_checked(cx, sz, false)?.as_ptr().cast::<GjChunkHdr>();
                nc.write(GjChunkHdr { size: (sz - size_of::<GjChunkHdr>()) as u32, used: 0, next: self.chunks });
                self.chunks = nc;
                self.arena_bytes += sz as u64;
                c = nc;
            }
            let dst = {
                let payload_base = c.add(1).cast::<u8>();
                let chunk = &mut *c;
                let base = payload_base.add(chunk.used as usize);
                sift_pg_base::guard::copy_opt(key.as_ptr(), base, key.len());
                sift_pg_base::guard::copy_opt(payload.as_ptr(), base.add(key.len()), payload.len());
                chunk.used += len as u32;
                base
            };
            let b = ((hash as u32) & (self.hcap - 1)) as usize;
            let buckets = crate::guard::opt_slice_mut(self.head, self.hcap as usize);
            let rows =
                crate::guard::opt_slice_mut(self.rows.cast::<core::mem::MaybeUninit<GjRow>>(), self.rcap as usize);
            rows[self.nrows as usize].write(GjRow { hash, data: dst, klen, plen, matched: 0, next: buckets[b] });
            self.nrows += 1;
            buckets[b] = self.nrows;
            Ok(())
        }
    }
}
impl GjFrame {
    pub unsafe fn free_part(&mut self) {
        unsafe {
            self.t.free_all();
            if let Ok(bits) = sift_pg_base::pg::PgOwned::from_opaque(self.bits.cast()) {
                sift_agg2_gj_bits_close(bits);
                self.bits = ptr::null_mut();
            }
        }
    }
    pub unsafe fn part_done(&mut self) {
        unsafe { self.free_part() };
        self.bset.drop_part(self.part);
        self.pset.drop_part(self.part);
        self.step = GjStep::Parts;
    }
}
impl GraceJoin {
    pub fn note_peak(&mut self) {
        self.st.peak_bytes = self.st.peak_bytes.max(gj_tab_bytes(&self.tab));
    }
    pub fn nparts_for(&self, expect: u64) -> u32 {
        let want = expect.checked_div(self.budget).map_or(u64::from(SIFT_SPILL_MAX_PARTS), |q| q + 1);
        let n = (want.saturating_mul(2).min(u64::from(SIFT_SPILL_MAX_PARTS)) as u32)
            .next_power_of_two()
            .clamp(SIFT_SPILL_MIN_PARTS, SIFT_SPILL_MAX_PARTS);
        let cap = (self.budget / (2 * 8192)).max(u64::from(SIFT_SPILL_MIN_PARTS)) as u32;
        n.min(cap)
    }
    pub fn put_rec(
        record: &mut Vec<u8>,
        set: &mut SpillPartitions,
        part: u32,
        hash: u64,
        key: &[u8],
        payload: &[u8],
    ) -> Result<(), SiftError> {
        record.clear();
        record.reserve(8 + key.len() + payload.len());
        record.extend_from_slice(&(key.len() as u32).to_ne_bytes());
        record.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
        record.extend_from_slice(key);
        record.extend_from_slice(payload);
        set.put(part, hash, record)
    }
    /// The key and the payload of a record.
    pub fn split_rec(record: &[u8]) -> Result<(&[u8], &[u8]), SiftError> {
        let split = || {
            let (klen, rest) = record.split_first_chunk()?;
            let (plen, rest) = rest.split_first_chunk()?;
            let (key, payload) = rest.split_at_checked(u32::from_ne_bytes(*klen) as usize)?;
            Some((key, payload.get(..u32::from_ne_bytes(*plen) as usize)?))
        };
        split().ok_or_else(|| SiftError::invariant("hash join: a spilled row is too short"))
    }
    /// The hash, the key and the payload of the next record of the partition that `set` reads.
    pub fn next_rec(set: &mut SpillPartitions) -> Result<Option<(u64, &[u8], &[u8])>, SiftError> {
        check_interrupt()?;
        let Some((hash, record)) = set.next()? else { return Ok(None) };
        let (key, payload) = Self::split_rec(record)?;
        Ok(Some((hash, key, payload)))
    }
    pub unsafe fn probe_step(&mut self, pair_out: &mut CSiftJoinPair) -> Result<c_int, SiftError> {
        unsafe {
            while self.cursor.next != 0 {
                check_interrupt()?;
                let r_ptr = self.cursor.rows.add((self.cursor.next - 1) as usize);
                let r = *r_ptr;
                self.cursor.next = r.next;
                if r.hash != self.cursor.hash || r.klen != self.cursor.klen {
                    continue;
                }
                if self.cursor.klen > 0 {
                    let eq = crate::guard::opt_slice(r.data, self.cursor.klen as usize)
                        == crate::guard::opt_slice(self.cursor.key, self.cursor.klen as usize);
                    if !eq {
                        continue;
                    }
                }
                let mut cand = self.cursor.pair;
                cand.build = r.data.add(self.cursor.klen as usize);
                cand.blen = r.plen;
                if self.has_filter {
                    self.cursor.pending_row = r_ptr;
                    self.cursor.pending_cand = cand;
                    *pair_out = cand;
                    return Ok(GJ_ACT_EVAL_MATCH);
                }
                return self.record_match(&mut *r_ptr, cand, pair_out);
            }
            if !self.cursor.unmatched {
                return Ok(GJ_ACT_NONE);
            }
            self.cursor.unmatched = false;
            *pair_out = self.cursor.pair;
            Ok(GJ_ACT_EMIT)
        }
    }
    pub unsafe fn record_match(
        &mut self,
        row: &mut GjRow,
        cand: CSiftJoinPair,
        pair_out: &mut CSiftJoinPair,
    ) -> Result<c_int, SiftError> {
        unsafe {
            row.matched = 1;
            self.cursor.unmatched = false;
            if !self.cursor.bits.is_null() {
                sift_agg2_gj_bits_set(PgRef::from_raw(self.cursor.bits), self.cursor.ord)?;
                self.cursor.bits = ptr::null_mut();
            }
            if self.jtype == SGJ_SEMI || self.jtype == SGJ_ANTI {
                self.cursor.next = 0;
            }
            if self.jtype == SGJ_ANTI {
                return Ok(GJ_ACT_NONE);
            }
            let mut out = self.cursor.pair;
            if self.jtype != SGJ_SEMI {
                out.build = cand.build;
                out.blen = cand.blen;
            }
            *pair_out = out;
            Ok(GJ_ACT_EMIT)
        }
    }
    unsafe fn cleanup(&mut self) {
        unsafe {
            self.tab.free_all();
            for f in &mut self.frames {
                f.free_part();
            }
        }
    }
}
impl Drop for GraceJoin {
    fn drop(&mut self) {
        unsafe { self.cleanup() };
    }
}
/* ---- C-ABI exports ---- */
pub fn sift_rs_gjoin_create(
    cx: Option<PgRef<'_, HostMemCtx>>,
    jtype: u32,
    hash_mem_bytes: u64,
    est_build_bytes: u64,
) -> Box<GraceJoinHandle> {
    let budget = (hash_mem_bytes / 2).max(GJ_MIN_BUDGET);
    let mut tab = GjTab::default();
    tab.init(budget);
    let inner = Box::new(GraceJoin {
        cx: cx.as_ptr(),
        jtype,
        budget,
        expect: est_build_bytes,
        level: 0,
        cursor: GjCursor::default(),
        tab,
        bset: None,
        pset: None,
        null_bset: None,
        null_tail_started: false,
        res_bord: 0,
        res_tail_done: false,
        resident: GJ_NO_PART,
        probing: false,
        joining: false,
        has_filter: false,
        frames: Vec::new(),
        rec: Vec::new(),
        st: CSiftGraceStats::default(),
    });
    Box::new(GraceJoinHandle { inner })
}
pub unsafe extern "C" fn sift_rs_gjoin_drop(p: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<GraceJoinHandle>()) };
}
/// Adds a row to the build side; `key` is `None` for a NULL key.
///
/// # Safety
/// `h` is a live handle.
pub unsafe fn sift_rs_gjoin_build(
    handle: &mut GraceJoinHandle,
    key: Option<&[u8]>,
    payload: &[u8],
) -> Result<(), SiftError> {
    unsafe {
        let j = handle.inner.as_mut();
        if j.probing {
            return Err(SiftError::invariant("hash join: build row after the probe began"));
        }
        let plen = payload.len() as u32;
        let Some(key) = key else {
            if !gj_preserves_build(j.jtype) {
                return Ok(());
            }
            gj_check_row(0, plen)?;
            j.st.build_rows += 1;
            let nulls = match &mut j.null_bset {
                Some(nulls) => nulls,
                none => none.insert(SpillPartitions::new(2)?),
            };
            return GraceJoin::put_rec(&mut j.rec, nulls, 0, 0, &[], payload);
        };
        let klen = key.len() as u32;
        gj_check_row(klen, plen)?;
        j.st.build_rows += 1;
        let hash = gj_hash(j.level, key);
        loop {
            if let Some(bset) = &mut j.bset {
                let part = spill_part_of(hash, bset.nparts());
                if part != j.resident {
                    return GraceJoin::put_rec(&mut j.rec, bset, part, hash, key, payload);
                }
            }
            if j.level < SIFT_GJOIN_MAX_LEVEL
                && j.tab.nrows > 0
                && gj_tab_bytes(&j.tab) + j.tab.row_cost(klen, plen) > j.budget
            {
                j.evict()?;
                continue;
            }
            break;
        }
        j.tab.insert(PgRef::from_raw(j.cx), hash, key, payload)?;
        j.note_peak();
        Ok(())
    }
}
pub fn sift_rs_gjoin_build_done(handle: &mut GraceJoinHandle) -> Result<(), SiftError> {
    let j = handle.inner.as_mut();
    j.pset = j.bset.as_ref().map(|bset| SpillPartitions::new(bset.nparts())).transpose()?;
    j.probing = true;
    Ok(())
}
/// Starts the matches of one probe row; `key` is `None` for a NULL key.
///
/// # Safety
/// `h` is a live handle, and `key` and `payload` stay in place until the matches of this row are read.
pub unsafe fn sift_rs_gjoin_probe(
    handle: &mut GraceJoinHandle,
    key: Option<&[u8]>,
    payload: &[u8],
) -> Result<(), SiftError> {
    unsafe {
        let j = handle.inner.as_mut();
        if !j.probing {
            return Err(SiftError::invariant("hash join: probe row before the build side is done"));
        }
        j.st.probe_rows += 1;
        let Some(key) = key else {
            return j.cursor.start(j.jtype, None, 0, &[], payload, None, 0);
        };
        gj_check_row(key.len() as u32, payload.len() as u32)?;
        let hash = gj_hash(j.level, key);
        if let Some(pset) = &mut j.pset {
            let part = spill_part_of(hash, pset.nparts());
            if part != j.resident {
                return GraceJoin::put_rec(&mut j.rec, pset, part, hash, key, payload);
            }
        }
        j.cursor.start(j.jtype, Some(&j.tab), hash, key, payload, None, 0)
    }
}
pub fn gj_tab_bytes(t: &GjTab) -> u64 {
    u64::from(t.rcap) * (size_of::<GjRow>() as u64) + u64::from(t.hcap) * 4 + t.arena_bytes
}
pub fn sift_rs_gjoin_set_has_filter(h: &mut GraceJoinHandle, has_filter: bool) {
    h.inner.has_filter = has_filter;
}
